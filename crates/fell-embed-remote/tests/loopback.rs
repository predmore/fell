//! The real ureq transport against a fake embedding server on 127.0.0.1.
//! Loopback only: no test here reaches another host.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fell_core::{ApiKey, EmbedError, EmbeddingProvider, Passage, RemoteConfig};
use fell_embed_remote::{
    PlainHttp, RemoteError, RemoteOptions, RemoteProvider, UreqTransport, test_connection,
};

const KEY: &str = "sk-synthetic-loopback-91c2";

/// A request as the server read it: request line, lowercased headers, body.
#[derive(Debug, Clone)]
struct Seen {
    line: String,
    headers: Vec<(String, String)>,
    body: serde_json::Value,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }
}

/// Serves one canned raw response per connection, in order, and records
/// each request. A `None` reply holds the connection open without answering.
fn serve(replies: Vec<Option<String>>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for reply in replies {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut headers = Vec::new();
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                let header = header.trim_end();
                if header.is_empty() {
                    break;
                }
                let (key, value) = header.split_once(':').unwrap();
                headers.push((key.trim().to_ascii_lowercase(), value.trim().to_owned()));
            }
            let length: usize = headers
                .iter()
                .find(|(key, _)| key == "content-length")
                .map_or(0, |(_, value)| value.parse().unwrap());
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            record.lock().unwrap().push(Seen {
                line: line.trim_end().to_owned(),
                headers,
                body: serde_json::from_slice(&body).unwrap(),
            });
            match reply {
                Some(reply) => {
                    let mut stream = stream;
                    let _ = stream.write_all(reply.as_bytes());
                }
                None => held.push(stream),
            }
        }
        std::thread::sleep(Duration::from_secs(5));
        drop(held);
    });
    (base, seen)
}

fn reply(status: &str, extra: &str, body: &str) -> Option<String> {
    Some(format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n{body}",
        body.len()
    ))
}

fn vectors(list: &[&[f32]]) -> Option<String> {
    let data: Vec<_> = list
        .iter()
        .enumerate()
        .map(|(index, v)| serde_json::json!({"index": index, "embedding": v}))
        .collect();
    reply("200 OK", "", &serde_json::json!({"data": data}).to_string())
}

fn config(base: &str, dimensions: Option<u32>) -> RemoteConfig {
    let mut config = RemoteConfig::new(base.into(), "fake-model".into());
    config.dimensions = dimensions;
    config
}

fn open(base: &str, dimensions: Option<u32>) -> Result<RemoteProvider, RemoteError> {
    RemoteProvider::open(
        &config(base, dimensions),
        Some(ApiKey::new(KEY.into()).unwrap()),
        Arc::new(UreqTransport::plain_http_only()),
        RemoteOptions::new(PlainHttp::Confirmed),
    )
}

#[test]
fn embeds_over_loopback_with_the_key_only_in_the_authorization_header() {
    let (base, seen) = serve(vec![
        vectors(&[&[1.0, 0.0]]),
        vectors(&[&[3.0, 4.0], &[0.0, 5.0]]),
    ]);
    let provider = open(&base, None).unwrap();
    assert_eq!(provider.identity().dims, 2);
    let got = provider
        .embed_batch(&[Passage { text: "first" }, Passage { text: "second" }])
        .unwrap();
    assert_eq!(got, vec![vec![0.6, 0.8], vec![0.0, 1.0]]);
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    for request in &seen {
        assert_eq!(request.line, "POST /v1/embeddings HTTP/1.1");
        assert_eq!(
            request.header("authorization"),
            Some(&*format!("Bearer {KEY}"))
        );
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert!(
            request
                .headers
                .iter()
                .filter(|(_, v)| v.contains(KEY))
                .count()
                == 1
        );
        assert!(!request.body.to_string().contains(KEY));
    }
    assert_eq!(
        seen[1].body["input"],
        serde_json::json!(["first", "second"])
    );
}

#[test]
fn a_redirect_is_refused_and_not_followed() {
    let (target, target_seen) = serve(vec![vectors(&[&[1.0]])]);
    let (base, seen) = serve(vec![reply(
        "307 Temporary Redirect",
        &format!("Location: {target}/embeddings\r\n"),
        "",
    )]);
    let provider = open(&base, Some(1)).unwrap();
    assert_eq!(
        provider.embed_query("q"),
        Err(EmbedError::Fatal { status: None })
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert!(target_seen.lock().unwrap().is_empty());
}

#[test]
fn retry_after_is_read_from_the_header() {
    let (base, seen) = serve(vec![
        reply("429 Too Many Requests", "Retry-After: 0\r\n", "{}"),
        vectors(&[&[2.0]]),
    ]);
    let provider = open(&base, Some(1)).unwrap();
    assert_eq!(provider.embed_query("q").unwrap(), vec![1.0]);
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn an_oversize_response_is_invalid() {
    let huge = format!(
        "{{\"data\":[{{\"index\":0,\"embedding\":[1{}]}}]}}",
        " ".repeat(200_000)
    );
    let (base, _) = serve(vec![reply("200 OK", "", &huge)]);
    let provider = open(&base, Some(1)).unwrap();
    assert_eq!(provider.embed_query("q"), Err(EmbedError::Invalid));
}

#[test]
fn a_silent_server_times_out_as_retryable() {
    let (base, _) = serve(vec![None, None, None, None]);
    let mut config = config(&base, Some(1));
    config.timeout = Duration::from_millis(200);
    let provider = RemoteProvider::open(
        &config,
        None,
        Arc::new(UreqTransport::plain_http_only()),
        RemoteOptions::new(PlainHttp::Confirmed),
    )
    .unwrap();
    assert!(matches!(
        provider.embed_query("q"),
        Err(EmbedError::Retryable { .. })
    ));
}

#[test]
fn a_refused_key_reports_the_host_and_status_only() {
    let (base, _) = serve(vec![reply(
        "401 Unauthorized",
        "",
        r#"{"error":{"message":"bad key sk-synthetic-loopback-91c2"}}"#,
    )]);
    let error = test_connection(
        &config(&base, None),
        Some(ApiKey::new(KEY.into()).unwrap()),
        Arc::new(UreqTransport::plain_http_only()),
        RemoteOptions::new(PlainHttp::Confirmed),
    )
    .unwrap_err();
    let text = format!("{error} {error:?}");
    assert!(
        text.contains("127.0.0.1") && text.contains("HTTP 401"),
        "{text}"
    );
    assert!(!text.contains(KEY) && !text.contains("/v1"), "{text}");
}
