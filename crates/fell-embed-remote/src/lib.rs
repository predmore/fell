//! Remote embedding backend for Fell: an OpenAI-compatible `/v1/embeddings`
//! client (Ollama, LM Studio, llama.cpp server, vLLM, hosted providers).
//!
//! `fell-core` defines the provider interface and stays network-free. This
//! crate holds the only code that sends mail text to an embedding endpoint
//! the user chose. It has no chat or completion client and logs nothing.

mod endpoint;
mod provider;
mod source;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
mod transport;
mod ureq_transport;

pub use endpoint::{Endpoint, EndpointError, PlainHttp, is_local, is_local_ip};
pub use provider::{
    ConnectionReport, DEFAULT_CONCURRENCY, MAX_CONCURRENCY, PROBE_TEXT, RemoteError, RemoteOptions,
    RemoteProvider, test_connection,
};
pub use source::{RemoteSource, SharedKeyring, consented_endpoint};
pub use transport::{
    Clock, HttpRequest, HttpResponse, HttpTransport, SystemClock, TransportError, parse_retry_after,
};
pub use ureq_transport::UreqTransport;
