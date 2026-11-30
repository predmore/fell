use std::fs::File;
use std::io;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use agent_client_protocol::{self as sdk, RawJsonRpcMessage};
use async_io::{Async, Timer};
use futures::future::{Either, select};
use futures::io::BufReader;
use futures::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, sink, stream};

const LINE_LIMIT: usize = 8 * 1024 * 1024;
const MAX_UNANSWERED_REQUESTS: usize = 32;

pub(super) fn transport(
    stdin: Async<File>,
    stdout: Async<File>,
    transport_failed: Arc<AtomicBool>,
) -> impl sdk::ConnectTo<sdk::Client> {
    let unanswered = Arc::new(AtomicUsize::new(0));
    let output = sink::unfold(
        (stdin, unanswered.clone(), transport_failed.clone()),
        |(mut stdin, unanswered, transport_failed), line: String| async move {
            let write = async {
                stdin.write_all(line.as_bytes()).await?;
                stdin.write_all(b"\n").await?;
                stdin.flush().await
            };
            let result = match select(pin!(write), Timer::after(Duration::from_secs(10))).await {
                Either::Left((result, _)) => result,
                Either::Right(_) => Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "ACP agent stopped reading from stdin",
                )),
            };
            if result.is_err() {
                transport_failed.store(true, Relaxed);
            }
            result?;
            if matches!(
                serde_json::from_str(&line),
                Ok(RawJsonRpcMessage::Response(_))
            ) {
                let _ =
                    unanswered.try_update(Relaxed, Relaxed, |count| Some(count.saturating_sub(1)));
            }
            Ok((stdin, unanswered, transport_failed))
        },
    );

    let input = stream::try_unfold(
        (BufReader::new(stdout), unanswered, transport_failed),
        |(mut stdout, unanswered, transport_failed)| async move {
            // Lines feeds an unbounded SDK channel. Let its consumer run after
            // each frame, including when a busy agent keeps stdout readable.
            futures_lite::future::yield_now().await;
            let mut line = Vec::new();
            if (&mut stdout)
                .take((LINE_LIMIT + 2) as u64)
                .read_until(b'\n', &mut line)
                .await
                .inspect_err(|_| transport_failed.store(true, Relaxed))?
                == 0
            {
                return Ok(None);
            }
            if line.ends_with(b"\n") {
                line.pop();
                if line.ends_with(b"\r") {
                    line.pop();
                }
            }
            if line.len() > LINE_LIMIT {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ACP JSON-RPC line exceeds 8 MiB",
                ));
            }
            let line = String::from_utf8(line)
                .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
            // Only frames that can queue a reply use this budget. A slot stays
            // occupied until the reply has actually reached the harness's pipe.
            if needs_reply(&line) && unanswered.fetch_add(1, Relaxed) >= MAX_UNANSWERED_REQUESTS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ACP agent has too many unanswered requests",
                ));
            }
            Ok(Some((line, (stdout, unanswered, transport_failed))))
        },
    );
    sdk::Lines::new(output, input)
}

fn needs_reply(line: &str) -> bool {
    match serde_json::from_str(line) {
        Ok(message) => matches!(message, RawJsonRpcMessage::Request(_)),
        // The SDK answers malformed calls with an error and discards
        // malformed frames that only have the shape of a response.
        Err(_) => !serde_json::from_str::<serde_json::Value>(line).is_ok_and(|value| {
            value.as_object().is_some_and(|object| {
                !object.contains_key("method")
                    && (object.contains_key("error") || object.contains_key("result"))
            })
        }),
    }
}
