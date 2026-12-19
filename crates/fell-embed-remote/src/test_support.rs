//! In-memory transport and clock for tests here and in other crates
//! (enable the `test-support` feature). No sockets.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::{Clock, HttpRequest, HttpResponse, HttpTransport, TransportError};

/// What a [`ScriptedTransport`] saw for one request.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub url: String,
    pub body: serde_json::Value,
    pub bearer: Option<String>,
    pub timeout: Duration,
    pub max_response_bytes: usize,
}

/// Answers requests from a queue and records them. An empty queue answers
/// [`TransportError::Other`].
#[derive(Default)]
pub struct ScriptedTransport {
    replies: Mutex<VecDeque<Result<HttpResponse, TransportError>>>,
    requests: Mutex<Vec<Recorded>>,
}

impl ScriptedTransport {
    pub fn new(replies: impl IntoIterator<Item = Result<HttpResponse, TransportError>>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().collect()),
            requests: Mutex::default(),
        }
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
}

impl HttpTransport for ScriptedTransport {
    fn post(&self, request: &HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        self.requests.lock().unwrap().push(Recorded {
            url: request.url.to_string(),
            body: serde_json::from_slice(request.body).expect("request body is JSON"),
            bearer: request.bearer.map(|key| key.expose().to_owned()),
            timeout: request.timeout,
            max_response_bytes: request.max_response_bytes,
        });
        self.replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(TransportError::Other))
    }
}

/// A successful response with `vectors` in order, with `index` fields.
pub fn embeddings(vectors: &[Vec<f32>]) -> Result<HttpResponse, TransportError> {
    let data: Vec<_> = vectors
        .iter()
        .enumerate()
        .map(
            |(index, v)| serde_json::json!({"object": "embedding", "index": index, "embedding": v}),
        )
        .collect();
    json(
        200,
        serde_json::json!({"object": "list", "data": data, "model": "m"}),
    )
}

pub fn json(status: u16, body: serde_json::Value) -> Result<HttpResponse, TransportError> {
    Ok(HttpResponse {
        status,
        retry_after: None,
        body: body.to_string().into_bytes(),
    })
}

pub fn status(status: u16, retry_after: Option<Duration>) -> Result<HttpResponse, TransportError> {
    Ok(HttpResponse {
        status,
        retry_after,
        body: b"{\"error\":{\"message\":\"server text is never shown\"}}".to_vec(),
    })
}

/// A clock whose `sleep` advances time at once and is recorded.
pub struct FakeClock {
    start: Instant,
    elapsed: Mutex<Duration>,
    sleeps: Mutex<Vec<Duration>>,
}

impl Default for FakeClock {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            elapsed: Mutex::default(),
            sleeps: Mutex::default(),
        }
    }
}

impl FakeClock {
    pub fn sleeps(&self) -> Vec<Duration> {
        self.sleeps.lock().unwrap().clone()
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        self.start + *self.elapsed.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        *self.elapsed.lock().unwrap() += duration;
        self.sleeps.lock().unwrap().push(duration);
    }
}
