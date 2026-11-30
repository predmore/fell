use std::fs::File;
use std::io;
use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

use agent_client_protocol as sdk;
use async_io::{Async, Timer};
use futures::future::{Either, select};
use futures::io::BufReader;
use futures::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, sink, stream};

const LINE_LIMIT: usize = 8 * 1024 * 1024;
const MAX_INPUT_WHILE_WRITING: usize = 32;

pub(super) fn transport(
    stdin: Async<File>,
    stdout: Async<File>,
    transport_failed: Arc<AtomicBool>,
) -> impl sdk::ConnectTo<sdk::Client> {
    #[derive(Default)]
    struct Flow {
        writing: AtomicBool,
        incoming_while_writing: AtomicUsize,
    }

    let flow = Arc::new(Flow::default());
    let output = sink::unfold(
        (stdin, flow.clone(), transport_failed.clone()),
        |(mut stdin, flow, transport_failed), line: String| async move {
            flow.incoming_while_writing.store(0, Relaxed);
            flow.writing.store(true, Relaxed);
            // Limit the outgoing backlog when the agent keeps sending requests
            // without consuming their replies. Keep reads and writes independent
            // for harnesses that occasionally write while accepting a request.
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
            flow.writing.store(false, Relaxed);
            if result.is_err() {
                transport_failed.store(true, Relaxed);
            }
            result?;
            Ok((stdin, flow, transport_failed))
        },
    );

    let input = stream::try_unfold(
        (BufReader::new(stdout), flow, transport_failed),
        |(mut stdout, flow, transport_failed)| async move {
            // Lines feeds an unbounded SDK channel. Let its consumer run after
            // each frame, including when a busy agent keeps stdout readable.
            futures_lite::future::yield_now().await;
            if flow.writing.load(Relaxed)
                && flow.incoming_while_writing.fetch_add(1, Relaxed) >= MAX_INPUT_WHILE_WRITING
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "ACP input flooded while writing to agent stdin",
                ));
            }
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
            Ok(Some((line, (stdout, flow, transport_failed))))
        },
    );
    sdk::Lines::new(output, input)
}
