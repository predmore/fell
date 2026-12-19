//! [`HttpTransport`] over ureq and rustls with the system trust store.

use std::io::{self, ErrorKind};
use std::sync::Arc;

use ureq::unversioned::{
    resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
    transport::{DefaultConnector, NextTimeout},
};

use crate::{
    HttpRequest, HttpResponse, HttpTransport, TransportError, is_local_ip, parse_retry_after,
};

/// The production transport. Build one per process and share it.
pub struct UreqTransport {
    agent: ureq::Agent,
}

impl UreqTransport {
    /// Fails with [`TransportError::Tls`] when the system has no trust
    /// anchors. Fell does not ship its own root store.
    pub fn new() -> Result<Self, TransportError> {
        use ureq::tls::{Certificate, RootCerts, TlsConfig, TlsProvider};
        let roots: Vec<Certificate<'static>> = rustls_native_certs::load_native_certs()
            .certs
            .iter()
            .map(|cert| Certificate::from_der(cert.as_ref()).to_owned())
            .collect();
        if roots.is_empty() {
            return Err(TransportError::Tls);
        }
        let tls = TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::new_with_certs(&roots))
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build();
        Ok(Self::with_tls(tls))
    }

    fn with_tls(tls: ureq::tls::TlsConfig) -> Self {
        let config = ureq::Agent::config_builder()
            // The resolver's addresses must be the ones connected to.
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .user_agent(concat!("fell/", env!("CARGO_PKG_VERSION")))
            .tls_config(tls)
            .build();
        Self {
            agent: ureq::Agent::with_parts(config, DefaultConnector::default(), LocalHttpResolver),
        }
    }

    /// A transport without TLS roots, for loopback tests over plain HTTP.
    #[cfg(any(test, feature = "test-support"))]
    pub fn plain_http_only() -> Self {
        Self::with_tls(ureq::tls::TlsConfig::default())
    }
}

impl HttpTransport for UreqTransport {
    fn post(&self, request: &HttpRequest<'_>) -> Result<HttpResponse, TransportError> {
        let mut builder = self
            .agent
            .post(request.url.as_str())
            .config()
            .timeout_global(Some(request.timeout))
            .build()
            .header("Content-Type", "application/json")
            .header("Accept", "application/json");
        if let Some(key) = request.bearer {
            builder = builder.header("Authorization", format!("Bearer {}", key.expose()));
        }
        let response = builder.send(request.body).map_err(classify)?;
        if response.status().is_redirection() {
            return Err(TransportError::Redirect);
        }
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(parse_retry_after);
        let body = response
            .into_body()
            .with_config()
            .limit(request.max_response_bytes as u64)
            .read_to_vec()
            .map_err(classify)?;
        Ok(HttpResponse {
            status,
            retry_after,
            body,
        })
    }
}

/// ureq errors can carry URLs and server text; keep only the class.
fn classify(error: ureq::Error) -> TransportError {
    match error {
        ureq::Error::Timeout(_) => TransportError::Timeout,
        ureq::Error::BodyExceedsLimit(_) => TransportError::TooLarge,
        ureq::Error::Io(error)
            if error
                .get_ref()
                .is_some_and(|inner| inner.is::<PublicAddressRefused>()) =>
        {
            TransportError::PublicAddress
        }
        ureq::Error::Io(error) if error.kind() == ErrorKind::TimedOut => TransportError::Timeout,
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed | ureq::Error::Io(_) => {
            TransportError::Connect
        }
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) | ureq::Error::TlsRequired => {
            TransportError::Tls
        }
        ureq::Error::TooManyRedirects | ureq::Error::RedirectFailed => TransportError::Redirect,
        _ => TransportError::Other,
    }
}

/// For plain `http://`, keep only the loopback and LAN addresses a name
/// resolves to, and refuse when none remain. The connector uses exactly
/// these addresses, so a `.local` or `localhost` name cannot reach the
/// internet unencrypted. A LAN host that also has a global IPv6 address
/// still connects over its local one.
#[derive(Debug)]
struct LocalHttpResolver;

/// Marks the resolver's refusal so it is not confused with other
/// permission errors, such as a firewall blocking the connection.
#[derive(Debug, thiserror::Error)]
#[error("plain http endpoint has no address on the local network")]
struct PublicAddressRefused;

impl Resolver for LocalHttpResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let mut addresses = DefaultResolver::default().resolve(uri, config, timeout)?;
        if uri.scheme_str() == Some("http") {
            let local: Vec<_> = addresses
                .iter()
                .copied()
                .filter(|address| is_local_ip(address.ip()))
                .collect();
            addresses.truncate(0);
            for address in local {
                addresses.push(address);
            }
            if addresses.is_empty() {
                return Err(ureq::Error::Io(io::Error::other(PublicAddressRefused)));
            }
        }
        Ok(addresses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_resolver_refusal_counts_as_a_public_address() {
        let refused = ureq::Error::Io(io::Error::other(PublicAddressRefused));
        assert_eq!(classify(refused), TransportError::PublicAddress);
        let firewall = ureq::Error::Io(io::Error::from(io::ErrorKind::PermissionDenied));
        assert_eq!(classify(firewall), TransportError::Connect);
    }
}
