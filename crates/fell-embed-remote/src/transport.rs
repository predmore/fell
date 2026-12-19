//! The seam between the embedding client and HTTP, so most tests need no
//! sockets.

use std::time::{Duration, Instant};

use fell_core::ApiKey;
use url::Url;

/// One `POST` of a JSON body.
pub struct HttpRequest<'a> {
    pub url: &'a Url,
    pub body: &'a [u8],
    /// Sent as `Authorization: Bearer <key>` and nowhere else.
    pub bearer: Option<&'a ApiKey>,
    /// Deadline for connecting, sending and reading the whole response.
    pub timeout: Duration,
    /// Stop reading and fail with [`TransportError::TooLarge`] past this.
    pub max_response_bytes: usize,
}

pub struct HttpResponse {
    pub status: u16,
    /// The `Retry-After` header, when it gave a number of seconds.
    pub retry_after: Option<Duration>,
    pub body: Vec<u8>,
}

/// Transport failures. None carries a URL, header or body.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    #[error("the request timed out")]
    Timeout,
    #[error("could not connect")]
    Connect,
    /// Redirects are never followed: a redirect could move mail text to
    /// another host.
    #[error("the endpoint redirected the request")]
    Redirect,
    #[error("the response was too large")]
    TooLarge,
    #[error("the TLS certificate was not trusted")]
    Tls,
    /// A plain HTTP name resolved to an address outside loopback or LAN.
    #[error("a plain http:// endpoint resolved to a public address")]
    PublicAddress,
    #[error("the request failed")]
    Other,
}

/// Blocking HTTP for the embedding client. Implementations must not follow
/// redirects, must enforce `timeout` and `max_response_bytes`, must not log
/// bodies or headers, and for plain `http://` must connect only to loopback
/// or LAN addresses ([`crate::is_local_ip`]).
pub trait HttpTransport: Send + Sync {
    fn post(&self, request: &HttpRequest<'_>) -> Result<HttpResponse, TransportError>;
}

/// Time for deadlines and backoff, injectable so retry tests do not sleep.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    fn sleep(&self, duration: Duration);
}

pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// Parse a `Retry-After` value given in seconds. HTTP dates are ignored and
/// fall back to backoff.
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    value.trim().parse::<u64>().ok().map(Duration::from_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_accepts_seconds_only() {
        assert_eq!(parse_retry_after(" 3 "), Some(Duration::from_secs(3)));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2026 07:28:00 GMT"), None);
        assert_eq!(parse_retry_after("-1"), None);
    }
}
