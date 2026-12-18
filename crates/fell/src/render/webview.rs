//! One reusable WebKitGTK view on a GTK thread. Mail is snapshotted offscreen
//! so GPUI can keep its own focus, scrolling, and link activation.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures::channel::oneshot;
use gpui::RenderImage;
use gtk::glib;
use gtk::prelude::*;
use javascriptcore::ValueExt;
use webkit2gtk::{
    PolicyDecisionExt, SettingsExt, UserContentInjectedFrames, UserContentManagerExt,
    UserStyleLevel, UserStyleSheet, WebViewExt,
};
use wry::{WebViewBuilderExtUnix, WebViewExtUnix};

mod selection;
pub(crate) use selection::{Fragment as TextFragment, SnapshotText};

const UNLAID_HEIGHT: i32 = 1;
pub(crate) const SNAPSHOT_HEIGHT_LIMIT: i32 = super::native::MAX_IMAGE_EDGE as i32;
const PAINT_SETTLE: Duration = Duration::from_millis(80);
const MIN_WIDE_SCALE: f32 = 0.5;
pub(crate) const LARGE_HTML_BYTES: usize = 256 * 1024;
pub(crate) const MAX_FALLBACK_LINKS: usize = 64;

#[derive(Clone)]
pub(crate) struct Snapshot {
    pub image: Arc<RenderImage>,
    pub width: f32,
    pub height: f32,
    pub css_width: f32,
    pub wide: bool,
    pub clipped: bool,
    pub document_height: f32,
    pub resume_heading: Option<Arc<str>>,
    pub last_row_color: Option<u32>,
    pub links: Arc<[WebLink]>,
    pub text: Option<Arc<SnapshotText>>,
    pub fallback_links: Arc<[fell_render::Block]>,
    pub scroll_anchors: Arc<[WebAnchor]>,
    pub remote_rasters: Arc<[WebRaster]>,
}

pub(crate) fn wide_display_scale(card: f32, document: f32) -> f32 {
    (card / document).clamp(MIN_WIDE_SCALE, 1.)
}

impl Snapshot {
    pub fn display_width(&self, card: f32) -> f32 {
        if self.wide {
            self.css_width * wide_display_scale(card, self.css_width)
        } else {
            self.css_width
        }
    }

    pub fn display_height(&self, card: f32) -> f32 {
        self.height * self.display_width(card) / self.width
    }
}

#[derive(serde::Deserialize)]
pub(crate) struct WebLink {
    pub href: String,
    pub label: String,
    pub rects: Vec<[f32; 4]>,
}

#[derive(serde::Deserialize)]
pub(crate) struct WebAnchor {
    pub text: bool,
    pub lines: Vec<[f32; 2]>,
}

#[derive(serde::Deserialize)]
pub(crate) struct WebRaster {
    pub source: String,
    pub rect: [f32; 4],
}

#[derive(serde::Deserialize)]
struct Document {
    height: i32,
    scroll_width: u32,
    capture_width: u32,
    pixel_ratio: f32,
    gutters: [u32; 2],
    paper: [Option<u32>; 2],
    links: Vec<WebLink>,
    scroll_anchors: Vec<WebAnchor>,
    remote_rasters: Vec<WebRaster>,
    resume_heading: Option<String>,
    #[serde(skip)]
    text: Vec<selection::Block>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WebOutput {
    pub wide: bool,
    pub scale: f32,
}

impl WebOutput {
    pub(crate) const FITTED: Self = Self {
        wide: false,
        scale: 1.,
    };

    pub(crate) fn same_raster(self, other: Self) -> bool {
        self.wide == other.wide && (!self.wide || self.scale == other.scale)
    }
}

pub(crate) struct WebRequest {
    pub html: String,
    pub width: i32,
    pub background: Option<u32>,
    pub output: WebOutput,
}

impl WebRequest {
    fn load_budget(&self) -> Duration {
        Duration::from_secs(if self.html.len() > LARGE_HTML_BYTES {
            12
        } else {
            4
        })
    }
}

struct Job {
    request: WebRequest,
    reply: Reply,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RenderError {
    Superseded,
    TooWide,
    TooLarge,
}

pub(crate) type RenderResult = Result<Option<Snapshot>, RenderError>;
type Reply = oneshot::Sender<RenderResult>;

#[derive(Default)]
struct JobQueue(Mutex<Option<Job>>);

impl JobQueue {
    fn submit(&self, request: WebRequest) -> oneshot::Receiver<RenderResult> {
        let (reply, done) = oneshot::channel();
        let superseded = self.0.lock().unwrap().replace(Job { request, reply });
        if let Some(job) = superseded {
            let _ = job.reply.send(Err(RenderError::Superseded));
        }
        done
    }

    fn next(&self) -> Option<Job> {
        self.0
            .lock()
            .unwrap()
            .take()
            .filter(|job| !job.reply.is_canceled())
    }
}

#[allow(deprecated)]
struct Worker {
    queue: Arc<JobQueue>,
    wake: glib::Sender<()>,
}

struct Load {
    reply: Reply,
    cancel: gtk::gio::Cancellable,
    settling: bool,
    background: Option<u32>,
    width: i32,
    output: WebOutput,
}

impl Load {
    fn new(reply: Reply, background: Option<u32>, width: i32, output: WebOutput) -> Self {
        Self {
            reply,
            cancel: gtk::gio::Cancellable::new(),
            settling: false,
            background,
            width,
            output,
        }
    }
}

type Active = Rc<RefCell<Option<Load>>>;

#[allow(deprecated)]
fn worker() -> Option<&'static Worker> {
    static WORKER: OnceLock<Option<Worker>> = OnceLock::new();
    WORKER
        .get_or_init(|| {
            let (wake, rx) = glib::MainContext::channel(glib::Priority::DEFAULT);
            let queue = Arc::new(JobQueue::default());
            let queued = queue.clone();
            std::thread::Builder::new()
                .name("fell-webview".into())
                .spawn(move || {
                    if let Err(error) = run(rx, queued) {
                        #[cfg(test)]
                        eprintln!("WebKit initialization: {error}");
                        fell_core::diagnostic!(
                            WARN,
                            "Could not initialize the mail web view",
                            error = &*error
                        );
                    }
                })
                .ok()?;
            Some(Worker { queue, wake })
        })
        .as_ref()
}

pub(crate) fn prewarm() {
    worker();
}

pub(crate) async fn render(request: WebRequest) -> RenderResult {
    let Some(worker) = worker() else {
        return Ok(None);
    };
    let budget = request.load_budget();
    let done = worker.queue.submit(request);
    if worker.wake.send(()).is_err() {
        return Ok(None);
    }
    // The worker can fail during setup, before GLib attaches its receiver.
    // Bound the wait even when GLib keeps an already queued request alive.
    let timeout = async_io::Timer::after(budget + Duration::from_secs(2));
    match futures::future::select(done, timeout).await {
        futures::future::Either::Left((result, _)) => result.unwrap_or(Ok(None)),
        futures::future::Either::Right(_) => Ok(None),
    }
}

#[allow(deprecated)]
fn run(rx: glib::Receiver<()>, queue: Arc<JobQueue>) -> Result<(), Box<dyn std::error::Error>> {
    gtk::init()?;
    let window = gtk::OffscreenWindow::new();
    window.set_accept_focus(false);
    window.set_default_size(1, UNLAID_HEIGHT);
    let container = gtk::Box::new(gtk::Orientation::Vertical, 0);
    window.add(&container);
    let port = super::proxy::port().ok_or("could not start the WebKit deny proxy")?;
    let webview = wry::WebViewBuilder::new()
        .with_proxy_config(wry::ProxyConfig::Http(wry::ProxyEndpoint {
            host: "127.0.0.1".into(),
            port: port.to_string(),
        }))
        .with_incognito(true)
        // Leave Wry's opt-in Allow policy off. secure() supplies Deny for each load.
        .with_autoplay(false)
        .with_clipboard(false)
        .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
        .build_gtk(&container)?;
    let widget = webview.webview();
    secure(&widget)?;
    let styles = widget
        .user_content_manager()
        .ok_or("missing WebKit content manager")?;
    let active: Active = Rc::default();
    widget.connect_load_changed({
        let active = active.clone();
        move |widget, event| {
            if event == webkit2gtk::LoadEvent::Finished {
                schedule_capture(widget, &active);
            }
        }
    });
    widget.connect_web_process_terminated({
        let active = active.clone();
        move |_, _| stop_load(&active, Ok(None))
    });
    window.show_all();
    // Prepare GTK and the content filter during prewarm. Let the first job
    // drive navigation so it cannot supersede an in-flight warmup document.
    let _source = rx.attach(None, move |()| {
        let Some(job) = queue.next() else {
            return glib::ControlFlow::Continue;
        };
        stop_load(&active, Err(RenderError::Superseded));
        widget.stop_loading();
        let budget = job.request.load_budget();
        let WebRequest {
            html,
            width,
            background,
            output,
        } = job.request;
        widget.set_zoom_level(1.);
        widget.set_size_request(width, 1);
        window.resize(width, UNLAID_HEIGHT);
        styles.remove_all_style_sheets();
        let image_limit = fell_render::WebMail::image_height_limit(width as f32);
        let root = background.map_or_else(
            || "background-color: transparent".into(),
            |color| format!("background-color: #{color:06x}"),
        );
        styles.add_style_sheet(&UserStyleSheet::new(
            &format!(
                ":root {{ {root}; }}
                 img, span[data-fell-image-tile] {{ min-height: 0 !important; max-height: {image_limit}px !important; }}
                 body[data-fell-collapsed] [data-fell-folded] {{ display: none !important; }}
                 html::-webkit-scrollbar {{ display: none; }}"
            ),
            UserContentInjectedFrames::TopFrame,
            UserStyleLevel::User,
            &[],
            &[],
        ));
        let channel = |shift| f64::from((background.unwrap_or(0) >> shift) & 255_u32) / 255.0;
        widget.set_background_color(&gtk::gdk::RGBA::new(
            channel(16),
            channel(8),
            channel(0),
            f64::from(u8::from(background.is_some())),
        ));
        let load = Load::new(job.reply, background, width, output);
        let cancellable = load.cancel.clone();
        *active.borrow_mut() = Some(load);
        widget.load_html(&html, None);
        glib::timeout_add_local_once(budget, {
            let active = active.clone();
            let widget = widget.downgrade();
            move || {
                if active
                    .borrow()
                    .as_ref()
                    .is_some_and(|load| load.cancel == cancellable)
                {
                    stop_load(&active, Ok(None));
                    if let Some(widget) = widget.upgrade() {
                        widget.stop_loading();
                    }
                }
            }
        });
        glib::ControlFlow::Continue
    });
    gtk::main();
    Ok(())
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct TestWorker {
    queue: JobQueue,
    active: Active,
}

#[cfg(test)]
impl TestWorker {
    pub(crate) async fn render(&self, request: WebRequest) -> RenderResult {
        self.queue.submit(request).await.unwrap()
    }

    pub(crate) fn start_next(&self) {
        let job = self.queue.next().expect("queued snapshot");
        stop_load(&self.active, Err(RenderError::Superseded));
        *self.active.borrow_mut() = Some(Load::new(
            job.reply,
            job.request.background,
            job.request.width,
            job.request.output,
        ));
    }

    pub(crate) fn finish(&self, snapshot: Snapshot) {
        let load = self.active.borrow_mut().take().expect("in-flight snapshot");
        assert!(load.reply.send(Ok(Some(snapshot))).is_ok());
    }
}

fn stop_load(active: &Active, result: RenderResult) {
    let old = active.borrow_mut().take();
    if let Some(load) = old {
        load.cancel.cancel();
        let _ = load.reply.send(result);
    }
}

fn schedule_capture(widget: &webkit2gtk::WebView, active: &Active) {
    let token = {
        let mut current = active.borrow_mut();
        let Some(load) = current.as_mut().filter(|load| !load.settling) else {
            return;
        };
        load.settling = true;
        load.cancel.clone()
    };
    wait_for_images(widget, active.clone(), token, None, false);
}

#[allow(deprecated)] // run_javascript_in_world is available on WebKitGTK 2.38.
fn wait_for_images(
    widget: &webkit2gtk::WebView,
    active: Active,
    token: gtk::gio::Cancellable,
    capture_height: Option<i32>,
    collect_geometry: bool,
) {
    // Offscreen documents can leave img.decode() promises pending until a
    // visible paint. Wait for resource completion and force rasterization
    // with a canvas read before giving the document a chance to paint.
    const READY: &str = r#"
        ((requestedWidth, requestedHeight, collectLinks, wide) => {
            // WebKit may see the previous GTK allocation until the resize
            // reaches its process. Wait for this job's CSS viewport.
            const root = document.documentElement;
            const viewportWidth = window.innerWidth;
            const viewportHeight = window.innerHeight;
            if (Math.abs(viewportWidth - requestedWidth) > 2 ||
                Math.abs(viewportHeight - requestedHeight) > 2) return 0;
            const all = Array.from(document.images);
            const images = all.filter(image =>
                /^data:image\/(?:png|jpe?g|gif|webp|avif|bmp|x-icon|vnd\.microsoft\.icon)[;,]/i
                    .test(image.currentSrc || image.getAttribute('src') || ''));
            for (const image of images) {
                if (image.loading === 'lazy') image.loading = 'eager';
            }
            if (images.some(image => !image.complete)) return 0;
            for (const image of images) {
                // Use the same placeholder for missing and damaged bytes.
                if (image.naturalWidth === 0) image.setAttribute('src', '');
            }
            for (const image of all) {
                if (image.getAttribute('src') !== '') continue;
                const ratio = getComputedStyle(image).aspectRatio;
                if (ratio.startsWith('auto ')) image.style.aspectRatio = ratio.slice(5);
            }
            // HTML width and height attributes are presentation hints on
            // images. Give their offline tiles the same dimensions.
            const dimension = (element, attr) =>
                /^\s*(\d+(?:\.\d+)?)\s*(%|px)?\s*$/i.exec(element.getAttribute(attr) || '');
            for (const tile of document.querySelectorAll('span[data-fell-image-tile]')) {
                const width = dimension(tile, 'width');
                const height = dimension(tile, 'height');
                if (width) tile.style.setProperty('--fell-tile-width', width[1] + (width[2] || 'px'));
                if (height && !width) {
                    tile.style.setProperty('--fell-tile-height', height[1] + (height[2] || 'px'));
                }
                if (width && height && width[2] !== '%' && height[2] !== '%' &&
                    Number(width[1]) > 0 && Number(height[1]) > 0) {
                    tile.style.setProperty('--fell-tile-ratio', width[1] + ' / ' + height[1]);
                }
                const box = tile.getBoundingClientRect();
                // Keep the single 16px caption out of boxes too small to show it.
                tile.toggleAttribute('data-fell-tiny-image',
                    box.width < 48 || box.height < 16);
            }
            if (images.length > 0) {
                const canvas = document.createElement('canvas');
                canvas.width = canvas.height = 1;
                const context = canvas.getContext('2d');
                for (const image of images) {
                    if (image.naturalWidth === 0) continue;
                    context.drawImage(image, 0, 0);
                    context.getImageData(0, 0, 1, 1);
                }
            }
            if (collectLinks) {
                // Freeze CSS motion at the same instant for text hit testing,
                // link controls and the bitmap the reader will display.
                for (const animation of document.getAnimations?.() ?? []) {
                    try {
                        const time = animation.currentTime;
                        animation.pause();
                        if (time !== null) animation.currentTime = time;
                    } catch {
                        // A detached target or unresolved timeline can
                        // reject pause. That should not prevent capture.
                    }
                }
            }
            // A full-document capture allocates its surface before Rust can
            // inspect or downsample it. Reject widths outside our raster budget.
            const body = document.body;
            const width = Math.max(root.scrollWidth, body.scrollWidth);
            const widthLimit = wide ? 2 * __WIDTH_LIMIT__ : __WIDTH_LIMIT__;
            const height = Math.max(1, root.scrollHeight, body.scrollHeight);
            const clipped = !wide && height > __HEIGHT_LIMIT__;
            if (!clipped && (width > widthLimit || (!wide && width > viewportWidth))) return -1;
            const captureWidth = clipped ? root.clientWidth : width;
            const losesColumns = clipped && width > captureWidth;
            let leftGutter = 0;
            let rightGutter = 0;
            let paper = [null, null];
            if ((!clipped && width > viewportWidth) || (losesColumns && requestedHeight === __HEIGHT_LIMIT__)) {
                // For a clipped page that would lose columns, these gutters
                // describe the prospective Wide view raster only.
                const limit = clipped ? 2 * __WIDTH_LIMIT__ : widthLimit;
                if (width > limit) return -2;
                const style = getComputedStyle(body);
                const left = body.getBoundingClientRect().left + (parseFloat(style.paddingLeft) || 0);
                leftGutter = Math.min(14, Math.max(0, 14 - Math.round(left)), limit - width);
                rightGutter = Math.min(14, limit - width - leftGutter);
                if (!clipped) {
                    const canvas = document.createElement('canvas');
                    canvas.width = canvas.height = 1;
                    const context = canvas.getContext('2d');
                    const color = background => {
                        context.clearRect(0, 0, 1, 1);
                        context.fillStyle = background;
                        context.fillRect(0, 0, 1, 1);
                        const [r, g, b, a] = context.getImageData(0, 0, 1, 1).data;
                        return a === 255 ? r * 65536 + g * 256 + b : null;
                    };
                    const bodyPaper = color(style.backgroundColor);
                    paper = [bodyPaper, bodyPaper ?? color(getComputedStyle(root).backgroundColor)];
                }
            }
            const links = [];
            const scrollAnchors = [];
            const remoteRasters = [];
            let resumeHeading = null;
            if (collectLinks && !losesColumns) {
                const styles = new WeakMap();
                const styleOf = element => {
                    let style = styles.get(element);
                    if (!style) {
                        style = getComputedStyle(element);
                        styles.set(element, style);
                    }
                    return style;
                };
                const opacity = new WeakMap();
                const hasOpacity = element => {
                    if (!element) return true;
                    if (opacity.has(element)) return opacity.get(element);
                    const opaque = Number(styleOf(element).opacity) > 0 && hasOpacity(element.parentElement);
                    opacity.set(element, opaque);
                    return opaque;
                };
                const visible = element => {
                    return styleOf(element).visibility === 'visible' && hasOpacity(element);
                };
                // Computed CSS colors serialize an alpha as rgba(...) or / alpha.
                const transparent = color => color === 'transparent'
                    || /^rgba\([^,]+,[^,]+,[^,]+,\s*0(?:\.0+)?\s*\)$/.test(color)
                    || /\/\s*0(?:\.0+)?%?\s*\)$/.test(color);
                const hasTextInk = element => {
                    const style = styleOf(element);
                    // Shadows by themselves do not establish a text target.
                    return !transparent(style.color) && !transparent(style.webkitTextFillColor);
                };
                const plainImage = (element, rect) => {
                    if (!element.hasAttribute('data-fell-reader-image')) return false;
                    const own = styleOf(element);
                    if (own.objectFit !== 'contain' || own.objectPosition !== '50% 50%' || own.borderRadius !== '0px') return false;
                    for (let node = element; node; node = node.parentElement) {
                        const style = styleOf(node);
                        if (style.opacity !== '1' || style.filter !== 'none' || style.mixBlendMode !== 'normal' ||
                            style.transform !== 'none' || style.clipPath !== 'none' ||
                            (style.maskImage && style.maskImage !== 'none')) return false;
                        if (node === element) continue;
                        const clipX = style.overflowX !== 'visible';
                        const clipY = style.overflowY !== 'visible';
                        if (clipX || clipY) {
                            const box = node.getBoundingClientRect();
                            const left = box.left + node.clientLeft;
                            const top = box.top + node.clientTop;
                            if (style.borderRadius !== '0px' ||
                                (clipX && (rect.left < left || rect.right > left + node.clientWidth)) ||
                                (clipY && (rect.top < top || rect.bottom > top + node.clientHeight))) return false;
                        }
                    }
                    return true;
                };
                if (body.hasAttribute('data-fell-remote-images')) {
                    const walker = document.createTreeWalker(body,
                        NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
                    const range = document.createRange();
                    let remaining = 8192;
                    for (let visited = 0; visited < 32768 && remaining > 0 && walker.nextNode(); visited++) {
                        const node = walker.currentNode;
                        const text = node.nodeType === Node.TEXT_NODE;
                        if (text ? !node.data.trim() || node.parentElement.matches('style, script')
                                 : !node.matches('img, span[data-fell-image-tile]')) continue;
                        const element = text ? node.parentElement : node;
                        const lines = [];
                        if (visible(element) && (!text || hasTextInk(element))) {
                            if (text) range.selectNodeContents(node);
                            const rects = (text ? range : element).getClientRects();
                            const source = !text && element.getAttribute('data-fell-remote-raster');
                            if (source && remoteRasters.length < 48 && rects.length === 1 &&
                                element.complete && element.naturalWidth > 0) {
                                const rect = rects[0];
                                if (rect.left >= 0 && rect.top >= 0 && rect.right <= captureWidth &&
                                    rect.bottom <= viewportHeight && plainImage(element, rect)) {
                                    remoteRasters.push({source, rect: [rect.left, rect.top, rect.width, rect.height]});
                                }
                            }
                            for (const rect of rects) {
                                if (rect.width <= 0 || rect.height <= 0 ||
                                    rect.top >= viewportHeight || rect.bottom <= 0) continue;
                                lines.push([Math.max(0, rect.top), Math.min(viewportHeight, rect.bottom)]);
                                remaining--;
                                if (remaining === 0) break;
                            }
                        }
                        // Hidden and clipped nodes keep their ordinal in the
                        // source. Replacing a tile with an img preserves it.
                        scrollAnchors.push({text, lines});
                        if (scrollAnchors.length === 4096) break;
                    }
                }
                if (clipped) {
                    const fade = viewportHeight - __CLIP_FADE__;
                    for (const heading of body.querySelectorAll('h1, h2, h3, h4, h5, h6')) {
                        const box = heading.getBoundingClientRect();
                        if (box.top < viewportHeight && box.bottom > fade &&
                            box.width > 0 && box.height > 0 && visible(heading) && hasTextInk(heading)) {
                            const label = heading.innerText.trim();
                            if (label && label.length <= 512) {
                                resumeHeading = label;
                                break;
                            }
                        }
                    }
                }
                const anchors = body.getElementsByTagName('a');
                for (let index = 0; index < 512; index++) {
                    const anchor = anchors.item(index);
                    if (!anchor) break;
                    if (anchor.closest('body[data-fell-collapsed] [data-fell-folded]')) continue;
                    const href = anchor.getAttribute('href');
                    if (!href || href.length > 4096) continue;
                    const text = anchor.innerText?.trim();
                    const images = anchor.querySelectorAll('img, span[data-fell-image-tile]');
                    let imageLabel = '';
                    for (const image of images) {
                        imageLabel = (image.alt ?? image.getAttribute('data-fell-image-alt')
                            ?? image.getAttribute('aria-label') ?? '').trim();
                        if (imageLabel) break;
                    }
                    const label = text || imageLabel
                        || anchor.textContent.trim() || 'Open link';
                    const rects = [];
                    const append = candidate => {
                        for (const rect of candidate.getClientRects()) {
                            const left = Math.max(0, rect.left + window.scrollX);
                            const top = Math.max(0, rect.top);
                            const right = Math.min(captureWidth, rect.right + window.scrollX);
                            const bottom = Math.min(viewportHeight, rect.bottom);
                            if (left >= right || top >= bottom) continue;
                            const center = (left + right) / 2;
                            // Probe overflow that will be present in the full capture
                            // without changing the width used by CSS media queries.
                            const scrolled = center - window.scrollX >= viewportWidth
                                || center < window.scrollX;
                            if (scrolled) window.scrollTo({left: center - viewportWidth / 2, behavior: 'instant'});
                            const hit = document.elementFromPoint(center - window.scrollX, (top + bottom) / 2);
                            if (scrolled) window.scrollTo({left: 0, behavior: 'instant'});
                            if (!hit || !anchor.contains(hit) || !visible(hit)) continue;
                            rects.push([left, top, right - left, bottom - top]);
                            if (rects.length === 64) break;
                        }
                    };
                    if (visible(anchor)) {
                        const walker = document.createTreeWalker(anchor, NodeFilter.SHOW_TEXT);
                        const range = document.createRange();
                        while (rects.length < 64 && walker.nextNode()) {
                            const node = walker.currentNode;
                            const element = node.parentElement;
                            if (!node.data.trim() || !visible(element) || !hasTextInk(element)) continue;
                            range.selectNodeContents(node);
                            append(range);
                        }
                        for (const image of images) {
                            if (rects.length === 64) break;
                            if (visible(image)) append(image);
                        }
                    }
                    links.push({href, label: label.slice(0, 1024), rects});
                }
            }
            return {height, scroll_width: width, capture_width: captureWidth,
                pixel_ratio: window.devicePixelRatio, gutters: [leftGutter, rightGutter],
                paper, links, scroll_anchors: scrollAnchors, remote_rasters: remoteRasters, resume_heading: resumeHeading};
        })
    "#;
    if token.is_cancelled() {
        return;
    }
    static READY_SCRIPT: OnceLock<String> = OnceLock::new();
    let ready = READY_SCRIPT.get_or_init(|| {
        READY
            .replace(
                "__WIDTH_LIMIT__",
                &fell_render::WEB_SNAPSHOT_WIDTH_LIMIT.to_string(),
            )
            .replace("__HEIGHT_LIMIT__", &SNAPSHOT_HEIGHT_LIMIT.to_string())
            .replace("__CLIP_FADE__", &super::CLIP_FADE_HEIGHT.to_string())
    });
    let view = widget.clone();
    let Some((width, output)) = active
        .borrow()
        .as_ref()
        .map(|load| (load.width, load.output))
    else {
        return;
    };
    let height = capture_height.unwrap_or(UNLAID_HEIGHT);
    let wide = output.wide;
    let ready = format!("{ready}({width}, {height}, {collect_geometry}, {wide})");
    widget.run_javascript_in_world(
        &ready,
        "fell-snapshot",
        Some(&token.clone()),
        move |result| {
            if token.is_cancelled() {
                return;
            }
            let Some(value) = result.ok().and_then(|result| result.js_value()) else {
                stop_load(&active, Ok(None));
                return;
            };
            if value.is_number() {
                match value.to_int32() {
                    0 => {
                        glib::timeout_add_local_once(PAINT_SETTLE, move || {
                            wait_for_images(&view, active, token, capture_height, collect_geometry);
                        });
                    }
                    -2 => stop_load(&active, Err(RenderError::TooLarge)),
                    _ => stop_load(&active, Err(RenderError::TooWide)),
                }
                return;
            }
            let Some(document) = value
                .to_json(0)
                .and_then(|json| serde_json::from_str::<Document>(&json).ok())
            else {
                stop_load(&active, Ok(None));
                return;
            };
            let limit = if wide {
                i32::MAX
            } else {
                SNAPSHOT_HEIGHT_LIMIT
            };
            let clipped = document.height > limit;
            let css_width = document.scroll_width + document.gutters.iter().sum::<u32>();
            if clipped
                && capture_height == Some(limit)
                && document.scroll_width > document.capture_width
            {
                let zoom = wide_zoom(width, css_width, output.scale, document.pixel_ratio);
                let density = zoom as f32 * document.pixel_ratio;
                let error = if wide_raster_allowed(css_width, document.height, density) {
                    RenderError::TooWide
                } else {
                    RenderError::TooLarge
                };
                stop_load(&active, Err(error));
                return;
            }
            let mut zoom = view.zoom_level();
            if wide {
                let density = if capture_height.is_none() {
                    // At unit zoom WebKit reports the backing scale it uses.
                    // GTK's offscreen widget can report 1 on a 2× Wayland backing.
                    let backing_scale = document.pixel_ratio;
                    zoom = wide_zoom(width, css_width, output.scale, backing_scale);
                    zoom as f32 * backing_scale
                } else {
                    // WebKit's ratio now includes page zoom.
                    document.pixel_ratio
                };
                if !wide_raster_allowed(css_width, document.height, density) {
                    stop_load(&active, Err(RenderError::TooWide));
                    return;
                }
            }
            let needs_viewport =
                capture_height.is_none() || clipped && capture_height != Some(limit);
            if needs_viewport && let Some(window) = view.toplevel().and_downcast::<gtk::Window>() {
                // Hit testing requires a laid-out viewport. For tall mail
                // its height also caps the surface Cairo has to allocate.
                let height = document.height.clamp(UNLAID_HEIGHT, limit);
                view.set_zoom_level(zoom);
                let raster_viewport = |size: i32| (f64::from(size) * zoom).round().max(1.) as i32;
                let (raster_width, raster_height) =
                    (raster_viewport(width), raster_viewport(height));
                view.set_size_request(raster_width, raster_height);
                window.resize(raster_width, raster_height);
                glib::timeout_add_local_once(PAINT_SETTLE, move || {
                    wait_for_images(&view, active, token, Some(height), false);
                });
                return;
            }
            if !collect_geometry {
                // Give viewport-triggered entrance effects the same time to
                // settle as the bitmap had before the geometry probe.
                glib::timeout_add_local_once(PAINT_SETTLE, move || {
                    wait_for_images(&view, active, token, capture_height, true);
                });
                return;
            }
            let region = if clipped {
                webkit2gtk::SnapshotRegion::Visible
            } else {
                webkit2gtk::SnapshotRegion::FullDocument
            };
            map_selection(&view, active, token, document, region);
        },
    );
}

fn map_selection(
    widget: &webkit2gtk::WebView,
    active: Active,
    token: gtk::gio::Cancellable,
    mut document: Document,
    region: webkit2gtk::SnapshotRegion,
) {
    let height = if region == webkit2gtk::SnapshotRegion::Visible {
        SNAPSHOT_HEIGHT_LIMIT
    } else {
        document.height
    };
    let script = format!("{}({}, {height})", selection::PROBE, document.capture_width);
    let view = widget.clone();
    widget.run_javascript_in_world(
        &script,
        "fell-snapshot",
        Some(&token.clone()),
        move |result| {
            if token.is_cancelled() {
                return;
            }
            let mapped = result
                .map_err(|_| "javascript-error")
                .and_then(|result| result.js_value().ok_or("no-value"))
                .and_then(|value| value.to_json(0).ok_or("no-json"))
                .and_then(|json| serde_json::from_str::<Vec<_>>(&json).map_err(|_| "invalid-json"));
            if super::selection_trace_enabled() {
                let (status, blocks) = match &mapped {
                    Ok(blocks) => ("ok", blocks.len()),
                    Err(status) => (*status, 0),
                };
                eprintln!("fell-selection web probe status={status} blocks={blocks}");
            }
            document.text = mapped.unwrap_or_default();
            capture(&view, active, token, document, region, true);
        },
    );
}

fn wide_zoom(width: i32, css_width: u32, output_scale: f32, backing_scale: f32) -> f64 {
    let scale = wide_display_scale(width as f32, css_width as f32) * output_scale;
    // Preserve the CSS viewport when GTK rounds its allocation.
    let allocation = (width as f32 * scale / backing_scale).round().max(1.);
    f64::from(allocation) / f64::from(width)
}

fn wide_raster_allowed(css_width: u32, css_height: i32, density: f32) -> bool {
    super::native::raster_allowed(
        (css_width as f32 * density).ceil() as u32,
        (css_height as f32 * density).ceil() as u32,
    )
}

fn capture(
    widget: &webkit2gtk::WebView,
    active: Active,
    token: gtk::gio::Cancellable,
    mut document: Document,
    region: webkit2gtk::SnapshotRegion,
    retry: bool,
) {
    if token.is_cancelled() {
        return;
    }
    let view = widget.clone();
    let (background, wide) = active
        .borrow()
        .as_ref()
        .map_or((None, false), |load| (load.background, load.output.wide));
    let options = if background.is_some() {
        webkit2gtk::SnapshotOptions::NONE
    } else {
        webkit2gtk::SnapshotOptions::TRANSPARENT_BACKGROUND
    };
    widget.snapshot(region, options, Some(&token.clone()), move |result| {
        if token.is_cancelled() {
            return;
        }
        let clipped = region == webkit2gtk::SnapshotRegion::Visible;
        let image = result
            .ok()
            .and_then(|surface| surface_image(surface, background, clipped, wide, &mut document));
        if super::selection_trace_enabled() {
            eprintln!(
                "fell-selection web snapshot wide={wide} clipped={clipped} painted={} has_text={}",
                image.is_some(),
                image
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.text.is_some()),
            );
        }
        match image {
            Some(image) => {
                if let Some(load) = active.borrow_mut().take() {
                    let _ = load.reply.send(Ok(Some(image)));
                }
            }
            None if retry => {
                glib::timeout_add_local_once(PAINT_SETTLE, move || {
                    capture(&view, active, token, document, region, false);
                });
            }
            None => stop_load(&active, Ok(None)),
        }
    });
}

fn secure(widget: &webkit2gtk::WebView) -> Result<(), Box<dyn std::error::Error>> {
    let settings = WebViewExt::settings(widget).ok_or("missing WebKit settings")?;
    // The offscreen view hands Cairo snapshots to GPUI. Software compositing
    // avoids making the first paint depend on an EGL/DRI3 presentation path.
    settings.set_hardware_acceleration_policy(webkit2gtk::HardwareAccelerationPolicy::Never);
    // Only the fixed decode probe runs, in a separate script world. Mail
    // cannot supply scripts or handlers, and its CSP also denies scripts.
    settings.set_enable_javascript_markup(false);
    settings.set_enable_developer_extras(false);
    settings.set_enable_dns_prefetching(false);
    settings.set_enable_html5_local_storage(false);
    settings.set_enable_page_cache(false);
    settings.set_enable_webaudio(false);
    settings.set_enable_webgl(false);
    settings.set_media_playback_requires_user_gesture(true);
    let no_autoplay = webkit2gtk::WebsitePolicies::builder()
        .autoplay(webkit2gtk::AutoplayPolicy::Deny)
        .build();
    widget.connect_decide_policy(move |_, decision, kind| {
        use webkit2gtk::{
            NavigationPolicyDecisionExt, NavigationType, PolicyDecisionType, URIRequestExt,
        };
        match kind {
            PolicyDecisionType::Response => false,
            PolicyDecisionType::NavigationAction => {
                let internal = decision
                    .downcast_ref::<webkit2gtk::NavigationPolicyDecision>()
                    .and_then(|decision| decision.navigation_action())
                    .is_some_and(|action| {
                        action.navigation_type() == NavigationType::Other
                            && action.request().and_then(|req| req.uri()).as_deref()
                                == Some("about:blank")
                    });
                if internal {
                    decision.use_with_policies(&no_autoplay);
                } else {
                    decision.ignore();
                }
                true
            }
            _ => {
                decision.ignore();
                true
            }
        }
    });
    install_filter(widget)
}

fn install_filter(widget: &webkit2gtk::WebView) -> Result<(), Box<dyn std::error::Error>> {
    use glib::translate::{ToGlibPtr, from_glib_full};
    use webkit2gtk::ffi;

    const RULES: &[u8] = br#"[
      {"trigger":{"url-filter":".*"},"action":{"type":"block"}},
      {"trigger":{"url-filter":"^data:"},"action":{"type":"ignore-previous-rules"}},
      {"trigger":{"url-filter":"^cid:"},"action":{"type":"ignore-previous-rules"}},
      {"trigger":{"url-filter":"^about:blank$","resource-type":["document"]},"action":{"type":"ignore-previous-rules"}}
    ]"#;
    let dir = tempfile::tempdir()?;
    let path = std::ffi::CString::new(dir.path().as_os_str().as_encoded_bytes())?;
    let manager = widget
        .user_content_manager()
        .ok_or("missing WebKit content manager")?;
    let main = glib::MainLoop::new(None, false);
    let done = Rc::new(RefCell::new(None));
    struct Save {
        main: glib::MainLoop,
        manager: webkit2gtk::UserContentManager,
        done: Rc<RefCell<Option<Result<(), glib::Error>>>>,
    }
    unsafe extern "C" fn ready(
        source: *mut glib::gobject_ffi::GObject,
        result: *mut gtk::gio::ffi::GAsyncResult,
        data: glib::ffi::gpointer,
    ) {
        // GLib calls this once on the GTK thread. The boxed state and the
        // returned filter/error are transfer-full.
        unsafe {
            let state = Box::from_raw(data.cast::<Save>());
            let mut error = std::ptr::null_mut();
            let filter = ffi::webkit_user_content_filter_store_save_finish(
                source.cast(),
                result,
                &mut error,
            );
            *state.done.borrow_mut() = Some(if filter.is_null() {
                Err(from_glib_full(error))
            } else {
                ffi::webkit_user_content_manager_add_filter(state.manager.to_glib_none().0, filter);
                ffi::webkit_user_content_filter_unref(filter);
                Ok(())
            });
            state.main.quit();
        }
    }
    let state = Save {
        main: main.clone(),
        manager,
        done: done.clone(),
    };
    let source = glib::Bytes::from_static(RULES);
    // The store belongs to this call until the asynchronous save finishes.
    unsafe {
        let store: glib::Object =
            from_glib_full(ffi::webkit_user_content_filter_store_new(path.as_ptr()).cast());
        ffi::webkit_user_content_filter_store_save(
            store.as_ptr().cast(),
            c"mail-offline".as_ptr(),
            source.to_glib_none().0,
            std::ptr::null_mut(),
            Some(ready),
            Box::into_raw(Box::new(state)).cast(),
        );
        main.run();
    }
    done.borrow_mut()
        .take()
        .ok_or("WebKit content filter did not finish")??;
    Ok(())
}

fn surface_image(
    surface: gtk::cairo::Surface,
    background: Option<u32>,
    clipped: bool,
    wide: bool,
    document: &mut Document,
) -> Option<Snapshot> {
    let mut image = gtk::cairo::ImageSurface::try_from(surface).ok()?;
    image.flush();
    let width = image.width();
    let height = image.height();
    if width <= 0 || height <= UNLAID_HEIGHT {
        return None;
    }
    let Ok(width) = u32::try_from(width) else {
        return None;
    };
    let Ok(height) = u32::try_from(height) else {
        return None;
    };
    let css_width = document.capture_width;
    let pixel_scale = width as f32 / css_width.max(1) as f32;
    let [left, right] = document
        .gutters
        .map(|gutter| (gutter as f32 * pixel_scale).round() as u32);
    if wide && !super::native::raster_allowed(width + left + right, height) {
        return None;
    }
    let (dst_w, dst_h) = super::native::fit_snapshot(width + left + right, height);
    let source_width = (width + left + right) as usize;
    let left = left as usize;
    let paper = document.paper.map(|color| {
        let color = color.or(background);
        let [_, r, g, b] = color.unwrap_or(0).to_be_bytes();
        [b, g, r, if color.is_some() { 255 } else { 0 }]
    });
    let opaque_pixels = image.format() == gtk::cairo::Format::Rgb24;
    let stride = image.stride() as usize;
    let data = image.data().ok()?;
    let src_w = width as usize;
    let src_h = height as usize;
    let dst_w_us = dst_w as usize;
    let dst_h_us = dst_h as usize;
    let mut bgra = Vec::with_capacity(dst_w_us * dst_h_us * 4);
    for y in 0..dst_h_us {
        let src_y = y * src_h / dst_h_us;
        let row = data.get(src_y * stride..src_y * stride + src_w * 4)?;
        if source_width == src_w && src_w == dst_w_us {
            bgra.extend_from_slice(row);
        } else {
            for x in 0..dst_w_us {
                let x = x * source_width / dst_w_us;
                let pixel = if x < left {
                    &paper[0]
                } else {
                    let offset = (x - left) * 4;
                    row.get(offset..offset + 4).unwrap_or(&paper[1])
                };
                bgra.extend_from_slice(pixel);
            }
        }
    }
    let (pixels, _) = bgra.as_chunks_mut::<4>();
    let first = *pixels.first()?;
    if !clipped && pixels.iter().all(|pixel| *pixel == first) {
        return None;
    }
    // Cairo stores native-endian, premultiplied ARGB32. GPUI uploads Frame's
    // backing bytes directly to a BGRA texture; the image wrapper is storage.
    for pixel in pixels {
        if cfg!(target_endian = "big") {
            pixel.reverse();
        }
        let [b, g, r, a] = pixel;
        if opaque_pixels {
            *a = 255;
        }
        if *a != 0 && *a != 255 {
            let alpha = u16::from(*a);
            *b = ((u16::from(*b) * 255) / alpha) as u8;
            *g = ((u16::from(*g) * 255) / alpha) as u8;
            *r = ((u16::from(*r) * 255) / alpha) as u8;
        }
    }
    let last_row_color = if clipped && background.is_some() {
        let mut colors = std::collections::HashMap::new();
        for &[b, g, r, _] in bgra[bgra.len() - dst_w_us * 4..].as_chunks::<4>().0 {
            *colors.entry(u32::from_be_bytes([0, r, g, b])).or_insert(0) += 1;
        }
        colors
            .into_iter()
            .max_by_key(|&(color, count)| (count, color))
            .map(|(color, _)| color)
            .or(background)
    } else {
        background
    };
    let pixels = image::RgbaImage::from_raw(dst_w, dst_h, bgra)?;
    let scale = pixel_scale * dst_w as f32 / source_width as f32;
    let inset = left as f32 * dst_w as f32 / source_width as f32;
    let scale_y = pixel_scale * dst_h as f32 / height as f32;
    let map_rect = |[x, y, w, h]: [f32; 4]| {
        let (x, y) = (inset + x * scale, y * scale_y);
        let w = (w * scale).min(dst_w as f32 - x);
        let h = (h * scale_y).min(dst_h as f32 - y);
        (w > 0. && h > 0.).then_some([x, y, w, h])
    };
    let (links, fallback_links) = snapshot_links(&document.links, map_rect);
    let text = SnapshotText::new(std::mem::take(&mut document.text), map_rect).map(Arc::new);
    let scroll_anchors: Vec<_> = document
        .scroll_anchors
        .iter()
        .map(|anchor| WebAnchor {
            text: anchor.text,
            lines: anchor
                .lines
                .iter()
                .map(|line| line.map(|y| y * scale_y))
                .collect(),
        })
        .collect();
    let remote_rasters: Vec<_> = std::mem::take(&mut document.remote_rasters)
        .into_iter()
        .filter_map(|image| map_rect(image.rect).map(|rect| WebRaster { rect, ..image }))
        .collect();
    Some(Snapshot {
        image: Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(
            pixels
        )])),
        width: dst_w as f32,
        height: dst_h as f32,
        css_width: (css_width + document.gutters.iter().sum::<u32>()) as f32,
        wide,
        clipped,
        document_height: document.height as f32,
        resume_heading: document.resume_heading.as_deref().map(Arc::from),
        last_row_color,
        links: links.into(),
        text,
        fallback_links: fallback_links.into(),
        scroll_anchors: scroll_anchors.into(),
        remote_rasters: remote_rasters.into(),
    })
}

fn snapshot_links(
    measured: &[WebLink],
    rect: impl Fn([f32; 4]) -> Option<[f32; 4]>,
) -> (Vec<WebLink>, Vec<fell_render::Block>) {
    use fell_render::{Block, Inline};

    let mut positioned = Vec::new();
    let mut dropped = Vec::new();
    for link in measured {
        let Some(href) = fell_render::reader_link_target(&link.href) else {
            continue;
        };
        let rects = link
            .rects
            .iter()
            .filter_map(|&part| rect(part))
            .collect::<Vec<_>>();
        let link = WebLink {
            href,
            label: link.label.clone(),
            rects,
        };
        if link.rects.is_empty() {
            dropped.push(link);
        } else {
            positioned.push(link);
        }
    }
    let destination = |href: &str| {
        let (scheme, rest) = href.split_once(':').expect("validated link");
        format!("{}:{rest}", scheme.to_ascii_lowercase())
    };
    let mut seen: std::collections::HashSet<_> = positioned
        .iter()
        .map(|link| destination(&link.href))
        .collect();
    let fallback = dropped
        .into_iter()
        .filter(|link| seen.insert(destination(&link.href)))
        .take(MAX_FALLBACK_LINKS)
        .map(|link| Block::Paragraph {
            inlines: vec![Inline::Link {
                href: link.href,
                children: vec![Inline::Text(link.label)],
            }],
        })
        .collect();
    (positioned, fallback)
}

#[cfg(test)]
mod tests {
    use std::io::ErrorKind;
    use std::net::{TcpListener, UdpSocket};

    use super::*;
    use base64::Engine;

    #[test]
    fn responsive_mail_uses_the_full_reader_frame() {
        run_webkit_test(
            "render::webview::tests::responsive_mail_uses_the_full_reader_frame",
            || {
                let mail = fell_render::WebMail::prepare(concat!(
                    "<style>.paper { width:100%; max-width:600px; background:#273d35; text-align:left }",
                    ".mobile { display:none }",
                    "@media (max-width:600px) { .desktop {display:none} .mobile {display:block} }",
                    "</style><body style='margin:0'><table width='100%' cellspacing='0' cellpadding='0'>",
                    "<tr><td align='center'><div class='paper'>",
                    "<a class='desktop' href='https://example.test/desktop'>Desktop story</a>",
                    "<a class='mobile' href='https://example.test/mobile'>Mobile story</a>",
                    "</div></td></tr></table></body>",
                ));
                for (width, link, left) in [(1000, "desktop", 200.), (600, "mobile", 0.)] {
                    let picture = futures::executor::block_on(render(WebRequest {
                        html: mail.page("light", |_| None),
                        width,
                        background: Some(0xffffff),
                        output: WebOutput::FITTED,
                    }))
                    .unwrap()
                    .expect("WebKit painted the newsletter");
                    assert_eq!(picture.css_width, width as f32);
                    assert_eq!(picture.display_width(700.), width as f32);
                    let [visible] = picture.links.as_ref() else {
                        panic!("expected one visible link");
                    };
                    assert_eq!(visible.href, format!("https://example.test/{link}"));
                    let [x, ..] = css_rect(&picture, visible.rects[0]);
                    assert!((x - left).abs() <= 1., "expected {left}px, got {x}px");
                }
            },
        );
    }

    #[test]
    fn short_and_tall_mail_keep_all_columns_that_fit_the_frame() {
        run_webkit_test(
            "render::webview::tests::short_and_tall_mail_keep_all_columns_that_fit_the_frame",
            || {
                for tall in [false, true] {
                    let tail = if tall {
                        "<div style='height:8300px'></div>"
                    } else {
                        ""
                    };
                    let html = format!(
                        "<body style='margin:0'><div style='width:600px'>\
                         <div style='width:800px;height:60px;background:#7a163f'>\
                         <a style='margin-left:700px' href='https://example.test/story'>Story</a>\
                         </div>{tail}</div></body>"
                    );
                    let mail = fell_render::WebMail::prepare(&html);
                    assert!(mail.snapshot_height(1000., None).is_ok());
                    let capture = |width| {
                        futures::executor::block_on(render(WebRequest {
                            html: mail.page("light", |_| None),
                            width,
                            background: Some(0xffffff),
                            output: WebOutput::FITTED,
                        }))
                    };
                    let picture = capture(1000)
                        .unwrap()
                        .expect("WebKit painted the full frame");
                    assert_eq!(picture.css_width, 1000.);
                    assert_eq!(picture.clipped, tall);
                    let [link] = picture.links.as_ref() else {
                        panic!("expected the link outside the 600px box");
                    };
                    assert_eq!(link.href, "https://example.test/story");
                    let [x, ..] = css_rect(&picture, link.rects[0]);
                    assert!((x - 700.).abs() <= 1., "the link uses CSS coordinates");
                    assert!(matches!(capture(700), Err(RenderError::TooWide)));
                }
            },
        );
    }

    fn contains_display_color(picture: &Snapshot, rgb: [u8; 3]) -> bool {
        picture
            .image
            .as_bytes(0)
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .any(|&[blue, green, red, alpha]| alpha == 255 && [red, green, blue] == rgb)
    }

    // Link rectangles are stored in raster pixels, including WebKit's
    // backing scale and any downsampling. Compare their CSS geometry.
    fn css_rect(picture: &Snapshot, rect: [f32; 4]) -> [f32; 4] {
        let css_per_pixel = picture.css_width / picture.width;
        rect.map(|value| value * css_per_pixel)
    }

    fn estimate_covers_snapshot(label: &str, mail: &fell_render::WebMail, width: i32) -> Snapshot {
        let picture = futures::executor::block_on(render(WebRequest {
            html: mail.page("light", |_| None),
            width,
            background: Some(0xffffff),
            output: WebOutput::FITTED,
        }))
        .unwrap()
        .unwrap_or_else(|| panic!("WebKit painted {label}"));
        let estimate = mail.estimated_height(width as f32);
        let height = picture.display_height(width as f32);
        eprintln!("{label} ({width}px): {height}px snapshot, {estimate}px estimate");
        assert!(estimate >= height, "{label}: {estimate} < {height}");
        picture
    }

    #[test]
    fn only_the_latest_queued_snapshot_is_loaded() {
        let queue = JobQueue::default();
        let [first, second, third] = ["first", "second", "third"].map(|html| {
            queue.submit(WebRequest {
                html: html.into(),
                width: 440,
                background: Some(0xffffff),
                output: WebOutput::FITTED,
            })
        });
        for reply in [first, second] {
            assert!(matches!(
                futures::executor::block_on(reply),
                Ok(Err(RenderError::Superseded))
            ));
        }
        assert_eq!(queue.next().unwrap().request.html, "third");
        assert!(queue.next().is_none());
        drop(third);
    }

    #[test]
    fn hostile_email_makes_zero_webkit_requests() {
        run_webkit_test(
            "render::webview::tests::hostile_email_makes_zero_webkit_requests",
            check_webkit_corpus,
        );
    }

    #[test]
    fn web_scroll_anchors_follow_text_when_an_image_expands() {
        run_webkit_test(
            "render::webview::tests::web_scroll_anchors_follow_text_when_an_image_expands",
            || {
                let mail = fell_render::WebMail::prepare(concat!(
                    "<p>Text above</p><p><img src='https://example.test/map.png' alt='Map'></p>",
                    "<blockquote><p>Text below</p></blockquote>",
                ));
                let mut png = std::io::Cursor::new(Vec::new());
                image::RgbImage::from_pixel(300, 240, image::Rgb([0x25, 0x79, 0x9d]))
                    .write_to(&mut png, image::ImageFormat::Png)
                    .unwrap();
                let src = format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(png.get_ref())
                );
                let render = |html| {
                    futures::executor::block_on(render(WebRequest {
                        html,
                        width: 440,
                        background: Some(0xffffff),
                        output: WebOutput::FITTED,
                    }))
                    .unwrap()
                    .expect("WebKit drew the mail")
                };
                let blocked = render(mail.page("light", |_| None));
                let loaded =
                    render(mail.page_with_remote_images("light", None, |_| Some(src.clone())));
                let [above, tile, below] = blocked.scroll_anchors.as_ref() else {
                    panic!("expected two text anchors and the image placeholder");
                };
                let [next_above, image, next_below] = loaded.scroll_anchors.as_ref() else {
                    panic!("the image kept its document position");
                };
                assert!(above.text && below.text && !tile.text);
                assert!(next_above.text && next_below.text && !image.text);
                assert!(blocked.remote_rasters.is_empty());
                let [raster] = loaded.remote_rasters.as_ref() else {
                    panic!("one painted consented image");
                };
                assert_eq!(
                    raster.source,
                    fell_render::remote_image_key("https://example.test/map.png")
                );
                assert_eq!(raster.rect[1], image.lines[0][0]);
                assert_eq!(above.lines, next_above.lines);
                assert!(next_below.lines[0][0] - below.lines[0][0] > 120.);
                assert!(contains_display_color(&loaded, [0x25, 0x79, 0x9d]));

                let clipped = fell_render::WebMail::prepare(
                    "<p style='height:40px;overflow:hidden'><img src='https://example.test/map.png' alt='Map'></p>",
                );
                let clipped =
                    render(clipped.page_with_remote_images("light", None, |_| Some(src.clone())));
                assert!(contains_display_color(&clipped, [0x25, 0x79, 0x9d]));
                assert!(clipped.remote_rasters.is_empty());
            },
        );
    }

    #[test]
    fn colorless_webkit_geometry_matches_the_native_reader() {
        run_webkit_test(
            "render::webview::tests::colorless_webkit_geometry_matches_the_native_reader",
            || {
                check_gmail_reply();
                check_thunderbird_paragraphs();
                check_colorless_reader_rhythm();
                check_default_web_line_height();
                check_authored_paragraph_end_height();
                check_standalone_image_rhythm();
                check_gmail_list_rhythm();
                check_wrapping_heading_rhythm();
            },
        );
    }

    #[test]
    fn webkit_selection_separates_adjacent_inline_boxes() {
        run_webkit_test(
            "render::webview::tests::webkit_selection_separates_adjacent_inline_boxes",
            || {
                let copied = ["inline-block", "inline-flex", "inline-grid", "inline-table"]
                    .map(|display| {
                        let html = format!(
                            r#"<p><span style="display:{display}">Name</span><span style="display:{display}">Ada</span></p>
                                <p><span style="display:{display}">Date</span> <span style="display:{display}">Today</span></p>
                                <p>Hello <span style="display:{display}">Ada</span> today.</p>
                                <p>Read <a href="https://example.test" style="display:{display}">this</a>.</p>
                                <ol><li>Keep <span style="display:{display}">this</span> item.</li></ol>
                                <p>Work<b>bench</b></p>"#,
                        );
                        futures::executor::block_on(render(WebRequest {
                            html,
                            width: 440,
                            background: Some(0xffffff),
                            output: WebOutput::FITTED,
                        }))
                        .unwrap()
                        .unwrap()
                        .text
                        .as_ref()
                        .expect("inline box text")
                        .text
                        .to_string()
                    });
                assert_eq!(
                    copied,
                    ["Name Ada\n\nDate Today\n\nHello Ada today.\n\nRead this.\n\nKeep this item.\n\nWorkbench";
                        4],
                );
            },
        );
    }

    #[test]
    fn webkit_selection_keeps_flex_and_grid_rows() {
        run_webkit_test(
            "render::webview::tests::webkit_selection_keeps_flex_and_grid_rows",
            || {
                let picture = futures::executor::block_on(render(WebRequest {
                    html: r#"<div style="display:flex"><b>THE LAKESIDE DISPATCH</b><span>No. 42</span></div>
                        <div style="display:flex;flex-wrap:wrap;width:140px"><span style="width:60px">East</span><span style="width:60px">Pier</span><span style="width:90px">Tomorrow</span></div>
                        <div style="display:grid;grid-template-columns:repeat(2,1fr)"><b>Name</b><span>Ada</span><b>Time</b><span>Today</span></div>
                        <div style="display:flex;flex-direction:column"><b>North</b><span>South</span></div>
                        <div style="display:flex">Ferry<span>08:15</span></div>
                        <div style="display:flex"><div>Total</div><div style="display:flex;justify-content:flex-end">$42.00</div></div>
                        <div style="display:flex;flex-direction:column"><div style="display:flex"><b>A</b><b>B</b></div><div style="display:flex"><b>C</b></div></div>
                        <div style="display:grid;grid-template-columns:1fr 1fr"><span><span style="display:inline-flex"><b>From</b></span></span><span>Harbour</span></div>
                        <p>Work<b>bench</b></p>"#
                        .into(),
                    width: 440,
                    background: Some(0xffffff),
                    output: WebOutput::FITTED,
                }))
                .unwrap()
                .unwrap();
                assert_eq!(
                    picture.text.unwrap().text.as_ref(),
                    concat!(
                        "THE LAKESIDE DISPATCH No. 42\n\nEast Pier\nTomorrow\n\nName Ada\nTime Today",
                        "\n\nNorth\nSouth\n\nFerry 08:15\n\nTotal $42.00\n\nA B\nC\n\nFrom Harbour\n\nWorkbench",
                    )
                );
            },
        );
    }

    #[test]
    fn webkit_selection_reaches_the_end_of_heavily_wrapped_mail() {
        run_webkit_test(
            "render::webview::tests::webkit_selection_reaches_the_end_of_heavily_wrapped_mail",
            || {
                let mut html = String::from(
                    "<style>body{margin:0;font:13px/16px monospace} p{margin:0;overflow-wrap:anywhere}</style>",
                );
                let mut expected = String::new();
                for line in 0..130 {
                    let token = format!("{line:04}{}", "ABCDEFGHIJKLMNOPQRSTUVWXYZ".repeat(6));
                    html.push_str(&format!("<p>{token}</p>"));
                    expected.push_str(&token);
                    expected.push_str("\n\n");
                }
                html.push_str("<footer>End of the dispatch.</footer>");
                expected.push_str("End of the dispatch.");
                let picture = futures::executor::block_on(render(WebRequest {
                    html,
                    width: 440,
                    background: Some(0xffffff),
                    output: WebOutput::FITTED,
                }))
                .unwrap()
                .unwrap();
                assert!(!picture.clipped, "fixture fits in the bitmap");
                let map = picture.text.unwrap();
                assert_eq!(map.blocks.len(), 131);
                assert_eq!(map.text.as_ref(), expected);
            },
        );
    }

    #[test]
    fn webkit_selection_respects_pointer_disabled_clip_paths_at_wide_offsets() {
        run_webkit_test(
            "render::webview::tests::webkit_selection_respects_pointer_disabled_clip_paths_at_wide_offsets",
            || {
                let picture = futures::executor::block_on(render(WebRequest {
                    html: r#"<div style="width:1400px;font:16px/24px monospace">
                        <p style="clip-path:circle(80px at 64px 12px);pointer-events:none">Harbour<span style="margin-left:180px">Masked</span></p>
                        <p style="clip-path:circle(80px at 64px 12px);margin-left:650px;pointer-events:none!important">Ferry<span style="margin-left:180px">Secret</span></p>
                        <p>Outside</p></div>"#
                        .into(),
                    width: 440,
                    background: Some(0xffffff),
                    output: WebOutput { wide: true, scale: 1.25 },
                }))
                .unwrap()
                .unwrap();
                let map = picture.text.as_ref().unwrap();
                assert_eq!(map.text.as_ref(), "Harbour\n\nFerry\n\nOutside");
                let ferry = map.blocks[1].range.start;
                let fragment = map
                    .between(0., picture.height)
                    .iter()
                    .find(|part| part.range.start == ferry)
                    .unwrap();
                assert!(css_rect(&picture, fragment.rect)[0] > 650.);
            },
        );
    }

    #[test]
    fn webkit_selection_measures_proportional_graphemes() {
        run_webkit_test(
            "render::webview::tests::webkit_selection_measures_proportional_graphemes",
            || {
                let picture = futures::executor::block_on(render(WebRequest {
                    html: "<body style='font:32px sans-serif'><p>i\u{301}llWW</p><p dir='rtl'>וולשמ</p></body>"
                        .into(),
                    width: 440,
                    background: Some(0xffffff),
                    output: WebOutput::FITTED,
                }))
                .unwrap()
                .unwrap();
                let map = picture.text.unwrap();
                let [left, right] = map.between(0., picture.height) else {
                    panic!("expected two proportional text runs");
                };
                for (part, rtl) in [(left, false), (right, true)] {
                    let carets = part.carets.as_ref().expect("measured proportional carets");
                    assert_eq!(carets.rtl, rtl);
                    assert_eq!(carets.advances.len(), 4, "five graphemes");
                    assert!(carets.advances[0] < 0.2);
                }
                assert_eq!(map.text.as_ref(), "i\u{301}llWW\n\nוולשמ");
            },
        );
    }

    #[test]
    fn webkit_selection_keeps_bulleted_newsletters() {
        run_webkit_test(
            "render::webview::tests::webkit_selection_keeps_bulleted_newsletters",
            || {
                let html = r#"<body style="color:#132131">
                    <h1>Today at the harbour</h1>
                    <ul style="list-style:disc"><li>Ferry updates</li><li>Weather</li></ul>
                    <ol style="list-style:square"><li>Book ahead</li><li>Bring ID</li></ol>
                    <ul style="list-style:circle"><li>Last ferry</li></ul>
                    <p>See you on the pier.</p>
                    </body>"#;
                for output in [
                    WebOutput::FITTED,
                    WebOutput {
                        wide: true,
                        scale: 1.25,
                    },
                ] {
                    let picture = futures::executor::block_on(render(WebRequest {
                        html: html.into(),
                        width: 440,
                        background: Some(0xffffff),
                        output,
                    }))
                    .unwrap()
                    .unwrap();
                    let map = picture.text.as_ref().expect("bulleted newsletter text");
                    assert_eq!(
                        map.text.as_ref(),
                        "Today at the harbour\n\nFerry updates\n\nWeather\n\nBook ahead\n\nBring ID\n\nLast ferry\n\nSee you on the pier.",
                    );
                    for (block, shape) in map.blocks[1..6].iter().zip([0, 0, 2, 2, 1]) {
                        assert_eq!(
                            block.ctx.marker,
                            Some(super::super::native::Marker::Bullet(shape))
                        );
                    }
                }
            },
        );
    }

    #[test]
    fn webkit_selection_keeps_the_painted_reader_bullet() {
        run_webkit_test(
            "render::webview::tests::webkit_selection_keeps_the_painted_reader_bullet",
            || {
                let mail = fell_render::WebMail::prepare("<ul><li>Ferry updates</li></ul>");
                let text = fell_render::WebTextStyle {
                    family: None,
                    size: 15.,
                    foreground: 0x222222,
                    link: 0x000080,
                    border: 0x888888,
                    inset: true,
                };
                let picture = futures::executor::block_on(render(WebRequest {
                    html: mail.page_with_style("light", Some(&text), |_| None),
                    width: 440,
                    background: Some(0xffffff),
                    output: WebOutput::FITTED,
                }))
                .unwrap()
                .unwrap();
                let map = picture.text.as_ref().expect("bulleted reader text");
                assert_eq!(map.text.as_ref(), "Ferry updates");
                assert_eq!(
                    map.blocks[0].ctx.marker,
                    Some(super::super::native::Marker::Bullet(0))
                );
            },
        );
    }

    #[test]
    fn webkit_selection_keeps_large_list_ordinals() {
        run_webkit_test(
            "render::webview::tests::webkit_selection_keeps_large_list_ordinals",
            || {
                let html = r#"<p>Harbour timetable</p>
                    <ol start="2147483647"><li>Next crossing</li><li>Return crossing</li></ol>
                    <ol start="-2147483648" reversed><li>Monday</li><li>Sunday</li></ol>"#;
                let picture = futures::executor::block_on(render(WebRequest {
                    html: html.into(),
                    width: 440,
                    background: Some(0xffffff),
                    output: WebOutput::FITTED,
                }))
                .unwrap()
                .unwrap();
                let map = picture
                    .text
                    .as_ref()
                    .expect("mail with large list ordinals");
                assert_eq!(
                    map.text.as_ref(),
                    "Harbour timetable\n\nNext crossing\n\nReturn crossing\n\nMonday\n\nSunday",
                );
                assert_eq!(
                    map.blocks[2].ctx.marker,
                    Some(super::super::native::Marker::Ordinal(
                        fell_render::ListLabelStyle::Decimal,
                        2147483648,
                    )),
                );
                assert_eq!(
                    map.blocks[4].ctx.marker,
                    Some(super::super::native::Marker::SignedDecimal(-2147483649)),
                );
            },
        );
    }

    #[test]
    fn webkit_selection_maps_visible_text_in_document_order() {
        run_webkit_test(
            "render::webview::tests::webkit_selection_maps_visible_text_in_document_order",
            || {
                let html = r#"<html><body style="margin:0;color:#132131">
                    <div style="display:none">Hidden</div>
                    <div style="height:0;overflow:hidden">Preview</div>
                    <div style="height:1px;overflow:hidden">Barely visible preview</div>
                    <div style="opacity:0"><span>Invisible</span></div>
                    <p style="clip:rect(0px, 0px, 0px, 0px)"><span style="overflow:hidden">Ships</span> <b>to</b>day<br>Bring   ID</p>
                    <blockquote><p>Café and 余白</p></blockquote>
                    <ol type="A" start="4"><li>First</li><li>Second</li></ol>
                    <table role="presentation" style="width:1400px"><tr><td>One</td><td>Two</td></tr>
                    <tr><td>Three</td><td>Four</td></tr></table>
                    <table role="presentation"><tr><td>Layout</td><td>only</td></tr></table>
                    <p style="clip-path:inset(50%)">Clipped out</p>
                    <p style="clip-path:circle(0px)">Also clipped out</p>
                    <p style="font:16px monospace;width:4ch;overflow:hidden;white-space:nowrap">ABCDHIDDEN</p>
                    <p style="width:80px;overflow-wrap:anywhere">ABCDEFGHIJKLMNOPQRSTUVWXYZ</p>
                    <ol start="-1"><li>Negative</li></ol>
                    <ol style="list-style-type:disc"><li>Bullet</li></ol>
                    </body></html>"#;
                for scale in [1., 1.25, 2.] {
                    let picture = futures::executor::block_on(render(WebRequest {
                        html: html.into(),
                        width: 440,
                        background: Some(0xffffff),
                        output: WebOutput { wide: true, scale },
                    }))
                    .unwrap()
                    .unwrap();
                    let map = picture.text.as_ref().expect("WebKit text");
                    assert_eq!(
                        map.text.as_ref(),
                        concat!(
                            "Ships today\nBring ID\n\nCafé and 余白\n\nFirst\n\nSecond",
                            "\n\nOne\n\nTwo\n\nThree\n\nFour\n\nLayout\n\nonly\n\nABCD",
                            "\n\nABCDEFGHIJKLMNOPQRSTUVWXYZ\n\nNegative\n\nBullet",
                        ),
                        "at {scale}×"
                    );
                    assert_eq!(map.blocks[1].ctx.quote, 1);
                    assert_eq!(
                        map.blocks[2].ctx.marker,
                        Some(super::super::native::Marker::Ordinal(
                            fell_render::ListLabelStyle::UpperAlpha,
                            4
                        )),
                    );
                    assert_eq!(map.blocks[4].ctx.cell, Some((1, 0, 0)));
                    assert_eq!(map.blocks[7].ctx.cell, Some((1, 1, 1)));
                    assert_eq!(map.blocks[8].ctx.cell, None, "layout table");
                    let letters = &map.blocks[11].range;
                    let parts: Vec<_> = map
                        .between(0., picture.height)
                        .iter()
                        .filter(|part| letters.contains(&part.range.start))
                        .collect();
                    assert_eq!(parts.iter().map(|part| part.range.len()).sum::<usize>(), 26);
                    assert!(parts.first().unwrap().rect[1] < parts.last().unwrap().rect[1]);
                    assert_eq!(
                        map.blocks[12].ctx.marker,
                        Some(super::super::native::Marker::SignedDecimal(-1))
                    );
                    assert_eq!(
                        map.blocks[13].ctx.marker,
                        Some(super::super::native::Marker::Bullet(0))
                    );
                    let fragment = map
                        .between(0., picture.height)
                        .iter()
                        .find(|part| &map.text[part.range.clone()] == "Four")
                        .unwrap();
                    let [x, y, w, h] = css_rect(&picture, fragment.rect);
                    assert!(x > 440. && x + w < picture.css_width);
                    assert!(y + h < picture.height * picture.css_width / picture.width);
                }
                let clipped = futures::executor::block_on(render(WebRequest {
                    html: "<p>Visible text</p><p style='margin-top:9000px'>Off the snapshot</p>"
                        .into(),
                    width: 440,
                    background: Some(0xffffff),
                    output: WebOutput::FITTED,
                }))
                .unwrap()
                .unwrap();
                assert!(clipped.clipped);
                assert_eq!(clipped.text.unwrap().text.as_ref(), "Visible text");

                let animated = futures::executor::block_on(render(WebRequest {
                    html: r#"<style>
                        @keyframes across { from {left:0} to {left:240px} }
                        #moving {position:absolute;top:40px;animation:across 800ms linear infinite;
                            color:red;font:24px sans-serif}
                    </style><p id="moving">Moving</p>"#
                        .into(),
                    width: 440,
                    background: Some(0xffffff),
                    output: WebOutput::FITTED,
                }))
                .unwrap()
                .unwrap();
                let map = animated.text.as_ref().unwrap();
                let [left, _, width, _] = map.between(0., animated.height)[0].rect;
                let mut red = animated
                    .image
                    .as_bytes(0)
                    .unwrap()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .enumerate()
                    .filter(|(_, [b, g, r, _])| *r > 220 && *b < 40 && *g < 40)
                    .map(|(i, _)| (i % animated.width as usize) as f32)
                    .peekable();
                assert!(red.peek().is_some(), "WebKit painted the moving text");
                assert!(red.all(|x| x >= left - 2. && x <= left + width + 2.));

                let revealed = futures::executor::block_on(render(WebRequest {
                    html: r#"<style>
                        @keyframes reveal { from {opacity:0} to {opacity:1} }
                        @media (min-height:150px) {
                            p {animation:reveal 120ms step-end both}
                        }
                    </style><main style="height:240px"><p>Revealed</p></main>"#
                        .into(),
                    width: 440,
                    background: Some(0xffffff),
                    output: WebOutput::FITTED,
                }))
                .unwrap()
                .unwrap();
                assert_eq!(revealed.text.unwrap().text.as_ref(), "Revealed");
            },
        );
    }

    /// GPUI 0.3 no longer rounds layout to whole logical pixels, so the
    /// native reader can land half a pixel from WebKit's snapshot.
    fn assert_same_geometry(native: (f32, f32), web: (f32, f32), context: &str) {
        assert!(
            (native.0 - web.0).abs() <= 0.5 && (native.1 - web.1).abs() <= 0.5,
            "{context}: native {native:?} vs web {web:?}"
        );
    }

    fn run_webkit_test(test: &str, check: fn()) {
        use fell_core::test_support::skip_unless_available;

        const CHILD: &str = "FELL_WEBKIT_CORPUS_CHILD";
        const COMPLETED: &str = "WebKit corpus passed";
        let no_display =
            std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none();
        let required = std::env::var_os("CI").is_some()
            || std::env::var_os("FELL_REQUIRE_ALL_TESTS").is_some();
        if no_display
            && !required
            && skip_unless_available(
                test,
                Some("WebKit requires an isolated Wayland or X11 display".into()),
            )
        {
            return;
        }

        if std::env::var_os(CHILD).is_some() {
            let passed = std::panic::catch_unwind(|| {
                assert!(!no_display, "the WebKit test child requires a display");
                check();
                eprintln!("{COMPLETED}");
            })
            .is_ok();
            // GTK and WebKit own a process-lifetime worker. WebKit's thread
            // exit handler can deadlock with its IPC threads, and C exit
            // handlers can race them. The supervisor checks the completed
            // corpus and status after the kernel closes the child process.
            // SAFETY: This branch runs only in the isolated test child,
            // after the checks have returned or their panic was reported.
            unsafe { libc::_exit(if passed { 0 } else { 101 }) }
        }

        let executable = std::env::current_exe().unwrap();
        let mut command = if no_display {
            // The Ubuntu runner ships Xvfb. Give just this child a display.
            let mut command = std::process::Command::new("xvfb-run");
            command
                .args(["-a", "--"])
                .arg(&executable)
                .env("GDK_BACKEND", "x11")
                .env_remove("DBUS_SESSION_BUS_ADDRESS");
            command
        } else {
            std::process::Command::new(executable)
        };
        // Match fell-dev's software fallback when DRM has no render node.
        let has_render_node = std::fs::read_dir("/dev/dri").is_ok_and(|entries| {
            entries
                .flatten()
                .any(|entry| entry.file_name().as_encoded_bytes().starts_with(b"renderD"))
        });
        if no_display || !has_render_node {
            command
                .env("LIBGL_ALWAYS_SOFTWARE", "1")
                .env("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
        let output = command
            .args(["--exact", test, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .expect("start the isolated WebKit test child");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            output.status.success() && stderr.lines().any(|line| line == COMPLETED),
            "{}\n{stderr}",
            String::from_utf8_lossy(&output.stdout),
        );
        eprint!("{stderr}");
    }

    #[test]
    fn wide_webkit_raster_matches_output_scale() {
        run_webkit_test(
            "render::webview::tests::wide_webkit_raster_matches_output_scale",
            || {
                let beyond_raster_limit = fell_render::WebMail::prepare(
                    "<div style='width:calc(9000px + 1%)'>Too wide to rasterize</div>",
                );
                assert!(matches!(
                    futures::executor::block_on(render(WebRequest {
                        html: beyond_raster_limit.page("light", |_| None),
                        width: 432,
                        background: None,
                        output: WebOutput {
                            wide: true,
                            scale: 2.
                        },
                    })),
                    Err(RenderError::TooWide)
                ));

                let mail = fell_render::WebMail::prepare(concat!(
                    "<style>@media (width:530px) { .flag { background:#30784f } }</style>",
                    "<table width='2400' bgcolor='white' cellspacing='0'><tr>",
                    "<td class='flag' width='1800'>Harbor news</td>",
                    "<td><a href='https://dispatch.test/notice'>Read the notice</a></td>",
                    "</tr></table>",
                ));
                for device in [1., 1.25, 2.] {
                    let photo = futures::executor::block_on(render(WebRequest {
                        html: mail.page("light", |_| None),
                        width: 530,
                        background: Some(0xffffff),
                        output: WebOutput {
                            wide: true,
                            scale: device,
                        },
                    }))
                    .unwrap()
                    .expect("wide snapshot");
                    assert!(contains_display_color(&photo, [0x30, 0x78, 0x4f]));
                    let expected = photo.display_width(530.) * device;
                    // The integer GTK viewport can introduce one physical pixel of
                    // rounding across the viewport, plus rounding at the raster edges.
                    let rounding = photo.css_width / 530. + 2.;
                    assert!(
                        (expected - photo.width).abs() <= rounding,
                        "device {device}: {} raster px, expected {expected}",
                        photo.width
                    );
                    let link = &photo.links[0];
                    assert_eq!(link.href, "https://dispatch.test/notice");
                    assert!(link.rects[0][0] > 530. * device);
                }
            },
        );
    }

    #[test]
    fn a_tall_snapshot_preserves_the_right_column() {
        run_webkit_test(
            "render::webview::tests::a_tall_snapshot_preserves_the_right_column",
            || {
                let newsletter = |width, height| {
                    fell_render::WebMail::prepare(&format!(
                        r#"<div style="width:{width}px">
                        <p style="margin:0 0 0 auto;width:120px;text-align:right;background:#30784f">
                        <a href="https://dispatch.test/notice">Read the notice</a></p>
                        <div style="height:{height}px">Newsletter archive</div></div>"#,
                    ))
                };
                let snapshot = |mail: &fell_render::WebMail, width, output| {
                    futures::executor::block_on(render(WebRequest {
                        html: mail.page("light", |_| None),
                        width,
                        background: Some(0xffffff),
                        output,
                    }))
                };
                for width in [600, 900] {
                    let huge = newsletter(width, 8 * SNAPSHOT_HEIGHT_LIMIT);
                    assert!(matches!(
                        snapshot(&huge, 432, WebOutput::FITTED),
                        Err(RenderError::TooLarge)
                    ));
                }
                let mail = newsletter(600, SNAPSHOT_HEIGHT_LIMIT + 160);
                assert!(matches!(
                    snapshot(&mail, 432, WebOutput::FITTED),
                    Err(RenderError::TooWide)
                ));

                for (width, output) in [
                    (680, WebOutput::FITTED),
                    (
                        432,
                        WebOutput {
                            wide: true,
                            scale: 1.,
                        },
                    ),
                ] {
                    let picture = snapshot(&mail, width, output)
                        .unwrap()
                        .expect("the right column fits this snapshot");
                    assert!(picture.document_height > SNAPSHOT_HEIGHT_LIMIT as f32);
                    assert_eq!(picture.clipped, !output.wide);
                    assert!(super::super::native::raster_allowed(
                        picture.width as u32,
                        picture.height as u32,
                    ));
                    assert!(contains_display_color(&picture, [0x30, 0x78, 0x4f]));
                    assert!(picture.fallback_links.is_empty());
                    let [link] = picture.links.as_ref() else {
                        panic!("expected one link in the right column");
                    };
                    assert_eq!(link.href, "https://dispatch.test/notice");
                    let [x, _, width, _] = link.rects[0];
                    assert!(x * picture.css_width / picture.width > 432.);
                    assert!(x + width <= picture.width);
                }
                assert!(matches!(
                    snapshot(
                        &mail,
                        432,
                        WebOutput {
                            wide: false,
                            scale: 2.
                        }
                    ),
                    Err(RenderError::TooLarge)
                ));
                let dense = newsletter(600, 13_000);
                assert!(matches!(
                    snapshot(&dense, 432, WebOutput::FITTED),
                    Err(RenderError::TooLarge)
                ));
            },
        );
    }

    fn check_webkit_corpus() {
        let local_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        // UDP connect selects a local interface without sending a datagram.
        // A second loopback address still gives us a distinct origin on an
        // isolated machine with no non-loopback interface or default route.
        let public_listener = TcpListener::bind("192.0.2.1:0")
            .or_else(|_| {
                let route = UdpSocket::bind("0.0.0.0:0")?;
                route.connect("192.0.2.1:80")?;
                TcpListener::bind((route.local_addr()?.ip(), 0))
            })
            .or_else(|_| TcpListener::bind("127.0.0.2:0"))
            .expect("bind a second origin for the WebKit probe");
        for listener in [&local_listener, &public_listener] {
            listener.set_nonblocking(true).unwrap();
        }
        let local = format!("http://{}", local_listener.local_addr().unwrap());
        let public = format!("http://{}", public_listener.local_addr().unwrap());
        let dir = tempfile::tempdir().unwrap();
        let image_path = dir.path().join("probe.png");
        image::RgbImage::from_pixel(16, 16, image::Rgb([0x15, 0xba, 0x3f]))
            .save(&image_path)
            .unwrap();
        let file = url::Url::from_file_path(image_path).unwrap();
        let svg_https = public.replacen("http:", "https:", 1);
        let data_svg = base64::engine::general_purpose::STANDARD.encode(format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="32" height="16"><image href="{svg_https}/svg-data" width="16" height="16"/><image href="{file}" x="16" width="16" height="16"/></svg>"#
        ));

        // Deliberately bypass the sanitizer and CSP. The WebKit defenses
        // must still render the document without issuing a resource request.
        let html = format!(
            r#"<head>
            <link rel="preconnect" href="{public}">
            <link rel="dns-prefetch" href="//render-probe.invalid">
            <link rel="prefetch" href="{public}/prefetch">
            <link rel="icon" href="{local}/favicon">
            <meta http-equiv="refresh" content="0; url={local}/refresh">
            <style>@import "{public}/style";
            @im/*x*/port "{public}/split-style";
            @font-face {{ font-family: Probe; src: url({public}/font); }}
            p {{ font-family: Probe; background: image-set(url({public}/bg) 1x); }}
            div {{ background: url/*x*/({public}/split-bg); }}
            .image-set {{ background: image-set("{public}/quoted" 1x); }}
            .webkit {{ background: -webkit-image-set(url("") 1x, "{public}/webkit-quoted" 2x); }}
            .image {{ background: image("{public}/image"); }}
            .cross-fade {{ background: cross-fade("{public}/cross-fade", red); }}
            .var {{ --y: image-set("{public}/variable" 1x); background: var(--y); }}
            @media (width: 440px) {{ .width-probe {{ background-color: #7a163f; }} }}
            </style></head>
            <body><p class="width-probe">Offline preview</p><div>Probe</div>
            <script>document.querySelector('.width-probe').style.background = '#02e503';</script>
            <img src="data:image/svg+xml;base64,{data_svg}" width="32" height="16">
            <p class="image-set">Image set</p><p class="webkit">WebKit image set</p>
            <p class="image">Image</p><p class="cross-fade">Cross fade</p>
            <p class="var">Custom property</p>
            <p style='background: image-set("{public}/inline-set" 1x)'>Inline image set</p>
            <p style='background: -webkit-image-set(url("") 1x, "{public}/inline-webkit" 2x)'>Inline WebKit image set</p>
            <p style='background: image("{public}/inline-image")'>Inline image</p>
            <p style='background: cross-fade("{public}/inline-cross-fade", red)'>Inline cross fade</p>
            <p style='--y: image-set("{public}/inline-variable" 1x); background: var(--y)'>Inline custom property</p>
            <img src="{local}/pixel"><img src="{public}/pixel" srcset="{public}/srcset 2x">
            <img src="{file}" width="16" height="16">
            <iframe src="{public}/frame"></iframe>
            <form action="{local}/form"><input></form>
            <script>fetch("{local}/script");</script>
            <a href="{public}/link" ping="{local}/ping">Link</a>
            <svg xmlns="http://www.w3.org/2000/svg">
              <defs>
                <filter id="filter"><feImage href="{public}/fe-image" xlink:href="{local}/fe-xlink"/></filter>
                <linearGradient href="{public}/gradient"/>
                <pattern href="{file}"/>
                <filter href="{public}/filter"/>
                <cursor href="{public}/cursor"/>
                <font-face><font-face-src><font-face-uri href="{public}/font-face"/></font-face-src></font-face>
              </defs>
              <image href="{public}/svg" filter="url(#filter)" data-src="{local}/data">
                <set attributeName="href" to="{file}"/>
                <animate attributeName="href" values="{public}/values;relative.png"
                  from="{public}/from" to="{local}/to" by="{public}/by"/>
              </image>
              <text><textPath href="{public}/path">Text</textPath></text>
              <animateMotion><mpath href="{public}/motion"/></animateMotion>
              <rect width="10" height="10" fill="url({public}/fill)" stroke="url({file})"
                filter="url({public}/paint-filter)" mask="url({public}/mask)"
                clip-path="url({public}/clip)"/>
            </svg>
            </body>"#
        );
        let start = super::super::proxy::requests();
        let picture = futures::executor::block_on(render(WebRequest {
            html,
            width: 440,
            background: Some(0xffffff),
            output: WebOutput::FITTED,
        }))
        .unwrap()
        .expect("WebKit drew the hostile document");
        assert!(
            contains_display_color(&picture, [0x7a, 0x16, 0x3f]),
            "the 440px CSS viewport paints #7a163f",
        );
        assert!(!contains_display_color(&picture, [0x3f, 0x16, 0x7a]));
        assert!(!contains_display_color(&picture, [0x02, 0xe5, 0x03]));
        assert!(!contains_display_color(&picture, [0x15, 0xba, 0x3f]));
        assert_eq!(super::super::proxy::requests() - start, 0);
        for listener in [local_listener, public_listener] {
            assert_eq!(listener.accept().unwrap_err().kind(), ErrorKind::WouldBlock);
        }
        eprintln!(
            "hostile WebKit corpus drew a frame without proxy, origin or file loads ({public})"
        );

        for html in [
            "<div style='width:calc(100000px + 1%)'>Too wide to rasterize</div>",
            "<table width='8180' bgcolor='white'><tr><td>Table</td></tr></table>",
            "<table><tr><td style='min-width:5000px'>Left</td><td style='min-width:5000px'>Right</td></tr></table>",
            "<table style='width:600em'><tr><td>Table</td></tr></table>",
        ] {
            let too_wide = fell_render::WebMail::prepare(html);
            assert!(
                matches!(
                    futures::executor::block_on(render(WebRequest {
                        html: too_wide.page("light", |_| None),
                        width: 440,
                        background: Some(0xffffff),
                        output: WebOutput::FITTED,
                    })),
                    Err(RenderError::TooWide)
                ),
                "{html}"
            );
        }

        // A fixed table fits at its authored width or switches to Wide view.
        for width in [432, 500] {
            for newsletter in [400, 450, 600, 1200, 2400] {
                let accepted = newsletter + 14 <= width;
                let mail = fell_render::WebMail::prepare(&format!(
                    "<table width='{newsletter}' bgcolor='white' cellspacing='0'><tr><td>Harbor news</td></tr></table>"
                ));
                assert_eq!(
                    mail.estimated_height_with_style(width as f32, None)
                        .is_some(),
                    accepted
                );
                let result = futures::executor::block_on(render(WebRequest {
                    html: mail.page("light", |_| None),
                    width,
                    background: Some(0xffffff),
                    output: WebOutput::FITTED,
                }));
                if accepted {
                    assert!(
                        matches!(result, Ok(Some(_))),
                        "{newsletter}px in a {width}px card"
                    );
                } else {
                    assert!(
                        matches!(result, Err(RenderError::TooWide)),
                        "{newsletter}px in a {width}px card"
                    );
                    let wide = futures::executor::block_on(render(WebRequest {
                        html: mail.page("light", |_| None),
                        width,
                        background: Some(0xffffff),
                        output: WebOutput {
                            wide: true,
                            scale: 1.,
                        },
                    }))
                    .unwrap()
                    .expect("wide view paints at a readable scale");
                    assert!(wide.wide);
                    assert!((wide.display_width(width as f32) - wide.width).abs() <= 2.);
                    assert!(wide.display_width(width as f32) / wide.css_width >= 0.5);
                }
            }
        }

        let blocked = fell_render::WebMail::prepare(
            r#"<style>@media (width:360px) { p { background:#7a163f; } }</style><p>Preview</p>
            <img src="https://cdn.example.test/width-only" width="300" alt="A photo" style="display:block">"#,
        );
        assert!(blocked.has_remote_images());
        let picture = estimate_covers_snapshot("blocked width-only image", &blocked, 360);
        assert!(
            contains_display_color(&picture, [0x7a, 0x16, 0x3f]),
            "the reused snapshot uses a 360px CSS viewport",
        );
        let height = picture.display_height(360.);
        assert!(height >= 190., "placeholder height: {height}");
        let without_alt = fell_render::WebMail::prepare(
            r#"<style>@media (width:360px) { p { background:#7a163f; } }</style><p>Preview</p>
            <img src="https://cdn.example.test/width-only" width="300" alt="" style="display:block">"#,
        );
        let without_alt =
            estimate_covers_snapshot("blocked image with no label", &without_alt, 360);
        assert_eq!(picture.height, without_alt.height);
        assert_ne!(picture.image.as_bytes(0), without_alt.image.as_bytes(0));

        let huge = fell_render::WebMail::prepare(
            r#"<p>River news</p><img src="https://cdn.example.test/huge"
            width="600" height="200000" style="display:block;min-height:200000px !important">"#,
        );
        let picture = estimate_covers_snapshot("oversized image with author minimum", &huge, 440);
        let height = picture.display_height(440.);
        let estimate = huge.estimated_height(440.);
        assert!(
            (680. ..740.).contains(&height) && (0. ..=32.).contains(&(estimate - height)),
            "snapshot: {height}, estimate: {estimate}",
        );

        let calibration = [
            ("inline-styled ESP table", 640, String::from(
            r#"<style>.masthead {display:flex;gap:12px}</style>
            <table role="presentation" width="100%" cellspacing="0" style="background:#f3f0e8;color:#263950">
            <tr><td style="padding:20px 22px 16px;font:14px sans-serif">
            <div class="masthead"><b>THE LAKESIDE DISPATCH</b><span>No. 42</span></div>
            <h1 style="margin:12px 0 8px;font:30px Georgia">The week the river slowed</h1>
            <p style="margin:0;font:16px Georgia">For three days the river barely moved. The ferry ran on time anyway.</p></td></tr>
            <tr><td style="padding:0 22px 20px">
            <img src="https://cdn.example.test/river" width="540" height="169" style="display:block">
            <table role="presentation" width="100%"><tr>
            <td style="padding-top:8px"><img src="https://cdn.example.test/pier" width="156" height="64"></td>
            <td style="padding-top:8px"><img src="https://cdn.example.test/library" width="156" height="64"></td>
            </tr></table></td></tr></table>"#,
            )),
            ("mobile reveal", 360, String::from(concat!(
                "<style>@media (max-width:600px) { .mobile { display:block !important; ",
                "visibility:visible !important; font-size:16px !important; ",
                "max-height:none !important; overflow:visible !important; background:#7a163f; } ",
                ".col{display:block!important;width:100%!important} } ",
                ".col{display:inline-block;width:48%;height:65px;background:#3f167a}</style>",
                r#"<div class="mobile" style="display:none;visibility:hidden;font-size:0;max-height:0;overflow:hidden">"#,
                "Mobile dispatch<br>Edition 42</div>",
                r#"<div class="col"></div><div class="col"></div>"#,
            ))),
            ("spacer cells and body padding", 440, String::from(concat!(
                r#"<style media="print">.show {display:none !important}</style>"#,
                r#"<style media="screen">.show {display:block !important;background:#7a163f}</style>"#,
                r#"<body style="padding-block:8px 12px"><div hidden class="show">Visible in web view</div>"#,
                r#"<table><tr height="32"><td height="24" style="font-size:0"></td></tr></table>"#,
                r#"<div style="min-height:86px;border-block-start:3px solid;border-block-end:5px solid;"#,
                r#"padding-block:4px 8px;margin-block:7px 9px;background:#3f167a">Spacer</div></body>"#,
            ))),
            ("hero and padded sections", 440, format!(
                r#"<style>
                  div.hero#lead {{height:280px;background:#7a163f}}
                  td.section {{padding:2em 20px;text-align:center}}
                  section.picture {{padding-top:50%;background:#eeede1}}
                </style>
                <div class="hero" id="lead">Along the river</div>
                <section class="picture">The park in autumn</section>
                <table width="100%" role="presentation" cellspacing="0">{}</table>"#,
                r#"<tr><td class="section" style="background:#eeede1">This week by the lake</td></tr>"#.repeat(4),
            )),
            ("column flex masthead", 440, String::from(concat!(
                r#"<div style="display:flex;flex-direction:column;gap:16px;row-gap:18px;padding:12px;background:#eeede1">"#,
                r#"<div style="height:75px">The Lakeside Dispatch</div>"#,
                r#"<div style="height:75px">Issue 42</div>"#,
                r#"<div style="height:110px;border-block:6px solid">The river in autumn</div></div>"#,
            ))),
            ("desktop and mobile pair", 440, String::from(concat!(
                r#"<style>.mobile {display:none} .desktop {height:320px;background:#3f167a}
                @media screen and (max-width:600px) {.desktop {display:none} .mobile {display:block;height:234px;background:#7a163f}}
                @media all and (min-width:601px) {.mobile {display:none}}</style>"#,
                r#"<div class="desktop">Desktop edition</div><div class="mobile">Mobile edition</div>"#,
            ))),
            ("hover and compact paragraphs", 440, format!(
                r#"<style>p {{margin:0}} a:hover {{display:none}} img {{border:0}}</style>{}"#,
                r#"<p style="text-align:left;font-family:serif;font-weight:normal"><a href="https://example.test">Around town</a> this week.</p>"#.repeat(8),
            )),
            ("retail", 680, include_str!("../../../fell-render/fixtures/corpus/esp-marketing.html").into()),
            ("ordinary newsletter", 680, include_str!("../../../fell-render/fixtures/web-newsletter.html").into()),
            ("newsletter with grouped breakpoints", 499, include_str!("../../../fell-render/fixtures/web-responsive-newsletter.html").into()),
            ("white article", 440, include_str!("../../../fell-render/fixtures/web-white-article.html").into()),
            ("long article", 440, format!(
                r#"<article><h1 style="margin:0 0 12px">A walk along the lake</h1>{}</article>"#,
                "<p>On Saturday the first ferry left the harbor just after sunrise. The new footpath now follows the water from the boat landing to the old railway bridge.</p>".repeat(18),
            )),
            ("fixed-width article", 640, include_str!("../../../fell-render/fixtures/web-fixed-article.html").into()),
            ("SendGrid", 640, include_str!("../../../fell-render/fixtures/web-sendgrid.html").into()),
            ("nested fixed cells", 680, include_str!("../../../fell-render/fixtures/web-nested-fixed.html").into()),
            ("oversubscribed fixed cells", 700, include_str!("../../../fell-render/fixtures/web-nested-fixed.html")
                .replace("padding:18px 10px 22px", "padding:18px 30px 22px")) ,
            ("oversized attribute width", 493, include_str!("../../../fell-render/fixtures/web-oversized-width.html").into()),
            ("oversized pixel minimum", 493, include_str!("../../../fell-render/fixtures/web-oversized-width.html")
                .replace("width=\"100000\"", "").replace("style=\"background:#e8eeef", "style=\"min-width:100000px;background:#e8eeef")),
            ("oversized percentage minimum", 493, include_str!("../../../fell-render/fixtures/web-oversized-width.html")
                .replace("width=\"100000\"", "").replace("style=\"background:#e8eeef", "style=\"min-width:100000%;background:#e8eeef")),
            ("ESP grouped reset", 640, String::from(concat!(
                "<style>body, table, td { margin:0; padding:0 } p, h1, td { margin:0 } ",
                ".card, .card:hover { height:400px } .card:hover { display:none }</style>",
                r#"<table width="600" cellspacing="0" style="background:#e7e2d8"><tr><td class="card">"#,
                "<h1>Northwind Notes</h1><p>The week the river slowed</p></td></tr></table>",
            ))),
            ("mobile reveal with padded columns", 432, String::from(concat!(
                "<style>.column { display:inline-block; width:47%; height:65px; background:#dcece5; ",
                "vertical-align:top; box-sizing:border-box; padding:8px } .mobile { display:none } ",
                "@media (max-width:600px) { .column { display:block; width:100% } ",
                ".mobile { display:block!important; max-height:none!important; overflow:visible!important; ",
                "font-size:16px!important; background:#f3e3ab; padding:8px } }</style>",
                r#"<article style="background:#f2ecdd;color:#243e43;padding:24px">"#,
                r#"<h1 style="font:30px Georgia;margin:0 0 12px">The short crossing</h1>"#,
                r#"<div class="mobile" style="display:none;max-height:0;overflow:hidden;font-size:0">"#,
                "On this screen: the next ferry leaves from the east pier.</div>",
                r#"<p style="margin:14px 0">The ferry runs on the hour from sunrise.</p>"#,
                r#"<div class="column">East pier<br>From 7:00</div>"#,
                r#"<div class="column">West pier<br>From 7:30</div></article>"#,
            ))),
        ];
        // Also check the production metrics on machines with the stock fonts.
        // The bundled font keeps the default CI measurements reproducible.
        let system_fonts = std::env::var_os("FELL_CALIBRATION_SYSTEM_FONTS").is_some();
        let mut outliers = Vec::new();
        for (label, width, html) in calibration {
            let mail = if system_fonts {
                fell_render::WebMail::prepare(&html)
            } else {
                fell_render::WebMail::calibration(&html)
            };
            let extra_widths: &[i32] = match label {
                "inline-styled ESP table" => &[960],
                "desktop and mobile pair" => &[680],
                "mobile reveal" => &[432, 490, 680],
                "mobile reveal with padded columns" => &[490, 680],
                "retail" => &[708, 960],
                "newsletter with grouped breakpoints" => &[500],
                "fixed-width article" | "SendGrid" => &[708, 960],
                "nested fixed cells" | "oversubscribed fixed cells" => &[960],
                "oversized attribute width" => &[530, 960],
                _ => &[],
            };
            for (scheme, background) in [("light", 0xffffff), ("dark", 0x24283b)] {
                let (_, background) = mail.appearance(scheme, background);
                for width in std::iter::once(width).chain(extra_widths.iter().copied()) {
                    mail.prepare_width(width);
                    let picture = futures::executor::block_on(render(WebRequest {
                        html: if system_fonts {
                            mail.page(scheme, |_| None)
                        } else {
                            mail.calibration_page(scheme)
                        },
                        width,
                        background: Some(background),
                        output: WebOutput::FITTED,
                    }))
                    .unwrap()
                    .unwrap_or_else(|| panic!("WebKit painted {label}"));
                    let estimate = mail.estimated_height(width as f32);
                    let painted = picture.display_height(width as f32);
                    if label.starts_with("oversized") {
                        assert_eq!(picture.css_width, width as f32, "{label}");
                        assert!(picture.width >= picture.css_width, "{label}");
                    }
                    if label == "newsletter with grouped breakpoints" {
                        assert_eq!(
                            contains_display_color(&picture, [0x47, 0x87, 0x7f]),
                            width == 500
                        );
                    }
                    if matches!(label, "nested fixed cells" | "oversubscribed fixed cells") {
                        assert_eq!(picture.css_width, width as f32, "{label}");
                        assert!(picture.width >= picture.css_width, "{label}");
                    }
                    let delta = estimate - painted;
                    eprintln!(
                        "calibration | {label} | {scheme} | {width} | {estimate:.1} | {painted:.1} | {delta:+.1} | {:?} × {:?}",
                        picture.width, picture.height
                    );
                    if !(0. ..=25.).contains(&delta) {
                        outliers.push((label, scheme, width, delta));
                    }
                    if matches!(label, "mobile reveal" | "desktop and mobile pair") {
                        assert_eq!(
                            contains_display_color(&picture, [0x7a, 0x16, 0x3f]),
                            width < 600
                        );
                        assert_eq!(
                            contains_display_color(&picture, [0x3f, 0x16, 0x7a]),
                            label == "mobile reveal" || width > 600
                        );
                    }
                }
            }
        }
        assert!(
            outliers.is_empty(),
            "outside the 0–25px allowance: {outliers:?}"
        );

        let dark_mail = |html, width| {
            let mail = fell_render::WebMail::prepare(html);
            let (scheme, background) = mail.appearance("dark", 0x24283b);
            let picture = futures::executor::block_on(render(WebRequest {
                html: mail.page_with_style(
                    scheme,
                    Some(&fell_render::WebTextStyle {
                        family: Some("Inter".into()),
                        size: 15.,
                        foreground: 0xa9b1d6,
                        link: 0x7aa2f7,
                        border: 0x414868,
                        inset: true,
                    }),
                    |_| None,
                ),
                width,
                background: mail.has_author_colors().then_some(background),
                output: WebOutput::FITTED,
            }))
            .unwrap()
            .expect("WebKit painted mail in dark mode");
            let estimate = mail.estimated_height(width as f32);
            let height = picture.display_height(width as f32);
            assert!(estimate >= height, "{estimate}px < {height}px for {html}");
            picture
        };
        let paper = dark_mail(
            concat!(
                r##"<table width="600" bgcolor="#ffffff"><tr><td style="font:bold 24px/31px sans-serif">"##,
                r#"<div>News from the harbor</div><div style="color:#555">The ferry is open</div>"#,
                r#"<div style="background:#e7e2d8"><a href="https://example.test">Timetable</a></div></td></tr></table>"#,
            ),
            640,
        );
        let plain = dark_mail(
            "<p>Bring the tide chart.</p><p>Meet at the harbor office.</p>",
            440,
        );
        let spaced = dark_mail(
            include_str!("../../../fell-render/fixtures/web-newline-spacers.html"),
            440,
        );
        assert_eq!(plain.height, spaced.height);
        for (text, background) in [
            ([0, 0, 0], [255; 3]),
            ([0x55; 3], [255; 3]),
            ([0, 0, 0xee], [0xe7, 0xe2, 0xd8]),
        ] {
            assert!(
                contains_display_color(&paper, text),
                "missing text color {text:?}"
            );
            assert!(contains_display_color(&paper, background));
            let rgb = |[r, g, b]: [u8; 3]| u32::from_be_bytes([0, r, g, b]);
            assert!(crate::theme::contrast(rgb(text), rgb(background)) >= 4.5);
        }
        let personal = dark_mail(
            "<div><a href='https://example.test/'>Booked.</a> The hall opens at noon.</div>",
            440,
        );
        assert!(personal.last_row_color.is_none());
        assert_eq!(personal.links.len(), 1);
        assert_eq!(personal.links[0].label, "Booked.");
        assert_eq!(personal.links[0].href, "https://example.test/");
        let [rect] = personal.links[0].rects.as_slice() else {
            panic!("expected one rectangle");
        };
        let [x, y, w, h] = css_rect(&personal, *rect);
        assert_eq!(x, 14.);
        assert!(y >= 12. && w > 0. && h > 0.);
        let pixels = personal.image.as_bytes(0).unwrap().as_chunks::<4>().0;
        let width = personal.width as usize;
        let scale = personal.width / personal.css_width;
        let top_inset = (12. * scale).floor() as usize;
        let left_inset = (14. * scale).floor() as usize;
        let surface = [0, 0, 0, 0];
        assert!(
            pixels[..top_inset * width]
                .iter()
                .all(|pixel| *pixel == surface)
        );
        assert!(
            pixels
                .chunks_exact(width)
                .all(|row| row[..left_inset].iter().all(|pixel| *pixel == surface))
        );

        check_colorless_rules();
        check_colorless_links();
        check_author_colored_links();
        check_link_probe_budget();

        let hero = fell_render::WebMail::prepare(
            r#"<div style="height:1000px;background:#7a163f">A tall hero</div>"#,
        );
        let picture = estimate_covers_snapshot("solid hero", &hero, 440);
        assert_eq!(picture.display_height(440.), 1024.);
        assert!(!picture.clipped);

        let tall = fell_render::WebMail::prepare(
            r#"<div style="height:200000px"><span style="background:#7a163f">Tall page</span></div>
               <div style="background:#3f167a">Offscreen</div>"#,
        );
        let picture = estimate_covers_snapshot("clipped page with a uniform tail", &tall, 440);
        assert!(picture.clipped);
        assert!(picture.document_height >= 200_000.);
        assert_eq!(picture.last_row_color, Some(0xffffff));
        assert_eq!(picture.display_height(440.), SNAPSHOT_HEIGHT_LIMIT as f32);
        assert!(contains_display_color(&picture, [0x7a, 0x16, 0x3f]));
        assert!(!contains_display_color(&picture, [0x3f, 0x16, 0x7a]));

        let mut png = std::io::Cursor::new(Vec::new());
        let image = image::RgbImage::from_fn(1024, 768, |x, _| {
            image::Rgb(if x < 512 {
                [0xd1, 0x63, 0x26]
            } else {
                [0x25, 0x79, 0x9d]
            })
        });
        image.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = base64::engine::general_purpose::STANDARD.encode(png.get_ref());
        let images = fell_render::WebMail::prepare(&format!(
            r#"<p style="background:#7a163f">Local image below</p>
            <img src="data:image/png;base64,AAAA" width="160" height="26" alt="Damaged image" style="display:block">
            <img loading="lazy" src="data:image/png;base64,{png}" width="320" height="240">"#,
        ));
        let picture = estimate_covers_snapshot("broken image beside a decoded image", &images, 360);
        assert!(contains_display_color(&picture, [0x7a, 0x16, 0x3f]));
        assert!(contains_display_color(&picture, [0xd1, 0x63, 0x26]));
        assert!(contains_display_color(&picture, [0x25, 0x79, 0x9d]));

        let padded = |padding| {
            let mail = fell_render::WebMail::prepare(&format!(
                r#"<body style="padding-bottom:{padding}px"><div style="height:96px">Padding probe</div></body>"#,
            ));
            estimate_covers_snapshot("body padding", &mail, 360).display_height(360.)
        };
        let default = padded(0);
        assert_eq!(padded(24) - default, 24.);
        assert_eq!(padded(400) - default, 400.);

        let blank = futures::executor::block_on(render(WebRequest {
            html: "<!doctype html><style>body { height: 240px; }</style>".into(),
            width: 360,
            background: Some(0xffffff),
            output: WebOutput::FITTED,
        }));
        assert!(
            blank.unwrap().is_none(),
            "a uniform capture is a failed snapshot"
        );
    }

    fn colorless_snapshot(html: String, width: i32) -> Snapshot {
        futures::executor::block_on(render(WebRequest {
            html,
            width,
            background: None,
            output: WebOutput::FITTED,
        }))
        .unwrap()
        .expect("the colourless page produced a snapshot")
    }

    fn check_colorless_rules() {
        let mail =
            fell_render::WebMail::prepare("<div>Harbour schedule</div><hr><div>Saturday</div>");
        for (scheme, border) in [("dark", 0x414868_u32), ("light", 0xbcc0cc_u32)] {
            let style = fell_render::WebTextStyle {
                family: None,
                size: 15.,
                foreground: 0xa9b1d6,
                link: 0x7aa2f7,
                border,
                inset: false,
            };
            let picture =
                colorless_snapshot(mail.page_with_style(scheme, Some(&style), |_| None), 432);
            let [_, r, g, b] = border.to_be_bytes();
            assert!(contains_display_color(&picture, [r, g, b]), "{scheme}");
        }
    }

    fn check_colorless_links() {
        let mail = fell_render::WebMail::prepare(concat!(
            "<style>:root { --fell-snapshot-links: 0 !important; }</style>",
            "<div style='position:relative;z-index:0'>",
            "<a href='https://example.test/invisible' style='opacity:0;position:absolute;inset:0'>Open</a>",
            "<p>See you Thursday.</p></div>",
            "<div style='opacity:0'><a href='https://example.test/ancestor'>Transparent ancestor</a></div>",
            "<a href='https://example.test/descendant'><span style='opacity:0'>Transparent label</span></a>",
            "<div style='position:relative;height:26px'><a href='https://example.test/no-ink' style='position:absolute;inset:0;color:transparent'>No ink</a></div>",
            "<a href='https://example.test/no-fill' style='-webkit-text-fill-color:transparent'>No fill</a>",
            "<a href='https://example.test/shadow' style='color:transparent;text-shadow:0 0 2px #444'>Shadow only</a>",
            "<a href='https://example.test/hidden' style='visibility:hidden'>Hidden link</a>",
            "<div style='position:relative'><a href='https://example.test/covered'>Covered link</a>",
            "<span style='position:absolute;inset:0;z-index:1'>See you Thursday.</span></div>",
            "<p><a href='https://example.test/shown' data-fell-folded>Visible link</a></p>",
            "<a href='https://example.test/map'><img src='https://example.test/image' width='80' height='40' alt='Map'></a>",
            "<p><a href='https://example.test/map' style='visibility:hidden'>Duplicate</a></p>",
        ));
        assert!(!mail.has_author_colors());
        let style = fell_render::WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0x4c4f69,
            link: 0x335500,
            border: 0x414868,
            inset: true,
        };
        let picture =
            colorless_snapshot(mail.page_with_style("light", Some(&style), |_| None), 440);
        let targets: Vec<_> = picture
            .links
            .iter()
            .map(|link| link.href.as_str())
            .collect();
        assert_eq!(
            targets,
            ["https://example.test/shown", "https://example.test/map"]
        );
        let [rect] = picture.links[1].rects.as_slice() else {
            panic!("image rectangle")
        };
        let [_, _, width, height] = css_rect(&picture, *rect);
        assert_eq!((width, height), (80., 40.));
        assert_eq!(picture.links[1].label, "Map");
        assert_eq!(
            fell_render::StyledDocument::blocks_text(&picture.fallback_links),
            "Open\nTransparent ancestor\nTransparent label\nNo ink\nNo fill\nShadow only\nHidden link\nCovered link"
        );
        let destinations: Vec<_> = picture
            .fallback_links
            .iter()
            .map(|block| {
                let fell_render::Block::Paragraph { inlines } = block else {
                    panic!("link row")
                };
                let [fell_render::Inline::Link { href, .. }] = inlines.as_slice() else {
                    panic!("link")
                };
                href.rsplit_once('/').unwrap().1
            })
            .collect();
        assert_eq!(
            destinations,
            [
                "invisible",
                "ancestor",
                "descendant",
                "no-ink",
                "no-fill",
                "shadow",
                "hidden",
                "covered"
            ]
        );

        // Image link rectangles follow the positioned boxes to their edges.
        // Text link rectangles leave the font's line-height leading outside.
        let tall = fell_render::WebMail::prepare(concat!(
            "<div style='height:20000px'>First line</div>",
            "<h2 style='position:absolute;top:8160px;left:210px;margin:0'>Continue here</h2>",
            "<a href='https://example.test/fixed' style='position:fixed;bottom:28px'>",
            "<img src='cid:fixed' alt='Fixed link' style='display:block;width:72px;height:18px'></a>",
            "<a href='https://example.test/vh' style='position:absolute;top:50vh'>",
            "<img src='cid:vh' alt='Viewport link' style='display:block;width:72px;height:18px'></a>",
            "<a href='https://example.test/below'>Below the capture</a>",
        ));
        let picture = colorless_snapshot(tall.page("light", |_| None), 440);
        assert!(picture.clipped);
        assert_eq!(picture.resume_heading.as_deref(), Some("Continue here"));
        assert_eq!(picture.links.len(), 2);
        let height = picture.display_height(440.);
        assert_eq!(height, SNAPSHOT_HEIGHT_LIMIT as f32);
        let fixed = css_rect(&picture, picture.links[0].rects[0]);
        assert!(
            (fixed[1] + fixed[3] - (height - 28.)).abs() <= 2.,
            "{fixed:?} in {height}px capture"
        );
        let vh = css_rect(&picture, picture.links[1].rects[0]);
        assert!(
            (vh[1] - height * 0.5).abs() <= 2.,
            "{vh:?} in {height}px capture"
        );
        assert_eq!(
            fell_render::StyledDocument::blocks_text(&picture.fallback_links),
            "Below the capture"
        );

        let gutter = colorless_snapshot(
            concat!(
                "<!doctype html><style>",
                "html { overflow-y:scroll; }",
                "html::-webkit-scrollbar { display:block !important; width:24px; }",
                "body { margin:0; }",
                "a { position:absolute; right:0; top:10px; }",
                "</style><div style='height:200px'>Scrollbar probe</div>",
                "<a href='https://example.test/right'>Right edge</a>",
            )
            .into(),
            440,
        );
        let [x, _, w, _] = css_rect(&gutter, gutter.links[0].rects[0]);
        assert!(
            (x + w - 416.).abs() <= 0.5,
            "the scrollbar takes 24px of client width, link ends at {}",
            x + w
        );
    }

    fn check_author_colored_links() {
        let mail = fell_render::WebMail::prepare(concat!(
            "<body style='margin:0;background:#f0ece2'>",
            "<table width='720' cellspacing='0' cellpadding='0' style='background:#7a163f;color:white'>",
            "<tr><td width='550'><a href='https://example.test/left' style='color:white'>Read more</a></td>",
            "<td><a href='https://example.test/right' style='color:white'>Read more</a></td></tr></table>",
            "<a href='https://example.test/right' hidden>Already on the page</a>",
            "<a href='https://example.test/hidden' style='opacity:0'>Preferences</a>",
            "</body>",
        ));
        assert!(mail.has_author_colors());
        let picture = futures::executor::block_on(render(WebRequest {
            html: mail.page("light", |_| None),
            width: 500,
            background: Some(0xffffff),
            output: WebOutput {
                wide: true,
                scale: 2.,
            },
        }))
        .unwrap()
        .expect("author-coloured mail produced a snapshot");
        assert_eq!(picture.css_width, 748.);
        assert!(picture.width >= picture.css_width);
        let bytes = picture.image.as_bytes(0).unwrap();
        let stride = picture.width as usize * 4;
        // Both synthetic gutters continue the author's #f0ece2 paper.
        let paper = [0xe2, 0xec, 0xf0, 0xff];
        assert_eq!(&bytes[..4], &paper);
        assert_eq!(&bytes[stride - 4..stride], &paper);
        let anchors: Vec<_> = picture
            .links
            .iter()
            .map(|link| link.href.as_str())
            .collect();
        assert_eq!(
            anchors,
            ["https://example.test/left", "https://example.test/right"]
        );
        assert!((css_rect(&picture, picture.links[0].rects[0])[0] - 14.).abs() <= 1.);
        assert!((css_rect(&picture, picture.links[1].rects[0])[0] - 564.).abs() <= 1.);
        assert_eq!(
            fell_render::StyledDocument::blocks_text(&picture.fallback_links),
            "Preferences"
        );
    }

    fn check_link_probe_budget() {
        use std::fmt::Write;

        let mut html =
            "<p><a href='https://example.test/visible'>Visible</a></p><div hidden>".to_string();
        html.push_str(&"<a href='https://example.test/visible'>Duplicate</a>".repeat(440));
        for index in 0..71 {
            write!(
                html,
                "<a href='https://example.test/{index}'>Fallback {index}</a>"
            )
            .unwrap();
        }
        html.push_str("</div><a href='https://example.test/late'>Past the anchor limit</a>");
        let mail = fell_render::WebMail::prepare(&html);
        let picture = colorless_snapshot(mail.page("light", |_| None), 440);
        assert_eq!(picture.links.len(), 1);
        assert_eq!(picture.links[0].href, "https://example.test/visible");
        assert_eq!(picture.fallback_links.len(), MAX_FALLBACK_LINKS);
        assert_eq!(
            fell_render::StyledDocument::blocks_text(&picture.fallback_links),
            (0..MAX_FALLBACK_LINKS)
                .map(|index| format!("Fallback {index}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }

    fn check_gmail_reply() {
        let reply = include_str!("../../../fell-render/fixtures/web-gmail-reply.html");
        let body = crate::mail_body::prepare_html(
            reply,
            &[("Subject".into(), "Re: Pier lanterns".into())],
        );
        assert!(!body.web.has_author_colors());
        assert!(body.web.mapped_history());
        assert_eq!(body.folded.sections.len(), 2);
        assert_eq!(
            body.folded.sections[1].fold,
            Some(fell_render::Fold::SignatureAndQuote)
        );
        for (scheme, fg, accent) in [("dark", 0xa9b1d6, 0x7aa2f7), ("light", 0x4c4f69, 0x1758ad)] {
            for width in [432, 530] {
                let style = fell_render::WebTextStyle {
                    family: Some("Inter".into()),
                    size: 15.,
                    foreground: fg,
                    link: accent,
                    border: 0x414868,
                    inset: false,
                };
                let closed = colorless_snapshot(
                    body.web.page_with_style(scheme, Some(&style), |_| None),
                    width,
                );
                assert!(closed.links.is_empty() && closed.fallback_links.is_empty());
                let [(simple_fold_y, simple_height), (web_fold_y, web_height)] =
                    crate::view::gmail_reply_geometry(&body, &closed, width as f32);
                let estimate = body
                    .web
                    .estimated_height_with_style(width as f32, Some(&style));
                assert_eq!(estimate, Some(simple_fold_y), "{scheme}, {width}px");
                assert_eq!(web_fold_y, simple_fold_y, "{scheme}, {width}px");
                assert_eq!(web_height, simple_height, "{scheme}, {width}px");
            }
        }

        let before_quote = concat!(
            "<div>Thursday works for me.</div>",
            "<div><a href='https://harbor.test/map'><img src='cid:pier-map' width='80' height='40'></a></div>",
            "<div><br></div>",
            "<div class='gmail_quote'><div>On Monday, Jo wrote:</div>",
            "<blockquote><p>Could you share the pier map?</p></blockquote></div>",
        );
        let body = crate::mail_body::prepare_html(
            before_quote,
            &[("Subject".into(), "Re: Pier map".into())],
        );
        assert!(body.web.mapped_history());
        let style = fell_render::WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0x4c4f69,
            link: 0x1758ad,
            border: 0x414868,
            inset: false,
        };
        let closed = colorless_snapshot(
            body.web.page_with_style("light", Some(&style), |_| None),
            440,
        );
        assert_eq!(closed.links.len(), 1);
        assert_eq!(closed.links[0].href, "https://harbor.test/map");
        let [rect] = closed.links[0].rects.as_slice() else {
            panic!("expected the CID image's link rectangle");
        };
        let [_, _, width, height] = css_rect(&closed, *rect);
        assert_eq!((width, height), (80., 40.));
        assert!(closed.fallback_links.is_empty());

        let remote_before_quote = concat!(
            "<div>Thursday works for me.</div><div><br></div>",
            "<div><img src='https://harbor.test/map.png' alt='Map of the pier'></div><div><br></div>",
            "<div>Meet you by the pier.</div><div><br></div>",
            "<div class='gmail_quote'><div>On Monday, Jo wrote:</div>",
            "<blockquote><p>Could you share the pier map?</p></blockquote></div>",
        );
        let body = crate::mail_body::prepare_html(
            remote_before_quote,
            &[("Subject".into(), "Re: Pier map".into())],
        );
        assert!(body.web.mapped_history());
        for width in [432, 530] {
            let web = colorless_snapshot(
                body.web.page_with_style("light", Some(&style), |_| None),
                width,
            );
            let [(simple_y, _), (web_y, _)] =
                crate::view::gmail_reply_geometry(&body, &web, width as f32);
            assert!(
                (simple_y - web_y).abs() <= 1.,
                "{width}px card holds the same text after the blocked image: {simple_y} native vs {web_y} web"
            );
            let estimate = body
                .web
                .estimated_height_with_style(width as f32, Some(&style));
            assert_eq!(
                estimate,
                Some(simple_y),
                "{width}px card reserves the caption height"
            );
        }
    }

    fn check_thunderbird_paragraphs() {
        let paragraphs =
            include_str!("../../../fell-render/fixtures/web-thunderbird-paragraphs.html");
        let separated_divs = paragraphs
            .replace("<p>", "<div>")
            .replace("</p>\n<div>", "</div><div><br></div><div>")
            .replace("</p>", "</div>");
        let line_tops = |picture: &Snapshot| {
            let pixels = picture.image.as_bytes(0).unwrap().as_chunks::<4>().0;
            let mut last_ink = false;
            pixels
                .chunks_exact(picture.width as usize)
                .enumerate()
                .filter_map(|(y, row)| {
                    let ink = row.iter().any(|pixel| pixel[3] != 0);
                    let starts_line = ink && !last_ink;
                    last_ink = ink;
                    starts_line.then_some(y)
                })
                .collect::<Vec<_>>()
        };
        for (scheme, foreground) in [("dark", 0xa9b1d6), ("light", 0x4c4f69)] {
            let style = fell_render::WebTextStyle {
                family: Some("Inter".into()),
                size: 15.,
                foreground,
                link: foreground,
                border: 0x414868,
                inset: false,
            };
            let page = |html| {
                fell_render::WebMail::prepare(html).page_with_style(scheme, Some(&style), |_| None)
            };
            for width in [432, 530] {
                let paragraphs = colorless_snapshot(page(paragraphs), width);
                let separated_divs = colorless_snapshot(page(&separated_divs), width);
                let lines = line_tops(&paragraphs);
                assert_eq!(lines.len(), 3, "{scheme}, {width}px: {lines:?}");
                assert_eq!(lines, line_tops(&separated_divs), "{scheme}, {width}px");
                assert_eq!(
                    paragraphs.height, separated_divs.height,
                    "{scheme}, {width}px"
                );
            }
        }
    }

    fn check_colorless_reader_rhythm() {
        let html = concat!(
            "<p>Bring the tide chart.</p><ul><li>Check the gate</li><li>Test the lantern</li></ul>",
            "<p>Meet at the harbor office.</p>",
            "<div class='gmail_quote'><div>On Monday, Jo wrote:</div>",
            "<blockquote><p>Could you share the pier map?</p></blockquote></div>",
        );
        let spaced = html.replace("</ul><p>", "</ul><p><br><br></p><p><em>&nbsp;</em></p><p>");
        let style = fell_render::WebTextStyle {
            family: Some("Inter".into()),
            size: 15.,
            foreground: 0x4c4f69,
            link: 0x1758ad,
            border: 0x414868,
            inset: false,
        };
        let snapshot = |source| {
            let body = crate::mail_body::prepare_html(
                source,
                &[("Subject".into(), "Re: Pier map".into())],
            );
            assert!(body.web.mapped_history());
            let shot = colorless_snapshot(
                body.web.page_with_style("light", Some(&style), |_| None),
                432,
            );
            let [native, web] = crate::view::gmail_reply_geometry(&body, &shot, 432.);
            assert_same_geometry(native, web, "");
            shot.height
        };
        assert_eq!(snapshot(html), snapshot(&spaced));
        let [plain, spaced] = [
            "<p>Bring the tide chart.</p><p>Meet at the harbor office.</p>",
            include_str!("../../../fell-render/fixtures/web-newline-spacers.html"),
        ]
        .map(|source| {
            let mail = fell_render::WebMail::prepare(source);
            colorless_snapshot(mail.page_with_style("light", Some(&style), |_| None), 432)
        });
        assert_eq!(plain.height, spaced.height);
    }

    fn check_gmail_list_rhythm() {
        let html = include_str!("../../../fell-render/fixtures/web-gmail-list.html");
        let prepare = |html| {
            crate::mail_body::prepare_html(html, &[("Subject".into(), "Re: Pier map".into())])
        };
        let body = prepare(html);
        assert!(body.web.mapped_history());
        let style = fell_render::WebTextStyle {
            // GPUI's test shaper advances ASCII by 0.6 em. Use a WebKit face
            // with comparable advances so the two can test where lines wrap.
            family: Some("DejaVu Sans Mono".into()),
            size: 15.,
            foreground: 0x4c4f69,
            link: 0x1758ad,
            border: 0x414868,
            inset: false,
        };
        let line_height = fell_render::ReaderText::Body.line_height(style.size);
        let intro_to_list = line_height + fell_render::reader_paragraph_gap(style.size);
        for (available, width, wrapped_lines) in [(600., 600, 4), (430., 430, 5)] {
            let shot = colorless_snapshot(
                body.web.page_with_style("light", Some(&style), |_| None),
                width,
            );
            let [intro, item, route] = shot.links.as_ref() else {
                panic!("expected the intro, list item and route links");
            };
            let [intro_x, intro_y, ..] = css_rect(&shot, intro.rects[0]);
            let [item_x, item_y, ..] = css_rect(&shot, item.rects[0]);
            assert_eq!(item_y - intro_y, intro_to_list);
            assert_eq!(item_x - intro_x, 24.);
            assert_eq!(route.rects.len(), wrapped_lines, "{width}px");
            let [native, web] = crate::view::gmail_reply_geometry(&body, &shot, available);
            assert_same_geometry(native, web, &format!("{width}px"));
        }

        let ordered = html.replace("<ul>", "<ol>").replace("</ul>", "</ol>");
        let numbered = ordered.replace("<ol>", "<ol start='100'>");
        let inline =
            numbered
                .replacen("<div><a", "<a", 1)
                .replacen("Saturday.</div>", "Saturday.", 1);
        let gmail_font = numbered.replacen(
            "<div><a",
            "<div class='gmail_default' style='font-family:inherit'><a",
            1,
        );
        let spacer = html.replace("<ul>", "<div><br></div><ul>");
        let reset = format!("<style>* {{ margin: 0 }}</style>{html}");
        let authored =
            format!("<style>ul {{ padding-inline-start: 52px; margin-top: 12px }}</style>{html}");
        for (source, indent, gap) in [
            (&ordered, 24., intro_to_list),
            (&spacer, 24., intro_to_list),
            (&reset, 24., line_height),
            (&authored, 52., line_height + 12.),
        ] {
            let body = prepare(source);
            let shot = colorless_snapshot(
                body.web.page_with_style("light", Some(&style), |_| None),
                600,
            );
            let [intro_x, intro_y, ..] = css_rect(&shot, shot.links[0].rects[0]);
            let [item_x, item_y, ..] = css_rect(&shot, shot.links[1].rects[0]);
            assert!((item_x - intro_x - indent).abs() <= 1.);
            assert_eq!(item_y - intro_y, gap);
        }
        for width in [430, 600] {
            for source in [&numbered, &inline, &gmail_font] {
                let body = prepare(source);
                assert!(body.web.mapped_history());
                let shot = colorless_snapshot(
                    body.web.page_with_style("light", Some(&style), |_| None),
                    width,
                );
                let [intro_x, intro_y, ..] = css_rect(&shot, shot.links[0].rects[0]);
                let [item_x, item_y, ..] = css_rect(&shot, shot.links[1].rects[0]);
                assert!((42. ..=43.).contains(&(item_x - intro_x)));
                assert_eq!(item_y - intro_y, intro_to_list);
                let [native, web] = crate::view::gmail_reply_geometry(&body, &shot, width as f32);
                assert_same_geometry(native, web, &format!("{width}px"));
            }
        }
        let nested = concat!(
            "<div>Meet at the pier.</div><ul>",
            "<li><a href='https://harbor.test/gate'>Check the gate</a>",
            "<ol><li><a href='https://harbor.test/key'>Bring the key</a></li>",
            "<li>Unlock the gate</li><li>Leave it open</li></ol></li>",
            "<li>Bring a lantern</li></ul>",
            "<div class='gmail_quote'><div>On Monday, Jo wrote:</div>",
            "<blockquote><p>Could you share the pier map?</p></blockquote></div>",
        );
        let nested_paragraph = nested
            .replacen("<li><a", "<li><p><a", 1)
            .replace("Check the gate</a><ol>", "Check the gate</a></p><ol>");
        let with_trailing = |trailing| {
            nested.replace(
                "<li>Unlock the gate</li><li>Leave it open</li></ol></li>",
                &format!(
                    "<li><a href='https://harbor.test/unlock'>Leave it open</a></li></ol>{trailing}</li>"
                ),
            )
        };
        let trailing_text = with_trailing("Pass the key to Jo.");
        let trailing_paragraph =
            with_trailing("<p><a href='https://harbor.test/return'>Pass the key to Jo.</a></p>");
        for (source, trailing_link) in [
            (nested, false),
            (&nested_paragraph, false),
            (&trailing_text, false),
            (&trailing_paragraph, true),
        ] {
            let body = prepare(source);
            assert!(body.web.mapped_history());
            let shot = colorless_snapshot(
                body.web.page_with_style("light", Some(&style), |_| None),
                600,
            );
            let [item, subitem, rest @ ..] = shot.links.as_ref() else {
                panic!("expected links from the parent item and its nested list");
            };
            let [item_x, item_y, ..] = css_rect(&shot, item.rects[0]);
            let [subitem_x, subitem_y, ..] = css_rect(&shot, subitem.rects[0]);
            let item_pitch = line_height + fell_render::reader_list_gap(style.size);
            assert!(subitem_x > item_x);
            assert!((subitem_y - item_y - item_pitch).abs() <= 0.5);
            if trailing_link {
                let [last, after] = rest else {
                    panic!("expected links before and after the nested list ends");
                };
                let [last_x, last_y, ..] = css_rect(&shot, last.rects[0]);
                let [after_x, after_y, ..] = css_rect(&shot, after.rects[0]);
                assert!(after_x < last_x);
                assert!((after_y - last_y - item_pitch).abs() <= 0.5);
            }
            let [native, web] = crate::view::gmail_reply_geometry(&body, &shot, 600.);
            assert_same_geometry(native, web, "");
            assert_eq!(
                body.web.estimated_height_with_style(600., Some(&style)),
                Some(web.0)
            );
        }
        // An item that opens with its nested list, first in the list and
        // after another item. Native, WebKit and the estimate must agree.
        let leading = concat!(
            "<div><a href='https://harbor.test/pier'>Meet at the pier.</a></div><ul>",
            "<li><ol><li><a href='https://harbor.test/key'>Bring the key</a></li>",
            "<li>Unlock the gate</li></ol></li>",
            "<li><a href='https://harbor.test/lantern'>Bring a lantern</a></li>",
            "<li><ol><li><a href='https://harbor.test/map'>Fold the map</a></li></ol></li>",
            "</ul><div class='gmail_quote'><div>On Monday, Jo wrote:</div>",
            "<blockquote><p>Could you share the pier map?</p></blockquote></div>",
        );
        let body = prepare(leading);
        assert!(body.web.mapped_history());
        let shot = colorless_snapshot(
            body.web.page_with_style("light", Some(&style), |_| None),
            600,
        );
        let [intro, first, lantern, map] = shot.links.as_ref() else {
            panic!("expected the intro and three item links");
        };
        let top = |link: &WebLink| css_rect(&shot, link.rects[0])[1];
        let pitch = |above: &WebLink, below: &WebLink, expected: f32, context: &str| {
            let gap = top(below) - top(above);
            assert!(
                (gap - expected).abs() <= 0.5,
                "{context}: {gap}, expected {expected}"
            );
        };
        // The nested list shares its item's line under the marker. Above it
        // is the gap any item has: the paragraph gap after the intro, or one
        // list gap after the item before. The margins collapse, so nothing
        // adds a second gap.
        let list_gap = fell_render::reader_list_gap(style.size);
        pitch(intro, first, intro_to_list, "first item");
        pitch(lantern, map, line_height + list_gap, "later item");
        let [native, web] = crate::view::gmail_reply_geometry(&body, &shot, 600.);
        assert_same_geometry(native, web, "leading nested list");
        // WebKit snaps the snapshot to whole pixels; the estimate is exact.
        let estimate = body
            .web
            .estimated_height_with_style(600., Some(&style))
            .unwrap();
        assert!(
            (estimate - web.0).abs() <= 0.5,
            "estimate {estimate}, web {web:?}"
        );
        let big = fell_render::WebTextStyle { size: 22., ..style };
        let numbered = numbered.replace(
            "Bring a spare lantern and the paper tide chart.",
            "<a href='https://harbor.test/lantern'>Bring a spare lantern and the paper tide chart.</a>",
        );
        let body = prepare(&numbered);
        let shot = colorless_snapshot(body.web.page_with_style("light", Some(&big), |_| None), 600);
        let [text_x, ..] = css_rect(&shot, shot.links[1].rects[0]);
        assert!(
            (58. ..=60.).contains(&text_x),
            "large marker gutter {text_x}"
        );
        let literal = format!(
            "<style>ol {{ padding-inline-start: {text_x}px }}
                ol > li {{ position: relative; list-style: none }}
                ol > li::before {{ position: absolute; inset-inline-end: calc(100% + 6px);
                    top: 0; white-space: nowrap; font-variant-numeric: tabular-nums }}
                ol > li:first-child::before {{ content: '100.' }}
                ol > li:nth-child(2)::before {{ content: '101.' }}</style>{numbered}"
        );
        let literal = prepare(&literal);
        let reference = colorless_snapshot(
            literal.web.page_with_style("light", Some(&big), |_| None),
            600,
        );
        let marker = |picture: &Snapshot, link: usize| {
            let [x, y, ..] = css_rect(picture, picture.links[link].rects[0]);
            picture
                .image
                .as_bytes(0)
                .unwrap()
                .as_chunks::<4>()
                .0
                .chunks_exact(picture.width as usize)
                .skip(y as usize)
                .take(25)
                .flat_map(|row| row[..x as usize - 6].iter().map(|pixel| pixel[3]))
                .collect::<Vec<_>>()
        };
        for link in [1, 2] {
            let pixels = marker(&shot, link);
            assert!(pixels.iter().filter(|alpha| **alpha > 0).count() > 100);
            assert!(pixels == marker(&reference, link), "marker {}.", 99 + link);
        }
    }

    /// A wrapped heading in colourless mail keeps a pitch of 1.25 times
    /// its own size, so its lines never draw over each other.
    fn check_wrapping_heading_rhythm() {
        // The estimator is calibrated for the default reader face.
        let style = fell_render::WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0x4c4f69,
            link: 0x1758ad,
            border: 0x414868,
            inset: false,
        };
        let heading = "Saturday's harbour walk: the route, the tide times and what to bring";
        // The native reader's heading sizes, as `native.rs` paints them.
        for (tag, size) in [
            ("h1", fell_render::READER_HEADING_SIZES[0]),
            ("h2", fell_render::READER_HEADING_SIZES[1]),
        ] {
            // Prose above keeps the first line's glyph box clear of the page top.
            let html = format!(
                "<p>Plans for the weekend.</p>\
                 <{tag}><a href='https://harbor.test/walk'>{heading}</a></{tag}>\
                 <p><a href='https://harbor.test/pier'>Meet at the pier.</a></p>"
            );
            let mail = fell_render::WebMail::prepare(&html);
            let shot =
                colorless_snapshot(mail.page_with_style("light", Some(&style), |_| None), 360);
            let [title, prose] = shot.links.as_ref() else {
                panic!("expected the heading and paragraph links");
            };
            let tops: Vec<f32> = title
                .rects
                .iter()
                .map(|rect| css_rect(&shot, *rect)[1])
                .collect();
            assert!(tops.len() >= 2, "{tag} should wrap at 360px: {tops:?}");
            let pitch = fell_render::ReaderText::Heading.line_height(size);
            for pair in tops.windows(2) {
                assert!(
                    (pair[1] - pair[0] - pitch).abs() <= 1.,
                    "{tag}: {tops:?}, pitch {pitch}"
                );
            }
            // The paragraph after it starts below the heading's last line.
            let [_, last_top, _, last_height] = css_rect(&shot, *title.rects.last().unwrap());
            let last_bottom = last_top + last_height;
            let [_, prose_top, ..] = css_rect(&shot, prose.rects[0]);
            assert!(
                prose_top >= last_bottom,
                "{tag}: {prose_top} < {last_bottom}"
            );
            // The estimate reserves the same heading box. Explicit breaks fix
            // the line count, which the estimator only approximates for bold
            // type. Two more lines add two heading pitches in both.
            let [one, three] = [
                "Harbour walk",
                "Harbour walk<br>Route and tides<br>What to bring",
            ]
            .map(|lines| {
                let mail = fell_render::WebMail::prepare(&format!(
                    "<p>Plans for the weekend.</p><{tag}>{lines}</{tag}><p>Meet at the pier.</p>"
                ));
                let shot =
                    colorless_snapshot(mail.page_with_style("light", Some(&style), |_| None), 360);
                let estimate = mail
                    .estimated_height_with_style(360., Some(&style))
                    .unwrap();
                (shot.display_height(360.), estimate)
            });
            for (label, grew) in [("snapshot", three.0 - one.0), ("estimate", three.1 - one.1)] {
                assert!(
                    (grew - 2. * pitch).abs() <= 1.,
                    "{tag} {label}: {grew}, pitch {pitch}"
                );
            }
            // The heading takes the native reader's gaps (`gap_between`): a
            // paragraph gap above, which collapses with a paragraph's own,
            // and 0.35 em under it, none when it ends the mail. The
            // estimate reserves the same, and a sender's margin wins.
            let gap = fell_render::reader_paragraph_gap(style.size);
            let below = style.size * fell_render::READER_HEADING_GAP_BELOW;
            let heights = |source: &str| {
                let mail = fell_render::WebMail::prepare(source);
                let shot =
                    colorless_snapshot(mail.page_with_style("light", Some(&style), |_| None), 360);
                let estimate = mail
                    .estimated_height_with_style(360., Some(&style))
                    .unwrap();
                (shot.display_height(360.), estimate)
            };
            let heading = format!("<{tag}>Harbour walk</{tag}>");
            for (source, extra) in [
                (
                    format!("<p>Plans.</p>{heading}<p>Meet at the pier.</p>"),
                    below,
                ),
                (
                    format!("<div>Plans.</div>{heading}<p>Meet at the pier.</p>"),
                    gap + below,
                ),
                (format!("<p>Plans.</p>{heading}"), 0.),
                // Opening the mail, it starts at the top as native does,
                // also inside the wrapper Gmail writes around a message.
                (format!("{heading}<p>Meet at the pier.</p>"), below),
                (
                    format!("<div dir='ltr'>{heading}<p>Meet at the pier.</p></div>"),
                    below,
                ),
            ] {
                let spaced = heights(&source);
                let flush = heights(&format!("<style>{tag} {{ margin: 0 }}</style>{source}"));
                for (label, grew) in [
                    ("snapshot", spaced.0 - flush.0),
                    ("estimate", spaced.1 - flush.1),
                ] {
                    assert!(
                        (grew - extra).abs() <= 1.,
                        "{tag} {label} {source}: {grew}, expected {extra}"
                    );
                }
            }
            // The estimate agrees with WebKit wherever the heading opens the
            // mail or follows bare text: its error is a paragraph's.
            let error = |source: &str| {
                let (snapshot, estimate) = heights(source);
                estimate - snapshot
            };
            let reference = error("<p>Meet at the pier.</p>");
            for source in [
                format!("<div dir='ltr'>Plans.{heading}<p>Meet at the pier.</p></div>"),
                format!("Plans.{heading}<p>Meet at the pier.</p>"),
                format!("<blockquote>{heading}<p>Meet at the pier.</p></blockquote>"),
                format!("<pre>{heading}</pre><p>Meet at the pier.</p>"),
            ] {
                assert!(
                    (error(&source) - reference).abs() <= 1.,
                    "{tag} {source}: {} vs {reference}",
                    error(&source)
                );
            }
            // In a zero-size wrapper the heading still paints at the reader's
            // size, and the estimate reserves it. A sender's size the
            // estimate can't read is never shrunk to the reader's.
            let base = heights("<p>Meet at the pier.</p>");
            let plain = heights(&format!("{heading}<p>Meet at the pier.</p>"));
            let zero = heights(&format!(
                "<div style='font-size:0'>{heading}</div><p>Meet at the pier.</p>"
            ));
            assert!(
                zero.0 > base.0 + 1. && ((zero.0 - base.0) - (zero.1 - base.1)).abs() <= 1.,
                "{tag} in a zero-size wrapper: {zero:?} vs {base:?}"
            );
            for sized in ["font-size:2rem", "font-size:inherit"] {
                let source = format!(
                    "<div style='font-size:30px'><{tag} style='{sized}'>Harbour walk</{tag}></div>\
                     <p>Meet at the pier.</p>"
                );
                let authored = heights(&source);
                assert!(
                    authored.1 - plain.1 >= authored.0 - plain.0 - 1.,
                    "{tag} {sized}: {authored:?} vs {plain:?}"
                );
            }
            // Above folded history, the heading ends what shows and keeps
            // nothing under it, in the snapshot and the estimate.
            let quote = "<div class='gmail_quote'><div>On Monday, Jo wrote:</div>\
                         <blockquote><p>Could you share the pier map?</p></blockquote></div>";
            let [spaced, flush] = [
                format!("<p>Plans.</p>{heading}{quote}"),
                format!("<style>{tag} {{ margin-bottom: 0 }}</style><p>Plans.</p>{heading}{quote}"),
            ]
            .map(|source| {
                let body = crate::mail_body::prepare_html(
                    &source,
                    &[("Subject".into(), "Re: Pier map".into())],
                );
                assert!(body.web.mapped_history(), "{source}");
                let shot = colorless_snapshot(
                    body.web.page_with_style("light", Some(&style), |_| None),
                    360,
                );
                let estimate = body
                    .web
                    .estimated_height_with_style(360., Some(&style))
                    .unwrap();
                (shot.display_height(360.), estimate)
            });
            assert!(
                (spaced.0 - flush.0).abs() <= 1. && (spaced.1 - flush.1).abs() <= 1.,
                "{tag} above history: {spaced:?} vs {flush:?}"
            );
        }
    }

    fn check_default_web_line_height() {
        let style = fell_render::WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0x4c4f69,
            link: 0x1758ad,
            border: 0x414868,
            inset: true,
        };
        let mut html = "<div>Keep walking along the pier.</div>".repeat(31);
        html.push_str("<div><a href='https://harbor.test/end'>End of the pier</a></div>");
        let mail = fell_render::WebMail::prepare(&html);
        let default = estimate_covers_snapshot("default reader line height", &mail, 430);
        let themed = colorless_snapshot(mail.page_with_style("light", Some(&style), |_| None), 430);
        assert_eq!(default.height, themed.height);
        assert_eq!(default.links[0].rects, themed.links[0].rects);
        assert_eq!(
            Some(mail.estimated_height(430.)),
            mail.estimated_height_with_style(430., Some(&style)),
        );
    }

    fn check_authored_paragraph_end_height() {
        let style = fell_render::WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0x4c4f69,
            link: 0x1758ad,
            border: 0x414868,
            inset: false,
        };
        let paragraphs = "<p>First paragraph.</p><p>Second paragraph.</p>";
        let reset = format!("<style>p {{ margin: 0 }}</style>{paragraphs}");
        let [[plain, plain_estimate], [reset, reset_estimate]] =
            [paragraphs, &reset].map(|source| {
                let mail = fell_render::WebMail::prepare(source);
                let shot =
                    colorless_snapshot(mail.page_with_style("light", Some(&style), |_| None), 430);
                let estimate = mail
                    .estimated_height_with_style(430., Some(&style))
                    .unwrap();
                [shot.display_height(430.), estimate]
            });
        assert_eq!(plain - reset, fell_render::reader_paragraph_gap(style.size));
        // The estimator adds the same safety allowance to each uncollapsed page.
        assert_eq!(plain - reset, plain_estimate - reset_estimate);
    }

    fn check_standalone_image_rhythm() {
        let style = fell_render::WebTextStyle {
            family: None,
            size: 15.,
            foreground: 0x4c4f69,
            link: 0x1758ad,
            border: 0x414868,
            inset: false,
        };
        let source = concat!(
            "<div>Look at the pier map.</div><div><br></div>",
            "<div><a href='https://harbor.test/map'><img src='https://harbor.test/pier.png' width='120' height='80'></a></div>",
            "<div><br></div><div><a href='https://harbor.test/next'>Meet at the gate.</a></div>",
        );
        let block = source.replace("<img ", "<img style='display:block' ");
        let baseline = source.replace("<img ", "<img style='vertical-align:baseline' ");
        let layout = |html| {
            let mail = fell_render::WebMail::prepare(html);
            let shot =
                colorless_snapshot(mail.page_with_style("light", Some(&style), |_| None), 430);
            let image = css_rect(&shot, shot.links[0].rects[0]);
            let [_, text_y, ..] = css_rect(&shot, shot.links[1].rects[0]);
            (image, text_y)
        };
        let auto = layout(source);
        assert_eq!(auto, layout(&block));
        assert_eq!(&auto.0[2..], &[120., 80.]);
        assert!(auto.1 < layout(&baseline).1);
        let centered = format!("<div style='text-align:center'>{source}</div>");
        assert_eq!(layout(&centered).0, [155., auto.0[1], 120., 80.]);
    }

    #[test]
    fn long_blocked_image_captions_fit_one_reader_line() {
        run_webkit_test(
            "render::webview::tests::long_blocked_image_captions_fit_one_reader_line",
            || {
                let style = fell_render::WebTextStyle {
                    family: None,
                    size: 15.,
                    foreground: 0x4c4f69,
                    link: 0x1758ad,
                    border: 0x414868,
                    inset: false,
                };
                let page = |alt| {
                    let source = format!(
                        "<div>Before the map</div><div><a href='https://harbor.test/map'>\
                         <img src='https://harbor.test/pier.png' alt='{alt}'></a></div>\
                         <div><a href='https://harbor.test/next'>After the map</a></div>",
                    );
                    fell_render::WebMail::prepare(&source).page_with_style(
                        "light",
                        Some(&style),
                        |_| None,
                    )
                };
                let alt = "Harbor map with a route to the pier. ".repeat(32);
                let long = page(alt.trim_end());
                let reference = long.replace(
                    "</head>",
                    "<style>span[data-fell-reader-image-line]::before {\
                     white-space: nowrap !important; overflow: hidden !important;\
                     text-overflow: ellipsis !important; }</style></head>",
                );
                for width in [432, 530] {
                    let short = colorless_snapshot(page("Harbor map"), width);
                    let long = colorless_snapshot(long.clone(), width);
                    let reference = colorless_snapshot(reference.clone(), width);
                    assert_eq!(short.links[1].rects, long.links[1].rects);
                    let caption = css_rect(&long, long.links[0].rects[0]);
                    assert_eq!(
                        caption[3],
                        fell_render::ReaderText::Body.line_height(style.size)
                    );
                    assert!(caption[0] + caption[2] <= width as f32);
                    assert!(
                        long.image.as_bytes(0) == reference.image.as_bytes(0),
                        "the long caption should paint as a single ellipsized line"
                    );
                }
            },
        );
    }

    #[test]
    fn inline_sized_remote_images_keep_their_box() {
        run_webkit_test(
            "render::webview::tests::inline_sized_remote_images_keep_their_box",
            || {
                let style = fell_render::WebTextStyle {
                    family: None,
                    size: 15.,
                    foreground: 0x4c4f69,
                    link: 0x1758ad,
                    border: 0x414868,
                    inset: false,
                };
                let mail = fell_render::WebMail::prepare(concat!(
                    "<div>Before the map</div>",
                    "<div><a href='https://harbor.test/map'><img src='https://harbor.test/pier.png'",
                    " style='width:300px;height:200px' alt='Map'></a></div>",
                    "<div><a href='https://harbor.test/next'>After the map</a></div>",
                ));
                let blocked = mail.page_with_style("light", Some(&style), |_| None);
                let mut png = std::io::Cursor::new(Vec::new());
                image::RgbImage::from_pixel(16, 16, image::Rgb([0x25, 0x79, 0x9d]))
                    .write_to(&mut png, image::ImageFormat::Png)
                    .unwrap();
                let src = format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(png.get_ref())
                );
                let loaded =
                    mail.page_with_remote_images("light", Some(&style), |_| Some(src.clone()));
                let [blocked, loaded] = [blocked, loaded].map(|page| {
                    assert!(!page.contains(" data-fell-reader-image-line"));
                    colorless_snapshot(page, 432)
                });
                for shot in [&blocked, &loaded] {
                    let image = css_rect(shot, shot.links[0].rects[0]);
                    assert_eq!(&image[2..], &[300., 200.]);
                }
                assert_eq!(blocked.links[1].rects, loaded.links[1].rects);
                let [x, y, width, height] = blocked.links[0].rects[0];
                let bytes = blocked.image.as_bytes(0).unwrap();
                let alpha = |dx: f32, dy: f32| {
                    let index = (y + dy) as usize * blocked.width as usize + (x + dx) as usize;
                    bytes[index * 4 + 3]
                };
                assert!(alpha(width / 2., 0.) > 0, "the top edge is outlined");
                assert_eq!(alpha(width / 2., height / 4.), 0, "the paper shows through");
                assert!(
                    (-12..=12).any(|dy| {
                        (width as usize / 3..2 * width as usize / 3)
                            .any(|dx| alpha(dx as f32, height / 2. + dy as f32) > 0)
                    }),
                    "the caption is centered"
                );
                assert!(contains_display_color(&loaded, [0x25, 0x79, 0x9d]));
                let estimate = mail
                    .estimated_height_with_style(432., Some(&style))
                    .unwrap();
                assert!(estimate >= blocked.display_height(432.));

                let dark_paper = fell_render::WebMail::prepare(concat!(
                    "<div style='background:#181818;color:white'>",
                    "<a href='https://harbor.test/map' style='color:inherit'>",
                    "<img src='https://harbor.test/pier.png' width='200' height='80' alt='Map'>",
                    "</a></div>",
                ));
                let dark_paper = colorless_snapshot(dark_paper.page("light", |_| None), 432);
                let [x, y, width, height] = dark_paper.links[0].rects[0];
                let bytes = dark_paper.image.as_bytes(0).unwrap();
                let brightness = |dx: f32, dy: f32| {
                    let index = (y + dy) as usize * dark_paper.width as usize + (x + dx) as usize;
                    bytes[index * 4]
                };
                assert!(
                    brightness(width / 2., 0.) > 40,
                    "the outline follows the paper ink"
                );
                assert_eq!(brightness(width / 2., height / 4.), 0x18);
                assert!(
                    (-12..=12).any(|dy| {
                        (width as usize / 3..2 * width as usize / 3)
                            .any(|dx| brightness(dx as f32, height / 2. + dy as f32) > 128)
                    }),
                    "the caption remains readable on dark author paper"
                );
            },
        );
    }
}
