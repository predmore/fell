//! The only HTTP client that reads remote content for the message renderer.

use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::io::{ErrorKind, Read};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use base64::Engine;
use futures::lock::Mutex;
use ureq::unversioned::{
    resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
    transport::{DefaultConnector, NextTimeout},
};
use url::Url;

const IMAGE_BYTES: usize = 4 * 1024 * 1024;
const PAGE_BYTES: usize = 12 * 1024 * 1024;
const PAGE_SOURCES: usize = 256;
// Allow at least one Base64 group after the longest supported MIME prefix.
const MIN_DATA_URI_BYTES: usize = "data:image/jpeg;base64,AAAA".len();
const FETCH_TIME: Duration = Duration::from_secs(3);
const PAGE_TIME: Duration = Duration::from_secs(12);
static AGENT: OnceLock<ureq::Agent> = OnceLock::new();

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    Unreachable(String),
    TimedOut,
    Address,
    Response,
    NotFound,
    Format,
    Damaged,
    Limit,
    PageLimit,
}

impl Failure {
    fn label(&self, compact: bool) -> String {
        match self {
            Self::Unreachable(_) if compact => "Couldn’t reach server".into(),
            Self::Unreachable(host) => format!("Couldn’t reach {host}"),
            Self::TimedOut if compact => "Timed out".into(),
            Self::TimedOut => "Image timed out".into(),
            Self::NotFound => "Image not found".into(),
            Self::Response if compact => "Server error".into(),
            Self::Address => "Image address blocked".into(),
            Self::Response => "Image server didn’t return an image".into(),
            Self::Format => "Unsupported format".into(),
            Self::Damaged => "Damaged image".into(),
            Self::Limit => "Image too large".into(),
            Self::PageLimit => "Download limit reached".into(),
        }
    }

    fn retryable(&self) -> bool {
        !matches!(self, Self::Limit | Self::PageLimit)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct UnavailableImages {
    first: Failure,
    count: usize,
    retryable: bool,
}

impl UnavailableImages {
    fn record(unavailable: &mut Option<Self>, error: Failure) {
        let retryable = error.retryable();
        let failure = unavailable.get_or_insert(Self {
            first: error,
            count: 0,
            retryable: false,
        });
        failure.count += 1;
        failure.retryable |= retryable;
    }

    pub(crate) fn label(&self, compact: bool) -> String {
        let noun = if self.count == 1 { "image" } else { "images" };
        match (&self.first, self.count) {
            (
                Failure::Limit
                | Failure::PageLimit
                | Failure::NotFound
                | Failure::TimedOut
                | Failure::Damaged,
                1,
            ) => self.first.label(compact),
            _ => format!(
                "{} {noun} unavailable · {}",
                self.count,
                self.first.label(compact)
            ),
        }
    }

    pub(crate) fn native_label(&self, compact: bool, retried: bool) -> String {
        let state = if retried {
            "still unavailable"
        } else {
            "unavailable"
        };
        let title = if self.count == 1 {
            format!("Image {state}")
        } else {
            format!("{} images {state}", self.count)
        };
        if compact {
            return title;
        }
        let reason = match &self.first {
            Failure::NotFound => "Not found".into(),
            Failure::TimedOut => "Timed out".into(),
            error => error.label(false),
        };
        format!("{title} · {reason}")
    }

    pub(crate) fn retryable(&self) -> bool {
        self.retryable
    }
}

/// One message's bounded downloads. The UI only changes the generation;
/// background jobs wait asynchronously for earlier work on the same mail.
#[derive(Default)]
pub(crate) struct Download {
    cache: Mutex<RasterCache>,
    generation: AtomicUsize,
    retry: AtomicUsize,
}

impl Download {
    pub(crate) fn job(self: &Arc<Self>) -> DownloadJob {
        DownloadJob {
            download: Arc::clone(self),
            generation: self.generation.load(Ordering::Acquire),
            retry: self.retry.load(Ordering::Acquire),
        }
    }

    pub(crate) fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn retry(&self) {
        self.retry.fetch_add(1, Ordering::Release);
    }
}

pub(crate) struct DownloadJob {
    download: Arc<Download>,
    generation: usize,
    retry: usize,
}

impl DownloadJob {
    #[cfg(test)]
    pub(crate) fn shares_cache(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.download, &other.download)
    }

    pub(crate) fn active(&self) -> bool {
        self.generation == self.download.generation.load(Ordering::Acquire)
    }

    async fn cache(&self) -> futures::lock::MutexGuard<'_, RasterCache> {
        let mut cache = self.download.cache.lock().await;
        if self.active() && self.retry > cache.retry {
            cache.retry = self.retry;
            cache.rasters.retain(|_, raster| raster.is_ok());
            cache.failed_bytes = 0;
        }
        cache
    }
}

type Raster = (&'static str, Arc<[u8]>);

#[derive(Default)]
struct RasterCache {
    rasters: HashMap<String, Result<Raster, (Failure, usize)>>,
    encoded_bytes: usize,
    failed_bytes: usize,
    retry: usize,
}

impl RasterCache {
    fn raster(
        &mut self,
        url: &str,
        deadline: Instant,
        job: &DownloadJob,
        agent: &ureq::Agent,
        bytes_read: &mut usize,
        accept: impl FnOnce(&Raster) -> Result<(), Failure>,
    ) -> Result<Raster, Failure> {
        if !job.active() {
            return Err(Failure::Address);
        }
        let mut source = fell_render::remote_image_url(url).ok_or(Failure::Address)?;
        if let Some(fragment) = source.find('#') {
            source.truncate(fragment);
        }
        let remaining = PAGE_BYTES.saturating_sub(self.encoded_bytes + self.failed_bytes);
        let has_room = self.rasters.len() < PAGE_SOURCES && remaining >= MIN_DATA_URI_BYTES;
        match self.rasters.entry(source) {
            Entry::Occupied(mut entry) => match entry.get() {
                Ok(raster) => {
                    let raster = raster.clone();
                    if let Err(error) = accept(&raster) {
                        if !job.active() {
                            return Err(Failure::Address);
                        }
                        // A full decode can discover damage after Web has cached
                        // the body. Record it as failed so Retry can replace it.
                        let (mime, bytes) = raster;
                        self.encoded_bytes -= encoded_len(mime, &bytes);
                        self.failed_bytes += bytes.len();
                        *bytes_read = bytes.len();
                        *entry.get_mut() = Err((error.clone(), *bytes_read));
                        return Err(error);
                    }
                    Ok(raster)
                }
                Err((error, spent)) => {
                    *bytes_read = *spent;
                    Err(error.clone())
                }
            },
            Entry::Vacant(entry) => {
                if Instant::now() >= deadline {
                    return Err(Failure::TimedOut);
                }
                if !has_room {
                    return Err(Failure::PageLimit);
                }
                // An image already on the wire belongs to the message, even
                // if the renderer that started it is being replaced.
                let result = fetch_raster(
                    agent,
                    entry.key(),
                    remaining,
                    deadline,
                    &|| job.active(),
                    bytes_read,
                );
                if !job.active() {
                    return Err(Failure::Address);
                }
                let result = result.and_then(|(mime, bytes)| {
                    let raster = (mime, Arc::from(bytes));
                    accept(&raster)?;
                    Ok(raster)
                });
                if !job.active() {
                    return Err(Failure::Address);
                }
                let result = match result {
                    Ok((mime, bytes)) => {
                        self.encoded_bytes += encoded_len(mime, &bytes);
                        Ok((mime, bytes))
                    }
                    Err(error) => {
                        self.failed_bytes += *bytes_read;
                        Err((error, *bytes_read))
                    }
                };
                entry.insert(result).clone().map_err(|(error, _)| error)
            }
        }
    }
}

pub(crate) async fn inline_page(
    mail: &fell_render::WebMail,
    scheme: &str,
    text: Option<&fell_render::WebTextStyle>,
    job: &DownloadJob,
    requested: impl Fn() -> bool,
) -> (String, Result<(), UnavailableImages>) {
    inline_page_using(mail, scheme, text, job, requested, AGENT.get_or_init(agent)).await
}

async fn inline_page_using(
    mail: &fell_render::WebMail,
    scheme: &str,
    text: Option<&fell_render::WebTextStyle>,
    job: &DownloadJob,
    requested: impl Fn() -> bool,
    agent: &ureq::Agent,
) -> (String, Result<(), UnavailableImages>) {
    let mut cache = job.cache().await;
    let deadline = Instant::now() + PAGE_TIME;
    inline_page_with(
        mail,
        scheme,
        text,
        PAGE_BYTES,
        deadline,
        || requested() && job.active(),
        |url, limit, bytes_read| {
            let (mime, bytes) = cache.raster(url, deadline, job, agent, bytes_read, |_| Ok(()))?;
            if encoded_len(mime, &bytes) > limit {
                return Err(Failure::PageLimit);
            }
            Ok(data_uri(mime, &bytes))
        },
    )
}

fn inline_page_with(
    mail: &fell_render::WebMail,
    scheme: &str,
    text: Option<&fell_render::WebTextStyle>,
    mut remaining: usize,
    deadline: Instant,
    allowed: impl Fn() -> bool,
    mut fetch: impl FnMut(&str, usize, &mut usize) -> Result<String, Failure>,
) -> (String, Result<(), UnavailableImages>) {
    let mut fetched: HashMap<String, Result<String, Failure>> = HashMap::new();
    let mut unavailable = None;
    let mut limited = false;
    let mut failed = |error: Failure| {
        if error == Failure::PageLimit && std::mem::replace(&mut limited, true) {
            return None;
        }
        UnavailableImages::record(&mut unavailable, error);
        None
    };
    let html = mail.page_with_remote_images(scheme, text, |url| {
        if !allowed() {
            return None;
        }
        if remaining < MIN_DATA_URI_BYTES {
            return failed(Failure::PageLimit);
        }
        let image = match fetched.entry(url.to_owned()) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => {
                let mut bytes_read = 0;
                let result = if Instant::now() >= deadline {
                    Err(Failure::TimedOut)
                } else {
                    fetch(url, remaining, &mut bytes_read)
                };
                let image = entry.insert(result);
                if let Err(error) = image {
                    // Failed bodies still spent network bytes. A successful
                    // one is charged its larger encoded length below.
                    remaining = remaining.saturating_sub(bytes_read);
                    return failed(error.clone());
                }
                image
            }
        };
        match image {
            Ok(data) if data.len() <= remaining => {
                remaining -= data.len();
                Some(data.clone())
            }
            Ok(_) => failed(Failure::PageLimit),
            Err(_) => None,
        }
    });
    (html, unavailable.map_or(Ok(()), Err))
}

/// Decode the same validated rasters without building a WebKit page.
pub(crate) async fn native_page(
    urls: &[String],
    previous: super::native::RemotePictures,
    job: &DownloadJob,
    requested: impl Fn() -> bool,
) -> (super::native::RemotePictures, Option<UnavailableImages>) {
    native_page_with(urls, previous, job, requested, AGENT.get_or_init(agent)).await
}

async fn native_page_with(
    urls: &[String],
    mut pictures: super::native::RemotePictures,
    job: &DownloadJob,
    requested: impl Fn() -> bool,
    agent: &ureq::Agent,
) -> (super::native::RemotePictures, Option<UnavailableImages>) {
    let mut cache = job.cache().await;
    let active = || requested() && job.active();
    let mut unavailable = None;
    let mut limited = false;
    let mut seen = HashSet::new();
    let deadline = Instant::now() + PAGE_TIME;
    for url in urls {
        if !active() {
            break;
        }
        if pictures.contains(url) || !seen.insert(url) {
            continue;
        }
        let mut decoded = Ok(());
        let raster = cache.raster(url, deadline, job, agent, &mut 0, |(_, bytes)| {
            if !active() {
                // The other renderer can still use an image already fetched.
                return Ok(());
            }
            decoded = pictures.insert(url, bytes);
            // An exhausted native decode budget leaves the compressed image
            // available for Web. Only a damaged body should fail the download.
            match decoded {
                Err(Failure::Damaged) => Err(Failure::Damaged),
                _ => Ok(()),
            }
        });
        if !active() {
            break;
        }
        match raster.and(decoded) {
            Err(Failure::PageLimit) if std::mem::replace(&mut limited, true) => {}
            Err(error) => UnavailableImages::record(&mut unavailable, error),
            Ok(_) => {}
        }
    }
    (pictures, unavailable)
}

fn agent() -> ureq::Agent {
    use ureq::tls::{Certificate, RootCerts, TlsConfig};
    let roots = rustls_native_certs::load_native_certs()
        .certs
        .iter()
        .map(|cert| Certificate::from_der(cert.as_ref()).to_owned())
        .collect::<Vec<_>>();
    let tls = TlsConfig::builder()
        .root_certs(RootCerts::new_with_certs(&roots))
        .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .build();
    ureq::Agent::with_parts(
        agent_config(tls),
        DefaultConnector::default(),
        PublicResolver,
    )
}

fn agent_config(tls: ureq::tls::TlsConfig) -> ureq::config::Config {
    ureq::Agent::config_builder()
        .proxy(None)
        .max_redirects(0)
        .max_idle_connections(0)
        .timeout_global(Some(FETCH_TIME))
        .timeout_resolve(Some(FETCH_TIME))
        .tls_config(tls)
        .build()
}

#[derive(Debug)]
struct PublicResolver;

impl Resolver for PublicResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let addresses = DefaultResolver::default().resolve(uri, config, timeout)?;
        // With no proxy the TCP connector uses these exact addresses. A
        // second DNS lookup cannot replace them with a private address.
        if addresses
            .iter()
            .any(|addr| fell_render::address_is_blocked(addr.ip()))
        {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(addresses)
    }
}

fn unreachable(url: Option<&Url>) -> Failure {
    Failure::Unreachable(url.and_then(Url::host_str).unwrap_or_default().to_owned())
}

#[cfg(test)]
fn fetch(
    agent: &ureq::Agent,
    source: &str,
    encoded_limit: usize,
    deadline: Instant,
    allowed: &impl Fn() -> bool,
    bytes_read: &mut usize,
) -> Result<String, Failure> {
    let (mime, bytes) = fetch_raster(agent, source, encoded_limit, deadline, allowed, bytes_read)?;
    Ok(data_uri(mime, &bytes))
}

fn data_uri(mime: &str, bytes: &[u8]) -> String {
    let mut data = format!("data:{mime};base64,");
    base64::engine::general_purpose::STANDARD.encode_string(bytes, &mut data);
    data
}

fn encoded_len(mime: &str, bytes: &[u8]) -> usize {
    data_uri_prefix(mime) + bytes.len().div_ceil(3) * 4
}

fn data_uri_prefix(mime: &str) -> usize {
    "data:;base64,".len() + mime.len()
}

fn fetch_raster(
    agent: &ureq::Agent,
    source: &str,
    encoded_limit: usize,
    deadline: Instant,
    allowed: &impl Fn() -> bool,
    bytes_read: &mut usize,
) -> Result<(&'static str, Vec<u8>), Failure> {
    let mut url = if source.starts_with("//") {
        Url::parse(&format!("https:{source}"))
    } else {
        Url::parse(source)
    }
    .map_err(|_| Failure::Address)?;
    let deadline = deadline.min(Instant::now() + FETCH_TIME);
    for _ in 0..=3 {
        url.set_fragment(None);
        let time = deadline.saturating_duration_since(Instant::now());
        if time.is_zero() {
            return Err(Failure::TimedOut);
        }
        if !allowed()
            || !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || fell_render::targets_private_network(url.as_str())
        {
            return Err(Failure::Address);
        }
        // No cookie jar, credentials, client referrer, or redirect headers.
        let response = agent
            .get(url.as_str())
            .header("Accept", "image/png,image/jpeg,image/gif")
            .config()
            .timeout_global(Some(time))
            .build()
            .call()
            .map_err(|error| match error {
                ureq::Error::Timeout(_) => Failure::TimedOut,
                ureq::Error::StatusCode(404) => Failure::NotFound,
                ureq::Error::StatusCode(_) => Failure::Response,
                _ => unreachable(Some(&url)),
            })?;
        if response.status().is_redirection() {
            let target = response
                .headers()
                .get("location")
                .and_then(|header| header.to_str().ok())
                .ok_or(Failure::Response)?;
            let next = url.join(target).map_err(|_| Failure::Address)?;
            if url.scheme() == "https" && next.scheme() != "https" {
                return Err(Failure::Address);
            }
            url = next;
            continue;
        }
        let (mime, format) = match response.body().mime_type() {
            Some("image/png") => ("image/png", image::ImageFormat::Png),
            Some("image/jpeg") => ("image/jpeg", image::ImageFormat::Jpeg),
            Some("image/gif") => ("image/gif", image::ImageFormat::Gif),
            _ => return Err(Failure::Format),
        };
        let limit = (encoded_limit.saturating_sub(data_uri_prefix(mime)) / 4 * 3).min(IMAGE_BYTES);
        if limit == 0 {
            return Err(Failure::PageLimit);
        }
        let bytes = read_raster_body(
            response.into_body().into_reader(),
            &url,
            limit,
            allowed,
            bytes_read,
        )?;
        check_raster(&bytes, format)?;
        return Ok((mime, bytes));
    }
    Err(Failure::Response)
}

fn read_raster_body(
    reader: impl Read,
    url: &Url,
    limit: usize,
    allowed: &impl Fn() -> bool,
    bytes_read: &mut usize,
) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    let mut reader = reader.take(limit as u64 + 1);
    let mut chunk = [0; 16 * 1024];
    loop {
        if !allowed() {
            return Err(Failure::Address);
        }
        let read = match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == ErrorKind::TimedOut => return Err(Failure::TimedOut),
            Err(_) => return Err(unreachable(Some(url))),
        };
        *bytes_read += read;
        bytes.extend_from_slice(&chunk[..read]);
    }
    if !allowed() {
        return Err(Failure::Address);
    }
    if bytes.len() > limit {
        return Err(Failure::Limit);
    }
    Ok(bytes)
}

fn check_raster(bytes: &[u8], format: image::ImageFormat) -> Result<(), Failure> {
    if image::guess_format(bytes).ok() != Some(format) {
        return Err(Failure::Damaged);
    }
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), format);
    reader.limits(super::native::image_limits());
    match reader.into_dimensions() {
        Ok((0, _) | (_, 0)) => Err(Failure::Damaged),
        Ok((width, height)) if super::native::raster_allowed(width, height) => Ok(()),
        Ok(_) | Err(image::ImageError::Limits(_)) => Err(Failure::Limit),
        Err(_) => Err(Failure::Damaged),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::{BufRead, BufReader, Write};
    use std::net::{Ipv4Addr, TcpListener, TcpStream};

    const HOST: &str = "images.example.test";

    #[test]
    fn an_interruption_between_short_reads_does_not_discard_the_body() {
        struct Interrupted<'a> {
            calls: usize,
            bytes: &'a [u8],
        }

        impl Read for Interrupted<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                self.calls += 1;
                if self.calls == 2 {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                let count = buffer.len().min(3);
                self.bytes.read(&mut buffer[..count])
            }
        }

        let body = b"complete image payload";
        let reader = Interrupted {
            calls: 0,
            bytes: body,
        };
        let url = Url::parse("https://images.example.test/image.png").unwrap();
        let mut bytes_read = 0;
        let bytes = read_raster_body(reader, &url, body.len(), &|| true, &mut bytes_read).unwrap();
        assert_eq!(bytes, body);
        assert_eq!(bytes_read, body.len());
    }

    #[test]
    fn single_damaged_and_timed_out_images_have_short_labels() {
        let first = check_raster(b"bad PNG", image::ImageFormat::Png).unwrap_err();
        let mut failure = UnavailableImages {
            first,
            count: 1,
            retryable: true,
        };
        assert_eq!(failure.label(true), "Damaged image");
        assert_eq!(failure.label(false), "Damaged image");
        failure.first = Failure::TimedOut;
        assert_eq!(failure.label(true), "Timed out");
        assert_eq!(failure.label(false), "Image timed out");
    }

    #[test]
    fn excessive_dimensions_report_the_image_size_limit() {
        // PNG signature and IHDR for a 600 × 200,000 RGB image.
        let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x02\x58\0\x03\x0d\x40\x08\x02\0\0\0\xa6\x46\xf8\x77";
        assert_eq!(
            check_raster(png, image::ImageFormat::Png),
            Err(Failure::Limit)
        );
        assert_eq!(
            UnavailableImages {
                first: Failure::Limit,
                count: 1,
                retryable: false,
            }
            .label(false),
            "Image too large",
        );
    }

    #[derive(Debug)]
    struct LoopbackResolver;

    impl Resolver for LoopbackResolver {
        fn resolve(
            &self,
            uri: &ureq::http::Uri,
            _: &ureq::config::Config,
            _: NextTimeout,
        ) -> Result<ResolvedSocketAddrs, ureq::Error> {
            // Only the synthetic public hostname is routed to the fixture.
            // fetch still validates every URL before issuing a request.
            assert_eq!(uri.host(), Some(HOST), "{uri}");
            let mut addresses = self.empty();
            addresses.push((Ipv4Addr::LOCALHOST, uri.port_u16().unwrap()).into());
            Ok(addresses)
        }
    }

    fn accept(listener: &TcpListener) -> TcpStream {
        let deadline = Instant::now() + FETCH_TIME;
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_read_timeout(Some(FETCH_TIME)).unwrap();
                    stream.set_write_timeout(Some(FETCH_TIME)).unwrap();
                    return stream;
                }
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => panic!("waiting for fixture request: {error}"),
            }
        }
    }

    fn read_request(stream: impl Read, path: &str) {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, format!("GET {path} HTTP/1.1\r\n"));
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).unwrap() > 0);
            if line == "\r\n" {
                break;
            }
        }
    }

    fn respond(mut stream: impl Read + Write, path: &str, headers: &str, body: &[u8]) {
        read_request(&mut stream, path);
        send_response(stream, headers, body);
    }

    fn send_response(mut stream: impl Write, headers: &str, body: &[u8]) {
        write!(
            stream,
            "HTTP/1.1 {headers}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len(),
        )
        .unwrap();
        if let Err(error) = stream.write_all(body).and_then(|()| stream.flush()) {
            assert!(
                matches!(
                    error.kind(),
                    std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::ConnectionReset
                ),
                "writing fixture response: {error}"
            );
        }
    }

    fn png_fixture() -> Vec<u8> {
        png_fixture_with_size(2, 2)
    }

    fn png_fixture_with_size(width: u32, height: u32) -> Vec<u8> {
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(width, height)
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        png.into_inner()
    }

    fn image_server() -> (TcpListener, ureq::Agent) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let client = ureq::Agent::with_parts(
            agent_config(ureq::tls::TlsConfig::default()),
            DefaultConnector::default(),
            LoopbackResolver,
        );
        (listener, client)
    }

    fn no_request(listener: &TcpListener) {
        assert!(matches!(listener.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock));
    }

    const PNG_OK: &str = "200 OK\r\nContent-Type: image/png";

    #[test]
    fn a_small_native_image_still_fits_after_a_larger_one_exceeds_the_budget() {
        use futures::executor::block_on;

        let (listener, client) = image_server();
        let port = listener.local_addr().unwrap().port();
        let urls = ["large.png", "small.png"].map(|file| format!("http://{HOST}:{port}/{file}"));
        let job = Arc::new(Download::default()).job();
        block_on(job.cache()).encoded_bytes = PAGE_BYTES - 1024;

        std::thread::scope(|scope| {
            scope.spawn(|| {
                respond(accept(&listener), "/large.png", PNG_OK, &[0; 2048]);
                respond(accept(&listener), "/small.png", PNG_OK, &png_fixture());
            });
            let (pictures, failure) = block_on(native_page_with(
                &urls,
                Default::default(),
                &job,
                || true,
                &client,
            ));
            assert!(!pictures.contains(&urls[0]));
            assert!(pictures.contains(&urls[1]));
            assert!(matches!(
                failure,
                Some(UnavailableImages {
                    first: Failure::Limit,
                    count: 1,
                    ..
                })
            ));
        });
        no_request(&listener);
    }

    #[test]
    fn an_exhausted_download_budget_still_displays_later_cached_images() {
        use futures::executor::block_on;

        let (listener, client) = image_server();
        let port = listener.local_addr().unwrap().port();
        let urls = ["large.png", "small.png"].map(|file| format!("http://{HOST}:{port}/{file}"));
        let job = Arc::new(Download::default()).job();
        let mut cache = block_on(job.cache());
        cache.encoded_bytes = PAGE_BYTES;
        cache
            .rasters
            .insert(urls[1].clone(), Ok(("image/png", Arc::from(png_fixture()))));
        drop(cache);

        let (pictures, failure) = block_on(native_page_with(
            &urls,
            Default::default(),
            &job,
            || true,
            &client,
        ));
        assert!(!pictures.contains(&urls[0]));
        assert!(pictures.contains(&urls[1]));
        assert!(matches!(
            failure,
            Some(UnavailableImages {
                first: Failure::PageLimit,
                count: 1,
                ..
            })
        ));
        no_request(&listener);
    }

    #[test]
    fn a_raster_over_the_native_decode_budget_is_still_available_to_web() {
        use futures::executor::block_on;

        let (listener, client) = image_server();
        let port = listener.local_addr().unwrap().port();
        let map = format!("http://{HOST}:{port}/map.png");
        let mail = fell_render::WebMail::prepare(&format!(r#"<img src="{map}">"#));
        let job = Arc::new(Download::default()).job();
        let png = png_fixture();
        let mut pictures = super::super::native::RemotePictures::default();
        pictures
            .insert("first", &png_fixture_with_size(4096, 2048))
            .unwrap();

        std::thread::scope(|scope| {
            scope.spawn(|| respond(accept(&listener), "/map.png", PNG_OK, &png));
            let (pictures, failure) = block_on(native_page_with(
                std::slice::from_ref(&map),
                pictures,
                &job,
                || true,
                &client,
            ));
            assert!(!pictures.contains(&map));
            assert!(matches!(
                failure,
                Some(UnavailableImages {
                    first: Failure::Limit,
                    count: 1,
                    ..
                })
            ));
        });

        let (html, result) = block_on(inline_page_using(
            &mail,
            "light",
            None,
            &job,
            || true,
            &client,
        ));
        assert!(result.is_ok());
        assert!(html.contains("data:image/png"));
        let cache = block_on(job.cache());
        assert_eq!(cache.encoded_bytes, encoded_len("image/png", &png));
        assert_eq!(cache.failed_bytes, 0);
        no_request(&listener);
    }

    #[test]
    fn native_retry_does_not_keep_the_budget_of_a_rejected_raster() {
        check_retry_after_decode_failure(false);
    }

    #[test]
    fn native_retry_recovers_a_damaged_raster_first_downloaded_for_web() {
        check_retry_after_decode_failure(true);
    }

    fn check_retry_after_decode_failure(web_first: bool) {
        use futures::executor::block_on;

        let (listener, client) = image_server();
        let port = listener.local_addr().unwrap().port();
        let urls = ["retry.png", "small.png"].map(|file| format!("http://{HOST}:{port}/{file}"));
        let download = Arc::new(Download::default());
        let job = download.job();
        let png = png_fixture();
        let mut damaged = png.clone();
        let idat = damaged.windows(4).position(|kind| kind == b"IDAT").unwrap();
        damaged[idat + 4] ^= 0xff;
        assert!(check_raster(&damaged, image::ImageFormat::Png).is_ok());
        let picture_bytes = encoded_len("image/png", &png);

        let pictures = std::thread::scope(|scope| {
            scope.spawn(|| {
                respond(accept(&listener), "/retry.png", PNG_OK, &damaged);
                respond(accept(&listener), "/small.png", PNG_OK, &png);
            });
            if web_first {
                let [first, second] = &urls;
                let mail = fell_render::WebMail::prepare(&format!(
                    r#"<img src="{first}"><img src="{second}">"#
                ));
                let (_, result) = block_on(inline_page_using(
                    &mail,
                    "light",
                    None,
                    &job,
                    || true,
                    &client,
                ));
                assert!(result.is_ok());
            }
            let (pictures, failure) = block_on(native_page_with(
                &urls,
                Default::default(),
                &job,
                || true,
                &client,
            ));
            assert!(!pictures.contains(&urls[0]));
            assert!(pictures.contains(&urls[1]));
            assert!(matches!(
                failure,
                Some(UnavailableImages {
                    first: Failure::Damaged,
                    count: 1,
                    ..
                })
            ));
            pictures
        });
        {
            let cache = block_on(job.cache());
            assert_eq!(cache.encoded_bytes, picture_bytes);
            assert_eq!(cache.failed_bytes, damaged.len());
        }
        no_request(&listener);

        download.retry();
        let retry = download.job();
        std::thread::scope(|scope| {
            scope.spawn(|| respond(accept(&listener), "/retry.png", PNG_OK, &png));
            let (pictures, failure) =
                block_on(native_page_with(&urls, pictures, &retry, || true, &client));
            assert!(pictures.contains(&urls[0]));
            assert!(pictures.contains(&urls[1]));
            assert!(failure.is_none());
        });
        let cache = block_on(retry.cache());
        assert_eq!(cache.encoded_bytes, 2 * picture_bytes);
        assert_eq!(cache.failed_bytes, 0);
        no_request(&listener);
    }

    #[test]
    fn an_untried_url_can_download_in_the_next_renderers_time_budget() {
        use futures::executor::block_on;

        let (listener, client) = image_server();
        let port = listener.local_addr().unwrap().port();
        let map = format!("http://{HOST}:{port}/map.png");
        let mail = fell_render::WebMail::prepare(&format!(r#"<img src="{map}">"#));
        let download = Arc::new(Download::default());
        let job = download.job();
        let mut cache = block_on(job.cache());
        assert!(matches!(
            cache.raster(&map, Instant::now(), &job, &client, &mut 0, |_| Ok(())),
            Err(Failure::TimedOut)
        ));
        assert!(cache.rasters.is_empty());
        drop(cache);
        no_request(&listener);

        std::thread::scope(|scope| {
            scope.spawn(|| respond(accept(&listener), "/map.png", PNG_OK, &png_fixture()));
            let (html, result) = block_on(inline_page_using(
                &mail,
                "light",
                None,
                &download.job(),
                || true,
                &client,
            ));
            assert!(result.is_ok());
            assert!(html.contains("data:image/png"));
        });
        no_request(&listener);
    }

    #[test]
    fn an_in_flight_native_image_survives_the_switch_to_web() {
        use futures::executor::block_on;
        use std::future::Future;
        use std::sync::atomic::AtomicBool;
        use std::task::{Context, Poll, Waker};

        let (listener, client) = image_server();
        let port = listener.local_addr().unwrap().port();
        let native_url = format!(
            "http://{}:{port}/path/../map.png",
            HOST.to_ascii_uppercase()
        );
        let mail = fell_render::WebMail::prepare(&format!(r#"<img src="{native_url}">"#));
        let urls = [native_url];
        let download = Arc::new(Download::default());
        let native = download.job();
        let web = download.job();
        let requested = AtomicBool::new(true);

        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                block_on(native_page_with(
                    &urls,
                    Default::default(),
                    &native,
                    || requested.load(Ordering::Acquire),
                    &client,
                ))
            });
            let mut stream = accept(&listener);
            read_request(&mut stream, "/map.png");
            requested.store(false, Ordering::Release);
            let mut render = std::pin::pin!(inline_page_using(
                &mail,
                "light",
                None,
                &web,
                || true,
                &client
            ));
            assert!(matches!(
                render
                    .as_mut()
                    .poll(&mut Context::from_waker(Waker::noop())),
                Poll::Pending
            ));
            no_request(&listener);
            send_response(stream, PNG_OK, &png_fixture());
            assert!(!worker.join().unwrap().0.contains(&urls[0]));
            let (html, result) = block_on(render);
            assert!(result.is_ok());
            assert_eq!(html.matches("data:image/png").count(), 1);
        });
        no_request(&listener);
    }

    #[test]
    fn web_first_downloads_are_reused_by_native_and_retry_only_fetches_failures() {
        use futures::executor::block_on;

        let (listener, client) = image_server();
        let port = listener.local_addr().unwrap().port();
        let map = format!("http://{HOST}:{port}/map.png");
        let missing = format!("http://{HOST}:{port}/missing.png");
        let mail =
            fell_render::WebMail::prepare(&format!(r#"<img src="{map}"><img src="{missing}">"#));
        let urls = [map, missing];
        let download = Arc::new(Download::default());
        let web = download.job();

        let (html, result) = block_on(inline_page_using(
            &mail,
            "light",
            None,
            &web,
            || false,
            &client,
        ));
        assert!(result.is_ok());
        assert!(!html.contains("data:image/png"));
        no_request(&listener);

        std::thread::scope(|scope| {
            scope.spawn(|| {
                let png = png_fixture();
                respond(accept(&listener), "/map.png", PNG_OK, &png);
                respond(accept(&listener), "/missing.png", "404 Not Found", b"");
            });
            let (html, result) = block_on(inline_page_using(
                &mail,
                "light",
                None,
                &web,
                || true,
                &client,
            ));
            assert!(result.is_err());
            assert_eq!(html.matches("data:image/png").count(), 1);
        });
        let native = download.job();
        let (pictures, failure) = block_on(native_page_with(
            &urls,
            Default::default(),
            &native,
            || true,
            &client,
        ));
        assert!(pictures.contains(&urls[0]));
        assert!(failure.is_some());
        no_request(&listener);

        download.retry();
        std::thread::scope(|scope| {
            scope.spawn(|| respond(accept(&listener), "/missing.png", PNG_OK, &png_fixture()));
            let (pictures, failure) = block_on(native_page_with(
                &urls,
                pictures,
                &download.job(),
                || true,
                &client,
            ));
            assert!(pictures.contains(&urls[0]));
            assert!(pictures.contains(&urls[1]));
            assert!(failure.is_none());
        });
        no_request(&listener);
    }

    #[test]
    fn revoking_an_in_flight_download_discards_its_result_and_stops_remaining_requests() {
        use futures::executor::block_on;

        let (listener, client) = image_server();
        let port = listener.local_addr().unwrap().port();
        let map = format!("http://{HOST}:{port}/map.png");
        let next = format!("http://{HOST}:{port}/next.png");
        let mail =
            fell_render::WebMail::prepare(&format!(r#"<img src="{map}"><img src="{next}">"#));
        let urls = [map];
        let download = Arc::new(Download::default());
        let old = download.job();

        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                block_on(inline_page_using(
                    &mail,
                    "light",
                    None,
                    &old,
                    || true,
                    &client,
                ))
            });
            let mut stream = accept(&listener);
            read_request(&mut stream, "/map.png");
            download.cancel();
            no_request(&listener);
            send_response(stream, PNG_OK, &png_fixture());
            let (html, _) = worker.join().unwrap();
            assert!(!html.contains("data:image/png"));
        });
        no_request(&listener);
        assert!(block_on(download.cache.lock()).rasters.is_empty());

        let fresh = Arc::new(Download::default()).job();
        std::thread::scope(|scope| {
            scope.spawn(|| respond(accept(&listener), "/map.png", PNG_OK, &png_fixture()));
            let (pictures, failure) = block_on(native_page_with(
                &urls,
                Default::default(),
                &fresh,
                || true,
                &client,
            ));
            assert!(pictures.contains(&urls[0]));
            assert!(failure.is_none());
        });
        no_request(&listener);
    }

    #[test]
    fn fetch_follows_http_redirects_and_checks_each_target() {
        use rustls::pki_types::PrivateKeyDer;
        use rustls::{ServerConfig, ServerConnection, StreamOwned};
        use ureq::tls::{Certificate, RootCerts, TlsConfig};

        let http = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let https = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        http.set_nonblocking(true).unwrap();
        https.set_nonblocking(true).unwrap();
        let port = http.local_addr().unwrap().port();
        let https_port = https.local_addr().unwrap().port();
        let fixture = rcgen::generate_simple_self_signed(vec![HOST.into()]).unwrap();
        let cert = fixture.cert.der();
        let key = PrivateKeyDer::Pkcs8(fixture.key_pair.serialize_der().into());
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let server = ServerConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.clone()], key)
            .unwrap();
        let tls = TlsConfig::builder()
            .root_certs(RootCerts::new_with_certs(&[Certificate::from_der(
                cert.as_ref(),
            )
            .to_owned()]))
            .unversioned_rustls_crypto_provider(provider)
            .build();
        let client = ureq::Agent::with_parts(
            agent_config(tls),
            DefaultConnector::default(),
            LoopbackResolver,
        );
        let encoded = "R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7"; // 1 × 1 GIF
        let gif = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        let data = format!("data:image/gif;base64,{encoded}");
        let http_url = |path| format!("http://{HOST}:{port}{path}");

        std::thread::scope(|scope| {
            scope.spawn(|| {
                for (path, header) in [
                    (
                        "/start",
                        "301 Moved Permanently\r\nLocation: /next".to_owned(),
                    ),
                    ("/next", "302 Found\r\nLocation: /image".to_owned()),
                ] {
                    respond(accept(&http), path, &header, b"");
                }
                for _ in 0..2 {
                    respond(
                        accept(&http),
                        "/image",
                        "200 OK\r\nContent-Type: image/gif",
                        &gif,
                    );
                }
                for (path, target) in [
                    ("/loopback", format!("http://127.0.0.1:{port}/image")),
                    ("/private", "http://10.0.0.1/image".into()),
                    ("/scheme", format!("ftp://{HOST}:{port}/image")),
                ] {
                    respond(
                        accept(&http),
                        path,
                        &format!("302 Found\r\nLocation: {target}"),
                        b"",
                    );
                }
            });
            scope.spawn(|| {
                let conn = ServerConnection::new(Arc::new(server)).unwrap();
                let tls = StreamOwned::new(conn, accept(&https));
                respond(
                    tls,
                    "/downgrade",
                    &format!("302 Found\r\nLocation: {}", http_url("/image")),
                    b"",
                );
            });
            let deadline = Instant::now() + PAGE_TIME;
            assert_eq!(
                fetch(
                    &client,
                    &http_url("/start"),
                    data.len(),
                    deadline,
                    &|| true,
                    &mut 0
                ),
                Ok(data.clone())
            );
            assert_eq!(
                fetch(
                    &client,
                    &http_url("/image"),
                    data.len() - 1,
                    deadline,
                    &|| true,
                    &mut 0
                ),
                Err(Failure::Limit)
            );
            for url in [
                http_url("/loopback"),
                http_url("/private"),
                http_url("/scheme"),
                format!("https://{HOST}:{https_port}/downgrade"),
            ] {
                assert_eq!(
                    fetch(&client, &url, PAGE_BYTES, deadline, &|| true, &mut 0),
                    Err(Failure::Address),
                    "{url}"
                );
            }
        });
    }

    #[test]
    fn page_deadline_and_interrupted_downloads_stay_retryable_and_charge_bytes() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = |path: &str| format!("http://{HOST}:{port}/{path}");
        let mail = fell_render::WebMail::prepare(&format!(
            r#"<img src="{}"><img src="{}"><img src="{}">"#,
            url("closed"),
            url("slow"),
            url("skipped")
        ));
        let client = ureq::Agent::with_parts(
            agent_config(ureq::tls::TlsConfig::default()),
            DefaultConnector::default(),
            LoopbackResolver,
        );
        let partial = b"some png bytes";
        let reply = |stream: &mut TcpStream, path| {
            read_request(&mut *stream, path);
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 128\r\nConnection: close\r\n\r\n").unwrap();
            stream.write_all(partial).unwrap();
        };
        let result = std::thread::scope(|scope| {
            scope.spawn(|| {
                reply(&mut accept(&listener), "/closed");
                let mut slow = accept(&listener);
                reply(&mut slow, "/slow");
                // Hold the incomplete response open until the client gives up.
                let _ = slow.read(&mut [0]);
            });
            let deadline = Instant::now() + Duration::from_millis(800);
            let mut seen = 0;
            let (_, result) = inline_page_with(
                &mail,
                "light",
                None,
                PAGE_BYTES,
                deadline,
                || true,
                |url, limit, bytes_read| {
                    assert_eq!(limit, PAGE_BYTES - seen * partial.len());
                    seen += 1;
                    assert!(seen <= 2, "{url}");
                    let result = fetch(&client, url, limit, deadline, &|| true, bytes_read);
                    assert_eq!(*bytes_read, partial.len());
                    result
                },
            );
            assert_eq!(seen, 2);
            result
        });
        assert!(matches!(result,
            Err(UnavailableImages { first: Failure::Unreachable(host), count: 3, retryable: true })
                if host == HOST
        ));
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );

        std::thread::scope(|scope| {
            scope.spawn(|| respond(accept(&listener), "/missing", "404 Not Found", b""));
            let result = fetch(
                &client,
                &url("missing"),
                PAGE_BYTES,
                Instant::now() + FETCH_TIME,
                &|| true,
                &mut 0,
            );
            let failure = result.unwrap_err();
            assert_eq!(failure, Failure::NotFound);
            assert_eq!(failure.label(true), "Image not found");
        });
    }

    #[test]
    fn a_partial_page_keeps_the_first_image_failure() {
        let urls = [
            "https://example.test/good",
            "https://example.test/missing",
            "https://example.test/damaged",
        ];
        for order in [[0, 1, 2], [1, 0, 2]] {
            let html = order
                .map(|index| format!(r#"<img src="{}">"#, urls[index]))
                .concat();
            let mail = fell_render::WebMail::prepare(&html);
            let (page, result) = inline_page_with(
                &mail,
                "light",
                None,
                PAGE_BYTES,
                Instant::now() + PAGE_TIME,
                || true,
                |url, _, _| {
                    if url == urls[0] {
                        Ok("data:image/png;base64,AAAA".into())
                    } else if url == urls[1] {
                        Err(Failure::Response)
                    } else {
                        Err(Failure::Format)
                    }
                },
            );
            assert!(page.contains("data:image/png;base64,AAAA"));
            assert!(matches!(
                result,
                Err(UnavailableImages {
                    first: Failure::Response,
                    count: 2,
                    retryable: true
                })
            ));
        }
    }

    #[test]
    fn duplicate_failures_count_once_and_exhaustion_is_one_failure() {
        let mail = fell_render::WebMail::prepare(concat!(
            r#"<img src="https://example.test/bad"><img src="https://example.test/bad">"#,
            r#"<img src="https://example.test/good"><img src="https://example.test/skipped">"#,
            r#"<img src="https://example.test/good"><img src="https://example.test/also-skipped">"#,
        ));
        let data = "data:image/jpeg;base64,AAAA";
        let (page, result) = inline_page_with(
            &mail,
            "light",
            None,
            data.len(),
            Instant::now() + PAGE_TIME,
            || true,
            |url, _, _| {
                if url.ends_with("/bad") {
                    Err(Failure::Response)
                } else {
                    assert!(url.ends_with("/good"), "{url}");
                    Ok(data.into())
                }
            },
        );
        assert_eq!(page.matches(data).count(), 1);
        assert!(matches!(
            result,
            Err(UnavailableImages {
                first: Failure::Response,
                count: 2,
                retryable: true
            })
        ));
    }

    #[test]
    fn images_that_miss_the_budget_do_not_stop_smaller_downloads() {
        let mail = fell_render::WebMail::prepare(concat!(
            r#"<img src="https://example.test/big"><img src="https://example.test/larger">"#,
            r#"<img src="https://example.test/small">"#,
        ));
        let small = "data:image/png;base64,AAAA";
        let mut requested = Vec::new();
        let (page, result) = inline_page_with(
            &mail,
            "light",
            None,
            PAGE_BYTES,
            Instant::now() + PAGE_TIME,
            || true,
            |url, limit, bytes_read| {
                requested.push(url.rsplit('/').next().unwrap().to_owned());
                match requested.last().unwrap().as_str() {
                    "big" | "larger" => {
                        *bytes_read = IMAGE_BYTES + 1;
                        Err(Failure::Limit)
                    }
                    _ => {
                        assert_eq!(limit, PAGE_BYTES - 2 * (IMAGE_BYTES + 1));
                        Ok(small.into())
                    }
                }
            },
        );
        assert_eq!(requested, ["big", "larger", "small"]);
        assert_eq!(page.matches(small).count(), 1);
        assert!(matches!(
            result,
            Err(UnavailableImages {
                first: Failure::Limit,
                count: 2,
                retryable: false
            })
        ));
    }

    #[test]
    fn an_exhausted_page_budget_does_not_request_another_image() {
        let mail = fell_render::WebMail::prepare(
            r#"<img src="https://example.test/first"><img src="https://example.test/next">"#,
        );
        let (_, result) = inline_page_with(
            &mail,
            "light",
            None,
            "data:image/png;base64,AAAA".len(),
            Instant::now() + PAGE_TIME,
            || true,
            |_, _, _| panic!("insufficient budget for the longest MIME prefix"),
        );
        assert!(matches!(
            result,
            Err(UnavailableImages {
                first: Failure::PageLimit,
                count: 1,
                retryable: false
            })
        ));
    }

    #[test]
    fn many_oversized_responses_cannot_spend_the_page_budget_repeatedly() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut html = String::new();
        for index in 0..48 {
            html.push_str(&format!(r#"<img src="http://{HOST}:{port}/{index}">"#));
        }
        let mail = fell_render::WebMail::prepare(&html);
        let client = ureq::Agent::with_parts(
            agent_config(ureq::tls::TlsConfig::default()),
            DefaultConnector::default(),
            LoopbackResolver,
        );
        let mut requested = 0;
        let mut read = 0;
        let body = vec![0; IMAGE_BYTES + 1];
        let (_, result) = inline_page_with(
            &mail,
            "light",
            None,
            PAGE_BYTES,
            Instant::now() + PAGE_TIME,
            || true,
            |url, limit, bytes_read| {
                let path = format!("/{requested}");
                let result = std::thread::scope(|scope| {
                    scope.spawn(|| {
                        respond(
                            accept(&listener),
                            &path,
                            "200 OK\r\nContent-Type: image/png",
                            &body,
                        );
                    });
                    fetch(
                        &client,
                        url,
                        limit,
                        Instant::now() + FETCH_TIME,
                        &|| true,
                        bytes_read,
                    )
                });
                assert_eq!(result, Err(Failure::Limit));
                requested += 1;
                read += *bytes_read;
                result
            },
        );

        assert!(result.is_err_and(|failure| !failure.retryable()));
        assert!((3..48).contains(&requested), "{requested} requests");
        assert!(
            (PAGE_BYTES - MIN_DATA_URI_BYTES..=PAGE_BYTES + IMAGE_BYTES).contains(&read),
            "{read} bytes"
        );
    }
}
