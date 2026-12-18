use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use serde_json::json;

use super::*;
use crate::HttpResponse;
use crate::test_support::{FakeClock, ScriptedTransport, embeddings, json, status};

const KEY: &str = "sk-synthetic-4b1e0d";

fn config(dimensions: Option<u32>) -> RemoteConfig {
    let mut config = RemoteConfig::new("https://embed.example.test/v1".into(), "model-a".into());
    config.dimensions = dimensions;
    config
}

fn key() -> Option<ApiKey> {
    Some(ApiKey::new(KEY.into()).unwrap())
}

fn options(clock: &Arc<FakeClock>) -> RemoteOptions {
    RemoteOptions {
        plain_http: PlainHttp::Refuse,
        concurrency: DEFAULT_CONCURRENCY,
        clock: clock.clone(),
    }
}

fn open(
    dimensions: Option<u32>,
    replies: Vec<Result<HttpResponse, TransportError>>,
) -> (RemoteProvider, Arc<ScriptedTransport>, Arc<FakeClock>) {
    let transport = Arc::new(ScriptedTransport::new(replies));
    let clock = Arc::new(FakeClock::default());
    let provider = RemoteProvider::open(
        &config(dimensions),
        key(),
        transport.clone(),
        options(&clock),
    )
    .unwrap();
    (provider, transport, clock)
}

fn passages<'a>(texts: &[&'a str]) -> Vec<Passage<'a>> {
    texts.iter().map(|text| Passage { text }).collect()
}

#[test]
fn sends_one_openai_request_and_normalises_the_vectors() {
    let (provider, transport, _) =
        open(Some(2), vec![embeddings(&[vec![3.0, 4.0], vec![0.0, 2.0]])]);
    let vectors = provider.embed_batch(&passages(&["one", "two"])).unwrap();
    assert_eq!(vectors, vec![vec![0.6, 0.8], vec![0.0, 1.0]]);
    let [request] = transport.requests().try_into().unwrap();
    assert_eq!(request.url, "https://embed.example.test/v1/embeddings");
    assert_eq!(
        request.body,
        json!({"model": "model-a", "input": ["one", "two"], "encoding_format": "float", "dimensions": 2})
    );
    assert_eq!(request.bearer.as_deref(), Some(KEY));
    assert_eq!(request.timeout, Duration::from_secs(15));
    assert!(request.max_response_bytes < 1 << 20);
    let identity = provider.identity();
    assert_eq!((identity.kind, identity.dims), (ProviderKind::Remote, 2));
    assert_eq!(identity.model, "model-a");
    assert_eq!(provider.limits().max_batch, 32);
    assert_eq!(provider.limits().max_input_tokens, 512);
    assert_eq!(provider.limits().max_chars_per_input, 1536);
    assert_eq!(provider.embed_batch(&[]).unwrap(), Vec::<Vec<f32>>::new());
    assert_eq!(transport.requests().len(), 1);
}

#[test]
fn without_configured_dimensions_open_probes_once_and_omits_the_field() {
    let (provider, transport, _) = open(
        None,
        vec![
            embeddings(&[vec![1.0, 0.0, 0.0]]),
            embeddings(&[vec![0.0, 1.0, 0.0]]),
        ],
    );
    assert_eq!(provider.identity().dims, 3);
    assert_eq!(
        provider.embed_query("find the invoice").unwrap(),
        vec![0.0, 1.0, 0.0]
    );
    let requests = transport.requests();
    assert_eq!(requests[0].body["input"], json!([PROBE_TEXT]));
    assert_eq!(requests[1].body["input"], json!(["find the invoice"]));
    assert!(requests.iter().all(|r| r.body.get("dimensions").is_none()));
}

#[test]
fn revision_changes_with_endpoint_model_or_dimensions() {
    let revision = |base: &str, model: &str, dimensions: u32| {
        let mut config = RemoteConfig::new(base.into(), model.into());
        config.dimensions = Some(dimensions);
        let clock = Arc::new(FakeClock::default());
        let transport = Arc::new(ScriptedTransport::default());
        RemoteProvider::open(&config, None, transport, options(&clock))
            .unwrap()
            .identity()
            .revision
    };
    let a = revision("https://a.example.test", "m", 8);
    assert_eq!(a, revision("https://a.example.test/v1/", "m", 8));
    assert_ne!(a, revision("https://b.example.test", "m", 8));
    assert_ne!(a, revision("https://a.example.test", "n", 8));
    assert_ne!(a, revision("https://a.example.test", "m", 9));
}

/// Answers each request with `[i, 1]` for inputs named `p{i}`, so order
/// survives concurrent requests.
#[derive(Default)]
struct Echo {
    sizes: Mutex<Vec<usize>>,
}

impl HttpTransport for Echo {
    fn post(&self, request: &HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let body: serde_json::Value = serde_json::from_slice(request.body).unwrap();
        let inputs = body["input"].as_array().unwrap();
        self.sizes.lock().unwrap().push(inputs.len());
        let vectors: Vec<Vec<f32>> = inputs
            .iter()
            .map(|input| {
                let i: f32 = input.as_str().unwrap()[1..].parse().unwrap();
                vec![i, 1.0]
            })
            .collect();
        embeddings(&vectors)
    }
}

#[test]
fn large_batches_split_at_the_limit_and_keep_their_order() {
    let mut config = config(Some(2));
    config.max_batch = 2;
    let transport = Arc::new(Echo::default());
    let clock = Arc::new(FakeClock::default());
    let provider = RemoteProvider::open(&config, None, transport.clone(), options(&clock)).unwrap();
    let names: Vec<String> = (0..7).map(|i| format!("p{i}")).collect();
    let texts: Vec<&str> = names.iter().map(String::as_str).collect();
    let vectors = provider.embed_batch(&passages(&texts)).unwrap();
    for (i, vector) in vectors.iter().enumerate() {
        let norm = ((i * i + 1) as f32).sqrt();
        assert!((vector[0] - i as f32 / norm).abs() < 1e-6, "{i}");
    }
    let mut sizes = transport.sizes.lock().unwrap().clone();
    sizes.sort();
    assert_eq!(sizes, vec![1, 2, 2, 2]);
}

#[test]
fn rate_limits_wait_for_retry_after_then_succeed() {
    let (provider, transport, clock) = open(
        Some(1),
        vec![
            status(429, Some(Duration::from_secs(7))),
            embeddings(&[vec![2.0]]),
        ],
    );
    assert_eq!(provider.embed_query("q").unwrap(), vec![1.0]);
    assert_eq!(clock.sleeps(), vec![Duration::from_secs(7)]);
    assert_eq!(transport.requests().len(), 2);
}

#[test]
fn a_retry_after_past_the_deadline_is_returned_without_waiting() {
    let (provider, transport, clock) =
        open(Some(1), vec![status(429, Some(Duration::from_secs(600)))]);
    assert_eq!(
        provider.embed_query("q"),
        Err(EmbedError::Retryable {
            retry_after: Some(Duration::from_secs(600))
        })
    );
    assert!(clock.sleeps().is_empty());
    assert_eq!(transport.requests().len(), 1);
}

#[test]
fn an_enormous_retry_after_is_returned_instead_of_overflowing() {
    let huge = Duration::from_secs(u64::MAX);
    let (provider, _, clock) = open(Some(1), vec![status(429, Some(huge))]);
    assert_eq!(
        provider.embed_query("q"),
        Err(EmbedError::Retryable {
            retry_after: Some(huge)
        })
    );
    assert!(clock.sleeps().is_empty());
}

/// Answers by the first input: `fatal` gets 401, `slow` times out.
struct ByInput;

impl HttpTransport for ByInput {
    fn post(&self, request: &HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let body: serde_json::Value = serde_json::from_slice(request.body).unwrap();
        match body["input"][0].as_str().unwrap() {
            "fatal" => status(401, None),
            "slow" => Err(TransportError::Timeout),
            _ => embeddings(&vec![vec![1.0]; body["input"].as_array().unwrap().len()]),
        }
    }
}

#[test]
fn a_fatal_chunk_is_reported_over_an_earlier_retryable_one() {
    let mut config = config(Some(1));
    config.max_batch = 2;
    let clock = Arc::new(FakeClock::default());
    let provider = RemoteProvider::open(&config, None, Arc::new(ByInput), options(&clock)).unwrap();
    let texts = ["slow", "a", "fatal", "b", "c", "d"];
    assert_eq!(
        provider.embed_batch(&passages(&texts)),
        Err(EmbedError::Fatal { status: Some(401) })
    );
}

#[test]
fn large_vectors_shrink_the_batch_so_responses_fit_the_cap() {
    let mut config = config(Some(3072));
    config.max_batch = 2048;
    let clock = Arc::new(FakeClock::default());
    let transport = Arc::new(ScriptedTransport::default());
    let provider = RemoteProvider::open(&config, None, transport, options(&clock)).unwrap();
    let batch = provider.limits().max_batch;
    assert!(batch < 2048 && batch * 3072 * BYTES_PER_VALUE + (64 << 10) <= MAX_RESPONSE_BYTES);
}

/// The first input `slow` times out after `fatal` (on another worker) has
/// stopped the batch, so `slow` must not try again.
struct SlowAfterFatal {
    fatal_sent: AtomicBool,
    slow_tries: AtomicUsize,
}

impl HttpTransport for SlowAfterFatal {
    fn post(&self, request: &HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let body: serde_json::Value = serde_json::from_slice(request.body).unwrap();
        if body["input"][0] == "fatal" {
            self.fatal_sent.store(true, Ordering::SeqCst);
            return status(401, None);
        }
        self.slow_tries.fetch_add(1, Ordering::SeqCst);
        while !self.fatal_sent.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        // Give the fatal worker time to record its result.
        std::thread::sleep(Duration::from_millis(50));
        Err(TransportError::Timeout)
    }
}

#[test]
fn a_fatal_chunk_stops_other_chunks_from_retrying() {
    let mut config = config(Some(1));
    config.max_batch = 1;
    let clock = Arc::new(FakeClock::default());
    let transport = Arc::new(SlowAfterFatal {
        fatal_sent: AtomicBool::new(false),
        slow_tries: AtomicUsize::new(0),
    });
    let provider = RemoteProvider::open(&config, None, transport.clone(), options(&clock)).unwrap();
    assert_eq!(
        provider.embed_batch(&passages(&["slow", "fatal"])),
        Err(EmbedError::Fatal { status: Some(401) })
    );
    assert_eq!(transport.slow_tries.load(Ordering::SeqCst), 1);
}

#[test]
fn server_errors_and_timeouts_retry_with_backoff_then_fail() {
    let (provider, transport, clock) = open(
        Some(1),
        vec![
            status(503, None),
            Err(TransportError::Timeout),
            status(500, None),
            Err(TransportError::Connect),
            embeddings(&[vec![1.0]]),
        ],
    );
    assert_eq!(
        provider.embed_query("q"),
        Err(EmbedError::Retryable { retry_after: None })
    );
    assert_eq!(transport.requests().len(), MAX_ATTEMPTS as usize);
    let sleeps = clock.sleeps();
    assert_eq!(sleeps.len(), 3);
    for (sleep, base) in sleeps.iter().zip([500, 1000, 2000]) {
        let base = Duration::from_millis(base);
        assert!(*sleep >= base && *sleep <= base * 3 / 2, "{sleep:?}");
    }
    // Each try gets at most the request timeout.
    assert!(
        transport
            .requests()
            .iter()
            .all(|r| r.timeout <= Duration::from_secs(15))
    );
}

#[test]
fn http_statuses_map_to_error_classes_without_retrying() {
    for (code, error) in [
        (401, EmbedError::Fatal { status: Some(401) }),
        (403, EmbedError::Fatal { status: Some(403) }),
        (404, EmbedError::Fatal { status: Some(404) }),
        (400, EmbedError::Rejected { status: Some(400) }),
        (413, EmbedError::Rejected { status: Some(413) }),
        (422, EmbedError::Rejected { status: Some(422) }),
        (302, EmbedError::Fatal { status: Some(302) }),
    ] {
        let (provider, transport, _) = open(Some(1), vec![status(code, None)]);
        assert_eq!(provider.embed_query("q"), Err(error), "{code}");
        assert_eq!(transport.requests().len(), 1, "{code}");
    }
    for (failure, error) in [
        (TransportError::Redirect, EmbedError::Fatal { status: None }),
        (TransportError::Tls, EmbedError::Fatal { status: None }),
        (
            TransportError::PublicAddress,
            EmbedError::Fatal { status: None },
        ),
        (TransportError::TooLarge, EmbedError::Invalid),
    ] {
        let (provider, transport, _) = open(Some(1), vec![Err(failure)]);
        assert_eq!(provider.embed_query("q"), Err(error), "{failure:?}");
        assert_eq!(transport.requests().len(), 1);
    }
}

#[test]
fn malformed_responses_are_invalid() {
    let raw = |body: &str| {
        Ok(HttpResponse {
            status: 200,
            retry_after: None,
            body: body.as_bytes().to_vec(),
        })
    };
    let item = |index: usize, v: serde_json::Value| json!({"index": index, "embedding": v});
    for (name, reply) in [
        ("count", embeddings(&[vec![1.0, 0.0]])),
        ("dims", embeddings(&[vec![1.0, 0.0], vec![1.0, 0.0, 0.0]])),
        ("zero", embeddings(&[vec![1.0, 0.0], vec![0.0, 0.0]])),
        (
            "nan",
            raw(r#"{"data":[{"index":0,"embedding":[NaN,1]},{"index":1,"embedding":[1,0]}]}"#),
        ),
        (
            "overflow",
            json(
                200,
                json!({"data": [item(0, json!([1e39, 1])), item(1, json!([1, 0]))]}),
            ),
        ),
        (
            "duplicate",
            json(
                200,
                json!({"data": [item(0, json!([1, 0])), item(0, json!([0, 1]))]}),
            ),
        ),
        (
            "out of range",
            json(
                200,
                json!({"data": [item(0, json!([1, 0])), item(2, json!([0, 1]))]}),
            ),
        ),
        (
            "mixed index",
            json(
                200,
                json!({"data": [item(0, json!([1, 0])), {"embedding": [0, 1]}]}),
            ),
        ),
        (
            "base64",
            json(
                200,
                json!({"data": [item(0, json!("AAAA")), item(1, json!("AAAA"))]}),
            ),
        ),
        ("not json", raw("<html>busy</html>")),
        ("oversize", raw(&" ".repeat(2 << 20))),
    ] {
        let (provider, _, _) = open(Some(2), vec![reply]);
        assert_eq!(
            provider.embed_batch(&passages(&["a", "b"])),
            Err(EmbedError::Invalid),
            "{name}"
        );
    }
}

#[test]
fn index_fields_put_vectors_back_in_input_order() {
    let reply = json(
        200,
        json!({"data": [{"index": 1, "embedding": [0, 1]}, {"index": 0, "embedding": [1, 0]}]}),
    );
    let (provider, _, _) = open(Some(2), vec![reply]);
    assert_eq!(
        provider.embed_batch(&passages(&["a", "b"])).unwrap(),
        vec![vec![1.0, 0.0], vec![0.0, 1.0]]
    );
}

#[test]
fn configuration_is_checked_before_any_request() {
    let clock = Arc::new(FakeClock::default());
    let transport = Arc::new(ScriptedTransport::default());
    let try_open = |config: RemoteConfig, plain_http| {
        let options = RemoteOptions {
            plain_http,
            ..options(&clock)
        };
        RemoteProvider::open(&config, None, transport.clone(), options).map(|_| ())
    };
    let with = |base: &str| {
        let mut config = RemoteConfig::new(base.into(), "m".into());
        config.dimensions = Some(4);
        config
    };
    assert_eq!(
        try_open(with("http://embed.example.test"), PlainHttp::Confirmed),
        Err(RemoteError::Endpoint(EndpointError::PlainHttpPublic))
    );
    assert_eq!(
        try_open(with("http://127.0.0.1:11434"), PlainHttp::Refuse),
        Err(RemoteError::Endpoint(EndpointError::PlainHttpUnconfirmed))
    );
    assert_eq!(
        try_open(with("http://127.0.0.1:11434"), PlainHttp::Confirmed),
        Ok(())
    );
    let mut blank = with("https://embed.example.test");
    blank.model = "  ".into();
    assert_eq!(try_open(blank, PlainHttp::Refuse), Err(RemoteError::Model));
    for change in [
        |c: &mut RemoteConfig| c.max_batch = 0,
        |c: &mut RemoteConfig| c.max_input_tokens = 0,
        |c: &mut RemoteConfig| c.timeout = Duration::ZERO,
        |c: &mut RemoteConfig| c.timeout = Duration::from_secs(601),
        |c: &mut RemoteConfig| c.timeout = Duration::MAX,
        |c: &mut RemoteConfig| c.dimensions = Some(0),
    ] {
        let mut config = with("https://embed.example.test");
        change(&mut config);
        assert_eq!(
            try_open(config, PlainHttp::Refuse),
            Err(RemoteError::Limits)
        );
    }
    assert!(transport.requests().is_empty());
}

#[test]
fn test_connection_reports_dimensions_support() {
    let run = |dimensions, replies| {
        let transport = Arc::new(ScriptedTransport::new(replies));
        let clock = Arc::new(FakeClock::default());
        let report = test_connection(
            &config(dimensions),
            key(),
            transport.clone(),
            options(&clock),
        );
        (report, transport.requests())
    };
    let (report, requests) = run(Some(2), vec![embeddings(&[vec![1.0, 1.0]])]);
    let report = report.unwrap();
    assert_eq!(report.host, "embed.example.test");
    assert_eq!(report.url, "https://embed.example.test/v1/embeddings");
    assert_eq!((report.dims, report.dimensions_accepted), (2, Some(true)));
    assert_eq!(requests[0].body["input"], json!([PROBE_TEXT]));

    let (report, requests) = run(
        Some(2),
        vec![status(400, None), embeddings(&[vec![1.0; 5]])],
    );
    assert_eq!(report.unwrap().dimensions_accepted, Some(false));
    assert!(requests[1].body.get("dimensions").is_none());

    let (report, _) = run(Some(2), vec![embeddings(&[vec![1.0; 5]])]);
    let report = report.unwrap();
    assert_eq!((report.dims, report.dimensions_accepted), (5, Some(false)));

    let (report, _) = run(None, vec![embeddings(&[vec![1.0; 3]])]);
    assert_eq!(report.unwrap().dimensions_accepted, None);
}

#[test]
fn errors_name_the_host_and_status_but_never_the_key_path_or_server_text() {
    let mut config = config(None);
    config.base_url = "https://embed.example.test/tenant-secret/v1".into();
    let clock = Arc::new(FakeClock::default());
    let mut text = String::new();
    for reply in [status(401, None), status(404, None), status(400, None)] {
        let transport = Arc::new(ScriptedTransport::new([reply]));
        let error = test_connection(&config, key(), transport, options(&clock)).unwrap_err();
        text.push_str(&format!("{error}\n{error:?}\n"));
    }
    let transport = Arc::new(ScriptedTransport::new([embeddings(&[vec![1.0]])]));
    let provider = RemoteProvider::open(&config, key(), transport, options(&clock)).unwrap();
    text.push_str(&format!("{provider:?}"));
    assert!(text.contains("embed.example.test") && text.contains("HTTP 401"));
    for secret in [KEY, "tenant-secret", "never shown"] {
        assert!(!text.contains(secret), "{secret} in {text}");
    }
}
