use std::{
    fs::File,
    io::{ErrorKind, Read, Write},
    os::fd::{AsRawFd, BorrowedFd, OwnedFd},
    time::{Duration, Instant},
};

use calloop::{LoopHandle, PostAction};
use filedescriptor::{POLLIN, Pipe, poll, pollfd};
use strum::IntoEnumIterator;
use wayland_client::{Connection, protocol::wl_data_offer::WlDataOffer};
use wayland_protocols::wp::primary_selection::zv1::client::zwp_primary_selection_offer_v1::ZwpPrimarySelectionOfferV1;

use crate::linux::platform::{PIPE_READ_TIMEOUT, read_fd_with_timeout};
use crate::clipboard::ClipboardCheckpoint;
use gpui::{BackgroundExecutor, ClipboardEntry, ClipboardItem, Image, ImageFormat, hash};

/// Text mime types that we'll offer to other programs.
pub(crate) const TEXT_MIME_TYPES: [&str; 3] =
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
pub(crate) const FILE_LIST_MIME_TYPE: &str = "text/uri-list";

/// Fell patch: rich text another app offers.
const HTML_MIME_TYPE: &str = "text/html";
/// Fell patch: how long a paste waits for the HTML before using plain text.
const HTML_READ_DEADLINE: Duration = Duration::from_millis(250);
/// Fell patch: a checkpoint's background read gives up after this long idle.
const CHECKPOINT_IDLE_TIMEOUT: Duration = Duration::from_secs(2);
const CHECKPOINT_LIMIT: usize = 64 << 20;

/// Fell patch: browsers write UTF-8, sometimes UTF-16 with a byte-order mark.
fn decode_html(bytes: Vec<u8>) -> Option<String> {
    let utf16 = |bytes: &[u8], read: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|pair| read([pair[0], pair[1]]))
            .collect();
        String::from_utf16(&units).ok()
    };
    match bytes.as_slice() {
        [0xFF, 0xFE, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8(rest.to_vec()).ok(),
        // UTF-16 without a mark: markup starts with an ASCII character
        // beside a zero byte.
        [first, 0, ..] if first.is_ascii() && *first != 0 => utf16(&bytes, u16::from_le_bytes),
        [0, second, ..] if second.is_ascii() && *second != 0 => utf16(&bytes, u16::from_be_bytes),
        _ => String::from_utf8(bytes).ok(),
    }
}

/// Text mime types that we'll accept from other programs.
/// Fell patch: bare `text/plain` last, for apps that offer only that.
pub(crate) const ALLOWED_TEXT_MIME_TYPES: [&str; 3] =
    ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];

pub(crate) struct Clipboard {
    connection: Connection,
    loop_handle: LoopHandle<'static, ()>,
    self_mime: String,

    // Internal clipboard
    contents: Option<ClipboardItem>,
    primary_contents: Option<ClipboardItem>,

    // External clipboard
    cached_read: Option<ClipboardItem>,
    current_offer: Option<DataOffer<WlDataOffer>>,
    /// Fell patch: counts selection changes, for clipboard checkpoints.
    generation: u64,
    checkpoint: Option<ClipboardCheckpoint>,
    cached_primary_read: Option<ClipboardItem>,
    current_primary_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>,
}

pub(crate) trait ReceiveData {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>);
}

impl ReceiveData for WlDataOffer {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

impl ReceiveData for ZwpPrimarySelectionOfferV1 {
    fn receive_data(&self, mime_type: String, fd: BorrowedFd<'_>) {
        self.receive(mime_type, fd);
    }
}

#[derive(Clone, Debug)]
/// Wrapper for `WlDataOffer` and `ZwpPrimarySelectionOfferV1`, used to help track mime types.
pub(crate) struct DataOffer<T: ReceiveData> {
    pub inner: T,
    mime_types: Vec<String>,
}

impl<T: ReceiveData> DataOffer<T> {
    pub fn new(offer: T) -> Self {
        Self {
            inner: offer,
            mime_types: Vec::new(),
        }
    }

    pub fn add_mime_type(&mut self, mime_type: String) {
        self.mime_types.push(mime_type)
    }

    fn has_mime_type(&self, mime_type: &str) -> bool {
        self.mime_types.iter().any(|t| t == mime_type)
    }

    fn receive(
        &self,
        connection: &Connection,
        mime_type: &str,
    ) -> Option<filedescriptor::FileDescriptor> {
        let pipe = Pipe::new().ok()?;
        self.inner.receive_data(mime_type.to_string(), unsafe {
            BorrowedFd::borrow_raw(pipe.write.as_raw_fd())
        });
        drop(pipe.write);
        connection.flush().ok()?;
        Some(pipe.read)
    }

    fn read_bytes(&self, connection: &Connection, mime_type: &str) -> Option<Vec<u8>> {
        let fd = self.receive(connection, mime_type)?;
        match read_fd_with_timeout(fd, PIPE_READ_TIMEOUT) {
            Ok(bytes) => Some(bytes),
            Err(err) => {
                log::error!("error reading clipboard pipe: {err:?}");
                None
            }
        }
    }

    /// Fell patch: the offer's `text/html`, read up to `limit` bytes.
    fn read_html(&self, connection: &Connection, limit: usize) -> Option<String> {
        if !self.has_mime_type(HTML_MIME_TYPE) {
            return None;
        }
        let fd = self.receive(connection, HTML_MIME_TYPE)?;
        decode_html(read_bounded(fd, limit, HTML_READ_DEADLINE, false)?)
    }

    /// Fell patch: a checkpoint whose contents are read in the background.
    fn checkpoint(
        &self,
        connection: &Connection,
        generation: u64,
        executor: &BackgroundExecutor,
    ) -> ClipboardCheckpoint {
        let text_mime = ALLOWED_TEXT_MIME_TYPES
            .iter()
            .find(|mime| self.has_mime_type(mime));
        let format = ImageFormat::iter().find(|format| self.has_mime_type(format.mime_type()));
        let (mime, format) = match (text_mime, format) {
            (Some(mime), _) => (*mime, None),
            (None, Some(format)) => (format.mime_type(), Some(format)),
            (None, None) => return ClipboardCheckpoint::ready(Some(generation), None),
        };
        let fd = self.receive(connection, mime);
        ClipboardCheckpoint::deferred(Some(generation), executor, move || {
            let bytes = read_bounded(fd?, CHECKPOINT_LIMIT, CHECKPOINT_IDLE_TIMEOUT, true)?;
            let item = if let Some(format) = format {
                let id = hash(&bytes);
                ClipboardItem {
                    entries: vec![ClipboardEntry::Image(Image { format, bytes, id })],
                }
            } else {
                ClipboardItem::new_string(String::from_utf8(bytes).ok()?.replace("\r\n", "\n"))
            };
            Some(Some(item))
        })
    }

    fn read_text(&self, connection: &Connection) -> Option<ClipboardItem> {
        // Fell patch: in our order of preference, so bare `text/plain` is
        // read only when the source offers nothing better.
        let mime_type = ALLOWED_TEXT_MIME_TYPES
            .iter()
            .find(|allowed| self.has_mime_type(allowed))?;
        let bytes = self.read_bytes(connection, mime_type)?;
        let text_content = match String::from_utf8(bytes) {
            Ok(content) => content,
            Err(e) => {
                log::error!("Failed to convert clipboard content to UTF-8: {}", e);
                return None;
            }
        };

        // Normalize the text to unix line endings, otherwise
        // copying from eg: firefox inserts a lot of blank
        // lines, and that is super annoying.
        let result = text_content.replace("\r\n", "\n");
        Some(ClipboardItem::new_string(result))
    }

    fn read_image(&self, connection: &Connection) -> Option<ClipboardItem> {
        for format in ImageFormat::iter() {
            let mime_type = format.mime_type();
            if !self.has_mime_type(mime_type) {
                continue;
            }

            if let Some(bytes) = self.read_bytes(connection, mime_type) {
                let id = hash(&bytes);
                return Some(ClipboardItem {
                    entries: vec![ClipboardEntry::Image(Image { format, bytes, id })],
                });
            }
        }
        None
    }
}

/// Fell patch: reads up to `limit` bytes before `timeout`, or before
/// `timeout` passes without data when `idle_timeout` is set.
fn read_bounded(
    mut fd: filedescriptor::FileDescriptor,
    limit: usize,
    timeout: Duration,
    idle_timeout: bool,
) -> Option<Vec<u8>> {
    fd.set_non_blocking(true).ok()?;
    let mut deadline = Instant::now() + timeout;
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 16 * 1024];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return None;
        }
        let mut ready = [pollfd {
            fd: fd.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        }];
        match poll(&mut ready, Some(remaining)) {
            Ok(_) => {}
            Err(filedescriptor::Error::Poll(err)) if err.kind() == ErrorKind::Interrupted => {
                continue;
            }
            Err(_) => return None,
        }
        match fd.read(&mut chunk) {
            Ok(0) => return Some(bytes),
            Ok(read) if read <= limit.saturating_sub(bytes.len()) => {
                bytes.extend_from_slice(&chunk[..read]);
                if idle_timeout {
                    deadline = Instant::now() + timeout;
                }
            }
            Ok(_) => return None,
            Err(err) if matches!(err.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
            Err(_) => return None,
        }
    }
}

impl Clipboard {
    pub fn new(connection: Connection, loop_handle: LoopHandle<'static, ()>) -> Self {
        Self {
            connection,
            loop_handle,
            self_mime: format!("pid/{}", std::process::id()),

            contents: None,
            primary_contents: None,

            cached_read: None,
            current_offer: None,
            generation: 0,
            checkpoint: None,
            cached_primary_read: None,
            current_primary_offer: None,
        }
    }

    pub fn set(&mut self, item: ClipboardItem) {
        self.generation = self.generation.wrapping_add(1);
        self.checkpoint = Some(ClipboardCheckpoint::ready(
            Some(self.generation),
            Some(&item),
        ));
        self.contents = Some(item);
    }

    pub fn set_primary(&mut self, item: ClipboardItem) {
        self.primary_contents = Some(item);
    }

    pub fn set_offer(&mut self, data_offer: Option<DataOffer<WlDataOffer>>) {
        self.generation = self.generation.wrapping_add(1);
        self.checkpoint = None;
        self.cached_read = None;
        self.current_offer = data_offer;
    }

    pub fn set_primary_offer(&mut self, data_offer: Option<DataOffer<ZwpPrimarySelectionOfferV1>>) {
        self.cached_primary_read = None;
        self.current_primary_offer = data_offer;
    }

    pub fn self_mime(&self) -> String {
        self.self_mime.clone()
    }

    pub fn send(&self, _mime_type: String, fd: OwnedFd) {
        if let Some(text) = self.contents.as_ref().and_then(|contents| contents.text()) {
            self.send_bytes(fd, text.as_bytes().to_owned());
        }
    }

    pub fn send_primary(&self, _mime_type: String, fd: OwnedFd) {
        if let Some(text) = self
            .primary_contents
            .as_ref()
            .and_then(|contents| contents.text())
        {
            self.send_bytes(fd, text.as_bytes().to_owned());
        }
    }

    pub fn read(&mut self) -> Option<ClipboardItem> {
        let offer = self.current_offer.as_ref()?;
        if let Some(cached) = self.cached_read.clone() {
            return Some(cached);
        }

        if offer.has_mime_type(&self.self_mime) {
            return self.contents.clone();
        }

        let item = offer
            .read_text(&self.connection)
            .or_else(|| offer.read_image(&self.connection))?;

        self.cached_read = Some(item.clone());
        Some(item)
    }

    /// Fell patch: see `crate::clipboard::checkpoint`.
    pub fn checkpoint(&mut self, executor: &BackgroundExecutor) -> ClipboardCheckpoint {
        self.checkpoint
            .get_or_insert_with(|| match &self.current_offer {
                None => ClipboardCheckpoint::ready(Some(self.generation), None),
                Some(offer) if offer.has_mime_type(&self.self_mime) => {
                    ClipboardCheckpoint::ready(Some(self.generation), self.contents.as_ref())
                }
                Some(_) if self.cached_read.is_some() => {
                    ClipboardCheckpoint::ready(Some(self.generation), self.cached_read.as_ref())
                }
                Some(offer) => offer.checkpoint(&self.connection, self.generation, executor),
            })
            .clone()
    }

    /// Fell patch: see `crate::clipboard::matches`.
    pub fn matches(&mut self, checkpoint: &ClipboardCheckpoint) -> bool {
        checkpoint.matches_generation(self.generation)
            || checkpoint.matches_item(self.read().as_ref())
    }

    /// Fell patch: `text/html` from another app's clipboard offer. Not
    /// cached: only an explicit paste asks for it.
    pub fn read_html(&self, limit: usize) -> Option<String> {
        let offer = self.current_offer.as_ref()?;
        if offer.has_mime_type(&self.self_mime) {
            return None;
        }
        offer.read_html(&self.connection, limit)
    }

    pub fn read_primary(&mut self) -> Option<ClipboardItem> {
        let offer = self.current_primary_offer.as_ref()?;
        if let Some(cached) = self.cached_primary_read.clone() {
            return Some(cached);
        }

        if offer.has_mime_type(&self.self_mime) {
            return self.primary_contents.clone();
        }

        let item = offer
            .read_text(&self.connection)
            .or_else(|| offer.read_image(&self.connection))?;

        self.cached_primary_read = Some(item.clone());
        Some(item)
    }

    pub fn send_bytes(&self, fd: OwnedFd, bytes: Vec<u8>) {
        let mut written = 0;
        self.loop_handle
            .insert_source(
                calloop::generic::Generic::new(
                    File::from(fd),
                    calloop::Interest::WRITE,
                    calloop::Mode::Level,
                ),
                move |_, file, _| {
                    let file = unsafe { file.get_mut() };
                    loop {
                        match file.write(&bytes[written..]) {
                            Ok(n) if written + n == bytes.len() => {
                                written += n;
                                break Ok(PostAction::Remove);
                            }
                            Ok(n) => written += n,
                            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                                break Ok(PostAction::Continue);
                            }
                            Err(_) => break Ok(PostAction::Remove),
                        }
                    }
                },
            )
            .unwrap();
    }
}
