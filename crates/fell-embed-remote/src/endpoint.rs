//! Turn a user-entered base URL into the one `/embeddings` URL Fell posts to,
//! and decide whether that URL may be used at all.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use url::{Host, Url};

/// Whether the user has confirmed sending mail text over plain HTTP to a
/// loopback or LAN address (#802). Public hosts always need HTTPS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlainHttp {
    Refuse,
    Confirmed,
}

/// A validated `POST` target for an OpenAI-compatible embeddings API.
#[derive(Clone, PartialEq, Eq)]
pub struct Endpoint {
    url: Url,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EndpointError {
    #[error("enter the endpoint as a full http:// or https:// URL")]
    Invalid,
    #[error("the endpoint must use https://")]
    UnsupportedScheme,
    #[error("put the API key in the key field, not in the URL")]
    Credentials,
    #[error("the endpoint URL cannot have a query or fragment")]
    QueryOrFragment,
    #[error("plain http:// is only allowed for this computer or your local network")]
    PlainHttpPublic,
    #[error("plain http:// to a local address needs your confirmation")]
    PlainHttpUnconfirmed,
}

impl Endpoint {
    /// Accept `https://host`, `https://host/v1`, `https://host/v1/` or
    /// `https://host/v1/embeddings` (and any other path prefix a gateway
    /// uses). An empty path means `/v1`. The result always ends in
    /// `/embeddings`.
    pub fn parse(base_url: &str, plain_http: PlainHttp) -> Result<Self, EndpointError> {
        let mut url = Url::parse(base_url.trim()).map_err(|_| EndpointError::Invalid)?;
        let host = url.host().ok_or(EndpointError::Invalid)?.to_owned();
        if !url.username().is_empty() || url.password().is_some() {
            return Err(EndpointError::Credentials);
        }
        if url.query().is_some() || url.fragment().is_some() {
            return Err(EndpointError::QueryOrFragment);
        }
        match url.scheme() {
            "https" => {}
            "http" if !is_local(&host) => return Err(EndpointError::PlainHttpPublic),
            "http" if plain_http == PlainHttp::Refuse => {
                return Err(EndpointError::PlainHttpUnconfirmed);
            }
            "http" => {}
            _ => return Err(EndpointError::UnsupportedScheme),
        }
        let path = url.path().trim_end_matches('/');
        let path = if path.ends_with("/embeddings") {
            path.to_owned()
        } else if path.is_empty() {
            "/v1/embeddings".to_owned()
        } else {
            format!("{path}/embeddings")
        };
        url.set_path(&path);
        Ok(Self { url })
    }

    /// The final URL, for display in Settings next to the base URL field.
    pub fn url(&self) -> &Url {
        &self.url
    }

    /// The host and any non-default port, for consent text, the activity
    /// indicator, the ledger and errors. Never includes the path.
    pub fn host(&self) -> String {
        let host = self.url.host_str().unwrap_or_default();
        match self.url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        }
    }

    pub fn is_plain_http(&self) -> bool {
        self.url.scheme() == "http"
    }
}

/// Only the host: paths can carry tenant or deployment names.
impl std::fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Endpoint")
            .field("host", &self.host())
            .finish_non_exhaustive()
    }
}

/// Loopback, RFC 1918, link-local, IPv6 unique-local, `localhost` and
/// `.local` names. A name is judged as written: the transport checks the
/// address it actually connects to.
pub fn is_local(host: &Host<String>) -> bool {
    match host {
        Host::Ipv4(ip) => is_local_v4(*ip),
        Host::Ipv6(ip) => is_local_v6(*ip),
        Host::Domain(name) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost") || name.ends_with(".local")
        }
    }
}

pub fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_local_v4(ip),
        IpAddr::V6(ip) => is_local_v6(ip),
    }
}

fn is_local_v4(ip: Ipv4Addr) -> bool {
    ip.is_loopback() || ip.is_private() || ip.is_link_local()
}

fn is_local_v6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_local_v4(v4);
    }
    let first = ip.segments()[0];
    ip.is_loopback() || (first & 0xffc0) == 0xfe80 || (first & 0xfe00) == 0xfc00
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(base: &str) -> String {
        Endpoint::parse(base, PlainHttp::Refuse)
            .unwrap()
            .url()
            .to_string()
    }

    #[test]
    fn base_urls_normalise_to_one_embeddings_url() {
        let want = "https://api.example.test/v1/embeddings";
        for base in [
            "https://api.example.test",
            "https://api.example.test/",
            "https://api.example.test/v1",
            "https://api.example.test/v1/",
            "https://api.example.test/v1/embeddings",
            "  https://API.example.test/v1/embeddings/ ",
        ] {
            assert_eq!(url(base), want, "{base}");
        }
        assert_eq!(
            url("https://gw.example.test/openai/v1"),
            "https://gw.example.test/openai/v1/embeddings"
        );
        // Encoded and non-ASCII prefixes are kept, not encoded twice.
        assert_eq!(
            url("https://gw.example.test/tenant%20name/v1"),
            "https://gw.example.test/tenant%20name/v1/embeddings"
        );
        assert_eq!(
            url("https://gw.example.test/t\u{eb}nant/v1"),
            "https://gw.example.test/t%C3%ABnant/v1/embeddings"
        );
        assert_eq!(
            url("https://gw.example.test:8443/api"),
            "https://gw.example.test:8443/api/embeddings"
        );
    }

    #[test]
    fn host_names_the_server_without_the_path() {
        let endpoint = Endpoint::parse(
            "https://gw.example.test:8443/tenant-7/v1",
            PlainHttp::Refuse,
        )
        .unwrap();
        assert_eq!(endpoint.host(), "gw.example.test:8443");
        assert!(!format!("{endpoint:?}").contains("tenant-7"));
        let default_port =
            Endpoint::parse("https://gw.example.test:443", PlainHttp::Refuse).unwrap();
        assert_eq!(default_port.host(), "gw.example.test");
        let ipv6 = Endpoint::parse("http://[::1]:8080", PlainHttp::Confirmed).unwrap();
        assert_eq!(ipv6.host(), "[::1]:8080");
    }

    #[test]
    fn urls_with_secrets_or_odd_schemes_are_refused() {
        for (base, error) in [
            ("api.example.test/v1", EndpointError::Invalid),
            ("", EndpointError::Invalid),
            ("ftp://api.example.test", EndpointError::UnsupportedScheme),
            ("file:///tmp/x", EndpointError::Invalid),
            (
                "https://user:pw@api.example.test",
                EndpointError::Credentials,
            ),
            ("https://token@api.example.test", EndpointError::Credentials),
            (
                "https://api.example.test/v1?key=x",
                EndpointError::QueryOrFragment,
            ),
            (
                "https://api.example.test/v1#x",
                EndpointError::QueryOrFragment,
            ),
        ] {
            assert_eq!(
                Endpoint::parse(base, PlainHttp::Confirmed),
                Err(error),
                "{base}"
            );
        }
    }

    #[test]
    fn plain_http_is_refused_for_public_hosts_even_when_confirmed() {
        for base in [
            "http://api.example.test/v1",
            "http://8.8.8.8:11434",
            "http://[2001:db8::1]/v1",
            "http://172.32.0.1",
            "http://localhost.example.test",
            "http://[::ffff:8.8.8.8]",
        ] {
            assert_eq!(
                Endpoint::parse(base, PlainHttp::Confirmed),
                Err(EndpointError::PlainHttpPublic),
                "{base}"
            );
        }
    }

    #[test]
    fn plain_http_to_loopback_or_lan_needs_confirmation() {
        for base in [
            "http://127.0.0.1:11434",
            "http://localhost:1234/v1",
            "http://[::1]:8080",
            "http://10.0.0.5",
            "http://172.16.4.2",
            "http://192.168.1.20:11434/v1",
            "http://169.254.10.1",
            "http://[fe80::1]",
            "http://[fd12:3456::1]",
            "http://[::ffff:192.168.1.2]",
            "http://gpu-box.local:8000",
        ] {
            assert_eq!(
                Endpoint::parse(base, PlainHttp::Refuse),
                Err(EndpointError::PlainHttpUnconfirmed),
                "{base}"
            );
            let endpoint = Endpoint::parse(base, PlainHttp::Confirmed).unwrap();
            assert!(endpoint.is_plain_http());
            assert!(endpoint.url().path().ends_with("/embeddings"));
        }
        // HTTPS to a local address needs no extra confirmation.
        let https = Endpoint::parse("https://127.0.0.1:8443", PlainHttp::Refuse).unwrap();
        assert!(!https.is_plain_http());
    }

    #[test]
    fn resolved_addresses_use_the_same_local_ranges() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.1",
            "::1",
            "fe80::2",
            "fd00::1",
        ] {
            assert!(is_local_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in ["8.8.8.8", "100.64.0.1", "2001:db8::1", "::ffff:1.1.1.1"] {
            assert!(!is_local_ip(ip.parse().unwrap()), "{ip}");
        }
    }
}
