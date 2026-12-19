//! The background indexer reaching a remote endpoint through `RemoteSource`,
//! with a recording transport. No sockets and made-up keys only.
//!
//! The installed source is process-wide, so everything runs in one test.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fell_core::credentials::{KeyringError, PasswordStore};
use fell_core::{
    Account, AccountId, Address, ApiKey, ApiKeyRef, BackendKind, EmbeddingConfig, EmbeddingMode,
    Message, MessageHeaders, MessageId, RemoteConfig, RemoteConsent, RemoteId, RemoteRunOutcome,
    Store, ThreadId, set_remote_embedding_source,
};
use fell_embed_remote::test_support::embeddings;
use fell_embed_remote::{HttpRequest, HttpResponse, HttpTransport, RemoteSource, TransportError};

const KEY: &str = "sk-synthetic-indexing-5be1";
const HOST: &str = "embed.example.test";
const MODEL: &str = "text-embed";
const BODIES: [&str; 3] = [
    "the quarterly invoice is attached",
    "lunch on thursday?",
    "your parcel has shipped",
];

#[derive(Default)]
struct Keyring(Mutex<HashMap<String, String>>);

impl PasswordStore for Keyring {
    fn read(&self, key: &str) -> Result<String, KeyringError> {
        self.0
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or(KeyringError::Missing)
    }

    fn store(&self, key: &str, password: &str) -> Result<(), KeyringError> {
        self.0.lock().unwrap().insert(key.into(), password.into());
        Ok(())
    }

    fn remove(&self, key: &str) -> Result<(), KeyringError> {
        self.0.lock().unwrap().remove(key);
        Ok(())
    }
}

/// What the endpoint was sent.
#[derive(Debug, Clone)]
struct Sent {
    url: String,
    bearer: Option<String>,
    inputs: Vec<String>,
}

/// Answers every request with one unit vector per input and records it.
#[derive(Default)]
struct Recording(Mutex<Vec<Sent>>);

impl Recording {
    fn sent(&self) -> Vec<Sent> {
        self.0.lock().unwrap().clone()
    }
}

impl HttpTransport for Recording {
    fn post(&self, request: &HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let body: serde_json::Value = serde_json::from_slice(request.body).unwrap();
        let inputs: Vec<String> = body["input"]
            .as_array()
            .unwrap()
            .iter()
            .map(|input| input.as_str().unwrap().to_owned())
            .collect();
        let count = inputs.len();
        self.0.lock().unwrap().push(Sent {
            url: request.url.to_string(),
            bearer: request.bearer.map(|key| key.expose().to_owned()),
            inputs,
        });
        embeddings(&vec![vec![0.6, 0.8]; count])
    }
}

fn work() -> AccountId {
    AccountId("work".into())
}

fn message(id: &str, date: i64, body: &str) -> Message {
    Message {
        account_id: work(),
        headers: MessageHeaders {
            message_id: MessageId::new(id),
            proton_conversation_id: None,
            in_reply_to: None,
            references: Vec::new(),
            from: Address {
                name: None,
                email: "sender@example.test".into(),
            },
            subject: "Subject".into(),
            date_unix: date,
        },
        remote_id: RemoteId(format!("work:{id}")),
        thread_id: ThreadId::from_message_id(&MessageId::new(id)),
        snippet: body.into(),
        body_text: Some(body.into()),
        unread: true,
        folders: vec!["INBOX".into()],
        labels: Vec::new(),
        arrived_via: Vec::new(),
        to: Vec::new(),
        cc: Vec::new(),
        bcc: Vec::new(),
        starred: false,
        has_attachment: false,
        archived: false,
        snooze_until: None,
        list_id: None,
        reply_to: Some(Vec::new()),
        attachment_names: Vec::new(),
        parts: None,
    }
}

fn config(host: &str, reference: &ApiKeyRef) -> RemoteConfig {
    let mut config = RemoteConfig::new(format!("https://{host}/v1"), MODEL.into());
    config.dimensions = Some(2);
    config.api_key = Some(reference.clone());
    config
}

fn consent(host: &str, model: &str) -> RemoteConsent {
    RemoteConsent {
        host: host.into(),
        model: model.into(),
        plain_http: false,
    }
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out: {what}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Close the mailbox and open it again, so the indexer starts at once
/// instead of after its idle backoff.
fn reopen(store: Store, path: &Path) -> Store {
    drop(store);
    Store::open_existing(path).unwrap()
}

#[test]
fn remote_indexing_follows_consent_end_to_end() {
    let keyring = Arc::new(Keyring::default());
    let reference = ApiKeyRef::keyring(&work(), "remote-1");
    reference
        .store(keyring.as_ref(), &ApiKey::new(KEY.into()).unwrap())
        .unwrap();
    let transport = Arc::new(Recording::default());
    let source = Arc::new(RemoteSource::new(keyring.clone(), transport.clone()));
    source.set_config(&work(), Some(config(HOST, &reference)));
    set_remote_embedding_source(Some(source.clone()));

    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("mail.db");
    let store = Store::open(&path).unwrap();
    store
        .upsert_account(&Account {
            id: work(),
            display_name: "Work".into(),
            email: "work@example.test".into(),
            backend_kind: BackendKind::Bridge,
        })
        .unwrap();
    for (i, body) in BODIES.iter().enumerate() {
        store
            .upsert_message(&message(&format!("m{i}@x"), 100 + i as i64, body))
            .unwrap();
    }

    // Remote mode without consent sends nothing.
    std::thread::sleep(Duration::from_millis(400));
    assert!(transport.sent().is_empty());

    // Consent to another model, or another port on the host, sends nothing.
    let mut store = store;
    for other in [
        consent(HOST, "other-model"),
        consent(&format!("{HOST}:8443"), MODEL),
    ] {
        store
            .grant_remote_embedding_consent(&work(), &other, 1)
            .unwrap();
        store = reopen(store, &path);
        std::thread::sleep(Duration::from_millis(400));
        assert!(transport.sent().is_empty(), "{other:?}");
    }

    // Consent to this host and model builds the remote index.
    store
        .grant_remote_embedding_consent(&work(), &consent(HOST, MODEL), 2)
        .unwrap();
    store = reopen(store, &path);
    wait_until("remote index complete", || {
        store
            .embedding_index_status(&work())
            .unwrap()
            .is_some_and(|status| status.indexed == 3 && status.building_key.is_none())
    });
    let status = store.embedding_index_status(&work()).unwrap().unwrap();
    let active = status.active_key.unwrap();
    assert_eq!(active.provider.kind, fell_core::ProviderKind::Remote);
    assert_eq!(
        (active.provider.model.as_str(), active.provider.dims),
        (MODEL, 2)
    );
    let sent = transport.sent();
    assert!(sent.iter().all(|request| {
        request.url == format!("https://{HOST}/v1/embeddings")
            && request.bearer.as_deref() == Some(KEY)
    }));
    let mut inputs: Vec<String> = sent
        .into_iter()
        .flat_map(|request| request.inputs)
        .collect();
    inputs.sort();
    let mut expected: Vec<String> = BODIES.iter().map(|body| (*body).to_owned()).collect();
    expected.sort();
    assert_eq!(inputs, expected);

    // The ledger holds counts, not mail, URLs or the key.
    wait_until("ledger row", || {
        !store
            .remote_embedding_ledger(&work(), 10)
            .unwrap()
            .is_empty()
    });
    let ledger = store.remote_embedding_ledger(&work(), 10).unwrap();
    let run = &ledger[0];
    assert_eq!(
        (run.host.as_str(), run.outcome),
        (HOST, RemoteRunOutcome::Completed)
    );
    assert_eq!((run.messages, run.passages), (3, 3));
    let shown = format!("{ledger:?}");
    for secret in BODIES.iter().copied().chain([KEY, "https://", "/v1"]) {
        assert!(!shown.contains(secret), "{shown}");
    }

    // A new host needs fresh consent: nothing goes to either host.
    let before = transport.sent().len();
    source.set_config(&work(), Some(config("new.example.test", &reference)));
    store
        .upsert_message(&message("m3@x", 200, "a new private message"))
        .unwrap();
    store = reopen(store, &path);
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(transport.sent().len(), before);

    // Delete remote index and key.
    let mut embedding = EmbeddingConfig {
        mode: EmbeddingMode::Remote,
        remote: Some(config("new.example.test", &reference)),
    };
    let purged = store
        .purge_remote_embeddings(&work(), &mut embedding, keyring.as_ref())
        .unwrap();
    assert!(purged.consent && purged.indexes == 1);
    assert_eq!(embedding, EmbeddingConfig::default());
    assert!(keyring.0.lock().unwrap().is_empty());
    assert_eq!(store.remote_embedding_consent(&work()).unwrap(), None);
    assert_eq!(store.embedding_index_status(&work()).unwrap(), None);

    drop(store);
    set_remote_embedding_source(None);
}
