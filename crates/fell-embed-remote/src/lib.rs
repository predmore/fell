//! Remote embedding backend for Fell: an OpenAI-compatible `/v1/embeddings`
//! client (Ollama, LM Studio, llama.cpp server, vLLM, hosted providers).
//!
//! `fell-core` defines the provider interface and stays network-free. This
//! crate holds the only code that sends mail text to an embedding endpoint
//! the user chose. It has no chat or completion client.

mod endpoint;

pub use endpoint::{Endpoint, EndpointError, PlainHttp, is_local, is_local_ip};
