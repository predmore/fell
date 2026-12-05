//! Conversation policy and snapshots for received HTML.

mod pan;

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use fell_render::{RenderMode, WebHeightLimit, WebMail, WebTextStyle};
use gpui::{
    AnyElement, App, Context, ElementId, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Styled, WeakEntity, Window, div, prelude::*, px, rgb,
};

use super::{ConvMessage, FontOpt, Inbox, Pane, ReaderColumn, Rich, Theme};
use crate::keymap::{self, Action, KeyId};
use crate::mail_body::HtmlBody;
use crate::model::{Session, Toast};
use crate::motion::{self, Motion, Transition};
use crate::render::remote_images;
use crate::render::webview::{self, RenderError, Snapshot, WebOutput, WebRequest};
use crate::scroll_anchor::ScrollAnchor;
use crate::settings::ReadingDefaults;

pub(super) fn paper_width(body: &HtmlBody, frame: f32, ui_px: f32, wide: bool) -> f32 {
    paper_column(
        body,
        ReaderColumn {
            width: frame,
            inset: 0.,
        },
        ui_px,
        wide,
    )
    .width
}

pub(super) fn paper_column(
    body: &HtmlBody,
    frame: ReaderColumn,
    ui_px: f32,
    wide: bool,
) -> ReaderColumn {
    if wide {
        return frame;
    }
    let Some(authored) =
        body.web
            .paper_width(frame.width, ui_px, body.suggested == RenderMode::Web)
    else {
        return frame;
    };
    let width = authored.min(frame.width).max(1.);
    let inset = frame.inset + (frame.width - width).max(0.) / 2.;
    ReaderColumn { width, inset }
}

pub(super) fn snapshot_column(picture: &Snapshot, frame: ReaderColumn) -> ReaderColumn {
    // The paper estimate sizes the loading placeholder. The capture can
    // include content extending beyond the authored box.
    let width = picture.slot_width(frame.width);
    let inset = frame.inset + (frame.width - width) / 2.;
    ReaderColumn { width, inset }
}

mod image_downloads;
mod native_images;

const CACHE_SIZE: usize = 12;
const THREAD_HOLD: Duration = Duration::from_millis(150);
const SNAPSHOT_BATCH: Duration = Duration::from_millis(550);
const RENDERER_EXIT: Duration = Duration::from_millis(60);
const RENDERER_CHANGE: Duration = Duration::from_millis(140);
const COLORLESS_CHANGE: Duration = Duration::from_millis(80);
const BLOCKED_WEB_CHANGE: Duration = motion::QUICK.saturating_mul(2);
const PROMPT_ENTER: Duration = Duration::from_millis(80);
const PROMPT_SWAP: Duration = RENDERER_EXIT.saturating_add(PROMPT_ENTER);
const IMAGE_FAILURE_NOTICE: Duration = Duration::from_secs(3);
const RETRY_MINIMUM: Duration = Duration::from_millis(300);
const MEASURED_HEIGHTS: usize = 4 * CACHE_SIZE;
const PROMPT_HEIGHT: f32 = 30.;
const PROMPT_GAP: f32 = 8.;
const COMPACT_PROMPT_WIDTH: f32 = 420.;
const COMPACT_FAILURE_WIDTH: f32 = 480.;
const CONTINUATION_BATCH: usize = 12;
const MAX_PREFETCH_BLOCKS: usize = 512;
const WRAP_INPUT_GRACE: Duration = Duration::from_millis(80);
const CONTINUATION_FEEDBACK: Duration = Duration::from_millis(100);

#[derive(Default)]
pub(super) struct Reader {
    pub reading: ReadingDefaults,
    pub viewport_width: Option<i32>,
    pub trusted_delivery: bool,
    pub preferences: HashMap<String, (Option<bool>, bool)>,
    allowed_once: HashMap<String, (Option<String>, Weak<WebMail>)>,
    show_web_for: HashMap<String, Weak<WebMail>>,
    image_downloads: image_downloads::Downloads,
    native_images: native_images::Downloads,
    image_feedback: Option<ImageFeedback>,
    show_native_for: HashSet<String>,
    wide_for: HashMap<String, Weak<WebMail>>,
    pans: HashMap<String, pan::Pan>,
    pub(super) pan_focus: Option<String>,
    pub(super) device_scale: f32,
    continue_at: HashMap<String, ContinueAt>,
    pending: Option<Pending>,
    cache: VecDeque<Cached>,
    measured: VecDeque<MeasuredHeight>,
    opening: Option<Opening>,
    shown: HashMap<String, Shown>,
    native_columns: HashMap<String, crate::scroll_anchor::NativeReadingColumn>,
    retired: Vec<Arc<gpui::RenderImage>>,
    last_key: Option<Instant>,
}

/// Follow the image action for this exact body until it completes.
struct ImageFeedback {
    id: String,
    mail: Weak<WebMail>,
    banner_visible: Rc<Cell<Option<bool>>>,
    failure_until: Rc<Cell<Option<Instant>>>,
}

impl ImageFeedback {
    fn matches(&self, id: &str, mail: &Arc<WebMail>) -> bool {
        self.id == id && Weak::ptr_eq(&self.mail, &Arc::downgrade(mail))
    }
}

pub(super) struct ImageNotice {
    pub toast: Toast,
    pub failure_paint: Option<ImageFailurePaint>,
}

/// Starts the display time only when the status text is actually painted.
pub(super) struct ImageFailurePaint {
    until: Rc<Cell<Option<Instant>>>,
    inbox: WeakEntity<Inbox>,
}

impl ImageFailurePaint {
    pub fn element(self) -> impl IntoElement {
        gpui::canvas(
            |bounds, window, _| !bounds.intersect(&window.content_mask().bounds).is_empty(),
            move |_, visible, _, cx| {
                if visible {
                    self.painted(Instant::now(), cx);
                }
            },
        )
        .absolute()
        .inset_0()
    }

    fn painted(&self, now: Instant, cx: &mut App) {
        if self.until.get().is_some() {
            return;
        }
        self.until.set(Some(now + IMAGE_FAILURE_NOTICE));
        let inbox = self.inbox.clone();
        let timer = cx.background_executor().timer(IMAGE_FAILURE_NOTICE);
        cx.spawn(async move |cx| {
            timer.await;
            let _ = inbox.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }
}

struct ContinueAt {
    fraction: f32,
    heading: Option<Arc<str>>,
    mail: Weak<WebMail>,
    acknowledged: bool,
    requested: Instant,
    loading: bool,
}

struct NativeWrapping {
    width: i32,
    size: f32,
    family: Option<String>,
    images: bool,
    prepared: Rc<Cell<usize>>,
}

#[derive(Clone)]
pub(super) struct ContinuationBatch {
    pub blocks: std::ops::Range<usize>,
    prepared: Rc<Cell<usize>>,
}

impl ContinuationBatch {
    pub(super) fn warm(&self, body: AnyElement) -> impl IntoElement {
        WarmMailLayout {
            body,
            prepared: self.prepared.clone(),
            next: self.blocks.end,
        }
    }
}

/// Measure a small piece of the simple view with the same native wrapping
/// cache and inherited font as the live reader. It occupies no row space.
struct WarmMailLayout {
    body: gpui::AnyElement,
    prepared: Rc<Cell<usize>>,
    next: usize,
}

impl IntoElement for WarmMailLayout {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl gpui::Element for WarmMailLayout {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut gpui::App,
    ) -> (gpui::LayoutId, ()) {
        self.body.layout_as_root(
            gpui::size(
                gpui::AvailableSpace::MaxContent,
                gpui::AvailableSpace::MaxContent,
            ),
            window,
            cx,
        );
        self.prepared.set(self.next);
        window.request_animation_frame();
        (window.request_layout(gpui::Style::default(), [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut gpui::App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: gpui::Bounds<gpui::Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut gpui::App,
    ) {
    }
}

struct Opening {
    started: Instant,
    cards: HashSet<String>,
    has_layout: bool,
}

struct MeasuredHeight {
    id: String,
    mail: Weak<WebMail>,
    width: i32,
    images: bool,
    output: WebOutput,
    text: Option<WebTextStyle>,
    height: f32,
}

impl MeasuredHeight {
    fn matches(&self, key: &Key) -> bool {
        self.id == key.id
            && self.width == key.viewport_width()
            && self.images == key.images
            && self.output.same_raster(key.output)
            && self.text == key.text
            && Weak::ptr_eq(&self.mail, &Arc::downgrade(&key.mail))
    }
}

#[derive(Clone)]
struct Key {
    id: String,
    sender: Option<String>,
    mail: Arc<WebMail>,
    width: i32,
    viewport_width: Option<i32>,
    scheme: &'static str,
    background: Option<u32>,
    text: Option<WebTextStyle>,
    images: bool,
    output: WebOutput,
    folds_open: bool,
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        self.same_page(other) && self.images == other.images && self.output == other.output
    }
}

impl Key {
    fn viewport_width(&self) -> i32 {
        self.viewport_width.unwrap_or(self.width)
    }

    fn snapshot_height(&self) -> Result<f32, WebHeightLimit> {
        self.mail.snapshot_height_in_viewport(
            self.width as f32,
            self.viewport_width() as f32,
            self.text.as_ref(),
        )
    }

    fn same_page(&self, other: &Self) -> bool {
        self.folds_open == other.folds_open && self.same_raster(other)
    }

    fn same_raster(&self, other: &Self) -> bool {
        self.width == other.width
            && self.viewport_width == other.viewport_width
            && self.same_raster_except_width(other)
    }

    fn same_raster_except_width(&self, other: &Self) -> bool {
        // Once history has been mapped, its native disclosure sits outside
        // the raster. Opening it can use the same page without a new capture.
        self.id == other.id
            && Arc::ptr_eq(&self.mail, &other.mail)
            && self.scheme == other.scheme
            && self.background == other.background
            && self.text == other.text
            && self.output.same_raster(other.output)
            && (self.folds_open == other.folds_open || self.mail.mapped_history())
    }

    fn matches_snapshot(&self, other: &Self) -> bool {
        self.images == other.images && self.same_raster(other)
    }
}

struct Cached {
    key: Key,
    picture: Option<Snapshot>,
    overflow: Option<RenderError>,
    image_failure: Option<remote_images::UnavailableImages>,
}

impl Cached {
    fn same_raster(&self, key: &Key) -> bool {
        // Only the Wide view eligibility of a fitted overflow depends on the
        // output scale. Reuse successful fitted snapshots across displays.
        self.key.same_raster(key) && (self.overflow.is_none() || self.key.output == key.output)
    }

    fn matches_snapshot(&self, key: &Key) -> bool {
        self.key.images == key.images && self.same_raster(key)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ViewToggle {
    Switch,
    Wide,
    WaitForSnapshot,
}

struct Pending {
    key: Key,
    allowed: Arc<AtomicBool>,
    _task: gpui::Task<()>,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.allowed.store(false, Ordering::Release);
    }
}

struct Shown {
    mail: Weak<WebMail>,
    sender: Option<String>,
    picture_key: Option<Key>,
    body: Body,
    pan_left: f32,
    native_overflow: Option<NativeOverflow>,
    outgoing: Option<Body>,
    fade: Option<Transition>,
    body_start: BodyPaint,
    body_painted: Option<Rc<Cell<Option<BodyPaint>>>>,
    renderer_painted: Option<Rc<Cell<Option<Instant>>>>,
    snapshot_geometry: Rc<Cell<Option<(f32, f32)>>>,
    height: Rc<Cell<Option<f32>>>,
    from_height: Option<f32>,
    placeholder_height: f32,
    placeholder_resize: Option<(f32, Transition)>,
    prompt: Option<Prompt>,
    outgoing_prompts: Vec<(Prompt, f32)>,
    prompt_from: f32,
    prompt_height_from: f32,
    prompt_fade: Option<Transition>,
    prompt_swap: Option<motion::LayerSwap>,
    retry_until: Option<Instant>,
    reserves_tag: bool,
    web_capable: bool,
    pending_tag: PendingTag,
    image_consent: bool,
    blocked_web_tag: Option<f32>,
    // Permission and the loading prompt can change while these layers fade.
    blocked_handoff: bool,
    reallow_caption: Option<(f32, motion::LayerSwap)>,
    steady_images: bool,
    native_wrapping: Option<NativeWrapping>,
    native_images: Option<native_images::Frame>,
    native_position: Option<crate::scroll_anchor::NativeBodyPosition>,
    web_position: Option<crate::scroll_anchor::WebBodyPosition>,
    revoke_scroll: Option<crate::scroll_anchor::RevokeScroll>,
    restore_native_alpha: Option<f32>,
    raster_limit: Option<Key>,
}

#[derive(Default)]
struct PendingTag {
    visible: bool,
    fade: Option<(f32, Transition)>,
}

impl PendingTag {
    fn update(&mut self, visible: bool, motion: Motion, now: Instant) {
        if self.visible != visible {
            let mut from = self.alpha(now);
            if visible {
                from = from.max(motion::ARRIVE_FROM);
            }
            self.visible = visible;
            self.fade = motion.start(motion::FADE, now).map(|fade| (from, fade));
        }
        if !motion.enabled() || self.fade.is_some_and(|(_, fade)| !fade.running(now)) {
            self.fade = None;
        }
    }

    fn alpha(&self, now: Instant) -> f32 {
        let target = f32::from(u8::from(self.visible));
        self.fade.map_or(target, |(from, fade)| {
            motion::lerp(from, target, fade.progress(now))
        })
    }
}

struct NativeOverflow {
    width: i32,
    output: WebOutput,
    text: Option<WebTextStyle>,
    too_wide: bool,
}

#[derive(Clone, Copy)]
pub(super) struct BodyPaint {
    alpha: [f32; 2],
    web_tag: f32,
    blocked_tile_alpha: f32,
}

impl BodyPaint {
    fn settled(body: &Body) -> Self {
        Self {
            alpha: [0., 1.],
            web_tag: f32::from(u8::from(body.is_web())),
            blocked_tile_alpha: 1.,
        }
    }
}

impl Shown {
    fn new(
        mail: Weak<WebMail>,
        image: Option<Snapshot>,
        waiting: bool,
        stored: bool,
        prompt: Option<Prompt>,
    ) -> Self {
        let body = image.map_or(
            if waiting {
                Body::Placeholder
            } else if stored {
                Body::StoredText
            } else {
                Body::Native
            },
            Body::Web,
        );
        let body_start = BodyPaint::settled(&body);
        Self {
            mail,
            sender: None,
            picture_key: None,
            body,
            pan_left: 0.,
            native_overflow: None,
            outgoing: None,
            fade: None,
            body_start,
            body_painted: None,
            renderer_painted: None,
            snapshot_geometry: Rc::default(),
            height: Rc::default(),
            from_height: None,
            placeholder_height: 100.,
            placeholder_resize: None,
            prompt,
            outgoing_prompts: Vec::new(),
            prompt_from: 0.,
            prompt_height_from: 0.,
            prompt_fade: None,
            prompt_swap: None,
            retry_until: None,
            reserves_tag: false,
            web_capable: false,
            pending_tag: PendingTag::default(),
            image_consent: false,
            blocked_web_tag: None,
            blocked_handoff: false,
            reallow_caption: None,
            steady_images: false,
            native_wrapping: None,
            native_images: None,
            native_position: None,
            web_position: None,
            revoke_scroll: None,
            restore_native_alpha: None,
            raster_limit: None,
        }
    }

    fn update(
        &mut self,
        body: Body,
        prompt: Option<Prompt>,
        web: bool,
        motion: Motion,
        now: Instant,
    ) {
        self.reserves_tag |= web;
        if let Some(alpha) = self.restore_native_alpha.take()
            && let Some(fade) = motion.start(motion::FADE, now)
        {
            self.body_start = BodyPaint {
                alpha: [0., alpha],
                ..BodyPaint::settled(&self.body)
            };
            self.fade = Some(fade);
            self.body_painted = Some(Rc::default());
        }
        if !self.body.same_as(&body) {
            if self.placeholder_resize.is_some() && matches!(self.body, Body::Placeholder) {
                self.placeholder_height = self.placeholder_height(now);
                self.placeholder_resize = None;
            }
            let mut painted = if self.outgoing.is_some() || self.restoring_native(now) {
                self.body_painted
                    .as_ref()
                    .and_then(|paint| paint.get())
                    .unwrap_or(self.body_start)
            } else {
                BodyPaint::settled(&self.body)
            };
            if body.is_web() {
                painted.web_tag = painted
                    .web_tag
                    .max(self.pending_tag.alpha(now))
                    .max(self.blocked_web_tag.unwrap_or_default());
            }
            let previous = std::mem::replace(&mut self.body, body);
            let [outgoing, incoming] = painted.alpha;
            let reversal = self
                .outgoing
                .as_ref()
                .is_some_and(|old| old.same_as(&self.body));
            // A Web raster that arrives before the first one is visible
            // still leaves the same offline text and blocked caption.
            let was_blocked_handoff = self.blocked_handoff;
            self.blocked_handoff = self.body.is_web()
                && (self.blocked_web_tag.is_some()
                    || (was_blocked_handoff && !reversal && incoming == 0.))
                || was_blocked_handoff && reversal && !self.image_consent;
            if self.blocked_handoff
                && !was_blocked_handoff
                && caption_arrives_blocked(
                    self.prompt.as_ref(),
                    self.outgoing_prompts.iter().map(|(prompt, _)| prompt),
                )
            {
                let progress = motion::progress(self.prompt_fade.as_ref(), now);
                painted.blocked_tile_alpha *= motion::lerp(motion::ARRIVE_FROM, 1., progress);
            }
            let alpha = if reversal {
                self.outgoing = Some(previous);
                [incoming, outgoing]
            } else if incoming == 0. && self.outgoing.is_some() {
                [outgoing, 0.]
            } else {
                // Decide when the outgoing body changes. Reversals and
                // unpainted snapshot replacements keep the existing underlay.
                self.steady_images = incoming == 1.
                    && self.native_images.as_ref().is_some_and(|images| {
                        images.pictures.is_some() && images.at(now).progress == 1.
                    });
                self.outgoing = Some(previous);
                [incoming, 0.]
            };
            self.body_start = BodyPaint { alpha, ..painted };
            self.body_painted = motion.enabled().then(Rc::default);
            self.from_height = self.height.get();
            let paint_first = alpha[0] > 0.
                && self.outgoing.as_ref().is_some_and(|outgoing| {
                    outgoing.is_web() != self.body.is_web() || matches!(outgoing, Body::Placeholder)
                });
            self.renderer_painted = (paint_first && motion.enabled()).then(Rc::default);
            let restore_tile = matches!(self.body, Body::Native) && painted.blocked_tile_alpha < 1.;
            self.fade = (!paint_first && (alpha != [0., 1.] || restore_tile))
                .then(|| motion.start(motion::FADE, now))
                .flatten();
        }
        if !motion.enabled()
            || (self.renderer_painted.is_none() && self.fade.is_none_or(|fade| !fade.running(now)))
        {
            self.finish_body_fade();
            if self.body.is_web() {
                self.blocked_web_tag = None;
            }
        }
        if self.prompt != prompt {
            // A quick download can finish before its loading label has faded in.
            // Continue from the opacities on screen when that happens.
            let progress = motion::progress(self.prompt_fade.as_ref(), now);
            self.prompt_height_from = self.prompt_height(progress);
            let [incoming, outgoing] = self.prompt_opacities(progress, now);
            let prior = std::mem::replace(&mut self.prompt, prompt);
            for (_, alpha) in &mut self.outgoing_prompts {
                *alpha *= outgoing;
            }
            if let Some(prior) = prior {
                self.outgoing_prompts.push((prior, incoming));
            }
            self.prompt_from = 0.;
            self.outgoing_prompts.retain(|(label, alpha)| {
                if Some(label) == self.prompt.as_ref() {
                    self.prompt_from = *alpha;
                    return false;
                }
                *alpha > 0.0
            });
            let swaps_labels = self.prompt.is_some() && !self.outgoing_prompts.is_empty();
            self.prompt_swap = swaps_labels
                .then(|| motion::LayerSwap::start(motion, now, RENDERER_EXIT, PROMPT_ENTER))
                .flatten();
            self.prompt_fade = motion.start(
                if swaps_labels {
                    PROMPT_SWAP
                } else {
                    motion::FADE
                },
                now,
            );
        }
        if !motion.enabled() || self.prompt_fade.is_none_or(|fade| !fade.running(now)) {
            self.prompt_fade = None;
            self.prompt_swap = None;
            self.outgoing_prompts.clear();
        }
    }

    fn finish_body_fade(&mut self) {
        self.blocked_handoff = false;
        self.steady_images = false;
        self.fade = None;
        self.renderer_painted = None;
        self.body_painted = None;
        self.outgoing = None;
        self.from_height = None;
        self.restore_native_alpha = None;
    }

    fn restoring_native(&self, now: Instant) -> bool {
        matches!(self.body, Body::Native)
            && self.outgoing.is_none()
            && (self.restore_native_alpha.is_some()
                || self.body_start.alpha[1] < 1. && self.fade.is_some_and(|fade| fade.running(now)))
    }

    fn revoke_images(&mut self, blocked: Option<(Snapshot, Key)>) {
        if matches!(self.body, Body::Web(_))
            && self.picture_key.as_ref().is_some_and(|key| key.images)
        {
            self.revoke_scroll = self
                .web_position
                .as_ref()
                .and_then(|position| position.revoke());
        }
        let painted = self
            .body_painted
            .as_ref()
            .map(|paint| paint.get().unwrap_or(self.body_start))
            .unwrap_or_else(|| BodyPaint::settled(&self.body));
        let restore_native = (matches!(self.outgoing, Some(Body::Native))
            && self.picture_key.as_ref().is_some_and(|key| key.images)
            && painted.alpha[0] > 0.
            && painted.alpha[0] < 1.)
            .then_some(painted.alpha[0]);
        self.image_consent = false;
        self.reallow_caption = None;
        self.native_images = None;
        self.retry_until = None;
        self.snapshot_geometry.set(None);
        let already_blocked = matches!(self.body, Body::Web(_))
            && self.picture_key.as_ref().is_some_and(|key| !key.images);
        if already_blocked && self.blocked_handoff {
            // A fresh grant may still be waiting. Neither painted layer
            // carries consented pixels, so both can finish their fade.
            return;
        }
        self.finish_body_fade();
        self.blocked_web_tag = None;

        if already_blocked {
            return;
        }
        if let Some((picture, key)) = blocked.filter(|_| restore_native.is_none()) {
            self.picture_key = Some(key);
            self.body = Body::Web(picture);
        } else {
            // A consented raster cannot stay on screen while its replacement
            // renders. The native body can still paint the text offline.
            self.picture_key = None;
            if !matches!(self.body, Body::StoredText) {
                self.body = Body::Native;
            }
            self.blocked_web_tag = Some(painted.web_tag);
            self.restore_native_alpha = restore_native;
        }
    }

    fn start_native_reallow_caption(&mut self, motion: Motion, now: Instant) {
        if let Some(swap) = motion::LayerSwap::start(motion, now, RENDERER_EXIT, PROMPT_ENTER) {
            let painted = self.frame(now);
            let from = painted
                .native_image_frame()
                .map_or(1., |image| image.progress);
            self.reallow_caption = Some((from, swap));
        }
    }

    fn reallow_caption(&self, now: Instant) -> Option<(bool, f32)> {
        if !matches!(self.body, Body::Native) {
            return None;
        }
        let (from, swap) = self.reallow_caption?;
        match swap.frame(now)? {
            motion::SwapFrame::Leaving(alpha) => Some((true, from * alpha)),
            motion::SwapFrame::Arriving(alpha) => Some((false, alpha)),
        }
    }

    fn prompt_height(&self, progress: f32) -> f32 {
        motion::lerp(
            self.prompt_height_from,
            f32::from(u8::from(self.prompt.is_some())),
            progress,
        )
    }

    fn prompt_opacities(&self, progress: f32, now: Instant) -> [f32; 2] {
        if let Some(swap) = self.prompt_swap {
            return match swap.frame(now) {
                Some(motion::SwapFrame::Leaving(alpha)) => {
                    [0., motion::lerp(motion::ARRIVE_FROM, 1., alpha)]
                }
                Some(motion::SwapFrame::Arriving(alpha)) => {
                    [motion::lerp(motion::ARRIVE_FROM, 1., alpha), 0.]
                }
                None => [1., 0.],
            };
        }
        [motion::lerp(self.prompt_from, 1., progress), 1. - progress]
    }

    fn start_painted_fade(&mut self, motion: Motion, now: Instant, real: Instant) {
        if let Some(painted) = self
            .renderer_painted
            .as_ref()
            .and_then(|painted| painted.get())
        {
            let elapsed = real
                .saturating_duration_since(painted)
                .min(motion::MAX_STEP);
            let duration = if self.replacing_blocked_tile() {
                BLOCKED_WEB_CHANGE
            } else if self.fade_through() {
                RENDERER_CHANGE
            } else if self.colorless_change() {
                COLORLESS_CHANGE
            } else {
                motion::FADE
            };
            self.fade = motion.start(duration, now - elapsed);
            self.renderer_painted = None;
        }
    }

    fn replacing_blocked_tile(&self) -> bool {
        self.blocked_handoff
            && self.native_images.is_some()
            && matches!(
                (&self.outgoing, &self.body),
                (Some(Body::Native), Body::Web(_))
            )
    }

    fn fade_through(&self) -> bool {
        self.body_start.alpha[0] > 0.
            && self.body_start.alpha[1] == 0.
            && self.outgoing.as_ref().is_some_and(|outgoing| {
                matches!(outgoing, Body::Placeholder)
                    // Stored plain text and the Web page need not wrap alike.
                    || (self.blocked_handoff && matches!(outgoing, Body::StoredText))
                    || (!self.blocked_handoff
                        && outgoing.is_web() != self.body.is_web()
                        && (!self.colorless_change()
                            || self
                                .mail
                                .upgrade()
                                .is_some_and(|mail| mail.has_remote_images())))
            })
    }

    fn colorless_change(&self) -> bool {
        self.body.is_colorless() || self.outgoing.as_ref().is_some_and(Body::is_colorless)
    }

    fn placeholder_height(&self, now: Instant) -> f32 {
        self.placeholder_resize
            .map_or(self.placeholder_height, |(from, resize)| {
                motion::lerp(
                    from,
                    self.placeholder_height,
                    motion::ease_out(resize.linear(now)),
                )
            })
    }

    fn reserve_placeholder(&mut self, height: f32, motion: Motion, now: Instant) {
        if !motion.enabled() {
            self.placeholder_resize = None;
        }
        if self.placeholder_height == height {
            return;
        }
        let from = self.placeholder_height(now);
        self.placeholder_height = height;
        self.placeholder_resize =
            if matches!(self.body, Body::Placeholder) && self.height.get().is_some() {
                motion.start(motion::FADE, now).map(|resize| (from, resize))
            } else {
                None
            };
    }

    fn frame(&self, now: Instant) -> Frame {
        let linear = if self.renderer_painted.is_some() {
            0.
        } else {
            self.fade.map_or(1., |fade| fade.linear(now))
        };
        // The native caption and the caption baked into the Web raster
        // have different text. Fade the tile first while the body holds.
        let (linear, blocked_tile_alpha) = if self.replacing_blocked_tile() {
            (
                (2. * linear - 1.).max(0.),
                self.body_start.blocked_tile_alpha * motion::fade_out(2. * linear),
            )
        } else {
            (
                linear,
                motion::lerp(
                    self.body_start.blocked_tile_alpha,
                    1.,
                    motion::ease_out(linear),
                ),
            )
        };
        let progress = motion::ease_out(linear);
        let [from, to] = self.body_start.alpha;
        let incoming = motion::lerp(to, 1., progress);
        let body_alpha = match &self.outgoing {
            Some(_) if from == 0. => [0., incoming],
            Some(_) if self.fade_through() => {
                let exit = RENDERER_EXIT.as_secs_f32() / RENDERER_CHANGE.as_secs_f32();
                if linear < exit {
                    [
                        motion::lerp(from, from.min(motion::ARRIVE_FROM), linear / exit),
                        0.,
                    ]
                } else {
                    let incoming = motion::ease_out((linear - exit) / (1. - exit));
                    [0., motion::lerp(motion::ARRIVE_FROM, 1., incoming)]
                }
            }
            Some(_) if self.colorless_change() => {
                // The rasterizers place much of the same ink on the same
                // pixels. Compensate for that overlap as the layers blend.
                let outgoing = from * (1. - progress) / (1. - 0.7 * progress);
                [outgoing, incoming]
            }
            Some(_) if linear < 1. => [from, incoming],
            None if self.restoring_native(now) => {
                [0., self.restore_native_alpha.unwrap_or(incoming)]
            }
            _ => [0., 1.],
        };
        let leaving_clipped = from > 0.
            && matches!(&self.outgoing, Some(Body::Web(picture)) if picture.clipped)
            && matches!(self.body, Body::Native);
        let height_progress = if leaving_clipped {
            // Change both the height and the reader's position at the fade seam.
            f32::from(u8::from(body_alpha[0] == 0.))
        } else {
            motion::ease_out_quad(linear)
        };
        let current_tag = f32::from(u8::from(self.body.is_web()));
        let web_tag = if self.outgoing.is_some() {
            motion::lerp(self.body_start.web_tag, current_tag, progress)
        } else {
            current_tag
        };
        let pending_tag = self.pending_tag.alpha(now);
        let prompt_progress = motion::progress(self.prompt_fade.as_ref(), now);
        let [incoming_alpha, outgoing_alpha] = self.prompt_opacities(prompt_progress, now);
        let native_images = self.native_images.as_ref().map(|images| images.at(now));
        let native_probes = self.native_position.as_ref().and_then(|position| {
            if !matches!(self.body, Body::Native) || body_alpha[1] == 0. {
                position.clear();
                return None;
            }
            let images = native_images.as_ref();
            if images.is_none() && self.revoke_scroll.is_none() {
                return None;
            }
            let geometry = images.map_or((None, 1.), |images| {
                (
                    images.pictures.as_ref().map(Arc::downgrade),
                    images.progress,
                )
            });
            position
                .frame(
                    geometry,
                    self.revoke_scroll.is_some()
                        || !self.image_consent
                        || images.is_some_and(|images| images.loading || images.progress < 1.),
                )
                .map(|probes| probes.with_revocation(self.revoke_scroll.clone()))
        });
        Frame {
            body: self.body.clone(),
            pan_left: self.pan_left,
            pan_focused: false,
            panning: false,
            offer_wide: false,
            selected_wide: false,
            outgoing: self.outgoing.clone(),
            body_alpha,
            height_progress,
            fading: linear < 1.,
            leaving_clipped,
            renderer_painted: self.renderer_painted.clone(),
            body_paint: self.body_painted.as_ref().map(|paint| {
                (
                    paint.clone(),
                    BodyPaint {
                        alpha: body_alpha,
                        web_tag,
                        blocked_tile_alpha,
                    },
                )
            }),
            snapshot_geometry: self.snapshot_geometry.clone(),
            continuation: None,
            preparing_continuation: false,
            continuation_batch: None,
            warming_native: false,
            prompt: (self.prompt.is_some() || self.prompt_fade.is_some()).then(|| PromptFrame {
                raster_limited: self.raster_limit.is_some(),
                incoming: self.prompt.clone(),
                incoming_alpha,
                outgoing: self
                    .outgoing_prompts
                    .iter()
                    .map(|(label, alpha)| (label.clone(), alpha * outgoing_alpha))
                    .collect(),
                height: self.prompt_height(prompt_progress),
                progress: prompt_progress,
                observe_visibility: None,
            }),
            web_tag: self.reserves_tag.then_some(
                web_tag
                    .max(pending_tag)
                    .max(self.blocked_web_tag.unwrap_or_default()),
            ),
            web_capable: self.web_capable,
            pending_tag,
            pending_tag_fading: self
                .pending_tag
                .fade
                .is_some_and(|(_, fade)| fade.running(now)),
            height: Some(self.height.clone()),
            from_height: self.from_height,
            placeholder_height: self.placeholder_height(now),
            placeholder_resizing: matches!(self.body, Body::Placeholder)
                && self
                    .placeholder_resize
                    .is_some_and(|(_, resize)| resize.running(now)),
            image_consent: self.image_consent,
            blocked_tile_alpha,
            blocked_native_fade: self.replacing_blocked_tile(),
            reallow_caption: self.reallow_caption(now),
            steady_images: self.steady_images,
            native_images,
            native_probes,
            web_probes: None,
        }
    }

    fn holds(&self, image: &gpui::RenderImage) -> bool {
        std::iter::once(&self.body)
            .chain(&self.outgoing)
            .any(|body| matches!(body, Body::Web(picture) if picture.image.id == image.id))
    }

    fn prepare_native(
        &mut self,
        width: i32,
        theme: &Theme,
        count: usize,
        work: bool,
    ) -> (bool, Option<ContinuationBatch>) {
        let images = self.image_consent;
        let wrapping = self
            .native_wrapping
            .take()
            .filter(|warm| {
                warm.width == width
                    && warm.size == theme.ui_px
                    && warm.family == theme.ui_family
                    && warm.images == images
            })
            .unwrap_or_else(|| NativeWrapping {
                width,
                size: theme.ui_px,
                family: theme.ui_family.clone(),
                images,
                prepared: Rc::default(),
            });
        let start = wrapping.prepared.get();
        let pending = start < count;
        let batch = (pending && work).then(|| ContinuationBatch {
            blocks: start..(start + CONTINUATION_BATCH).min(count),
            prepared: wrapping.prepared.clone(),
        });
        self.native_wrapping = Some(wrapping);
        (pending, batch)
    }
}

fn caption_arrives_blocked<'a>(
    incoming: Option<&Prompt>,
    outgoing: impl Iterator<Item = &'a Prompt>,
) -> bool {
    matches!(incoming, Some(Prompt::Blocked { .. }) | None)
        && outgoing.into_iter().any(|label| {
            matches!(
                label,
                Prompt::Loading { .. }
                    | Prompt::AllowedOnce { .. }
                    | Prompt::AllowedSender
                    | Prompt::NativeUnavailable { .. }
                    | Prompt::Unavailable { images: true, .. }
            )
        })
}

#[derive(Clone)]
pub(super) enum Body {
    Placeholder,
    StoredText,
    Native,
    Web(Snapshot),
}

impl Body {
    fn same_as(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Placeholder, Self::Placeholder)
            | (Self::StoredText, Self::StoredText)
            | (Self::Native, Self::Native) => true,
            (Self::Web(a), Self::Web(b)) => a.image.id == b.image.id,
            _ => false,
        }
    }

    fn is_web(&self) -> bool {
        matches!(self, Self::Web(_) | Self::Placeholder)
    }

    pub(super) fn is_colorless(&self) -> bool {
        matches!(self, Self::Web(picture) if picture.last_row_color.is_none())
    }
}

#[derive(Clone)]
pub(super) struct Frame {
    pub body: Body,
    pub(super) pan_left: f32,
    pub(super) pan_focused: bool,
    panning: bool,
    offer_wide: bool,
    pub(super) selected_wide: bool,
    pub outgoing: Option<Body>,
    pub body_alpha: [f32; 2],
    pub height_progress: f32,
    fading: bool,
    pub leaving_clipped: bool,
    pub renderer_painted: Option<Rc<Cell<Option<Instant>>>>,
    pub body_paint: Option<(Rc<Cell<Option<BodyPaint>>>, BodyPaint)>,
    pub snapshot_geometry: Rc<Cell<Option<(f32, f32)>>>,
    pub continuation: Option<crate::scroll_anchor::Continuation>,
    pub preparing_continuation: bool,
    pub continuation_batch: Option<ContinuationBatch>,
    warming_native: bool,
    pub prompt: Option<PromptFrame>,
    pub web_tag: Option<f32>,
    pub web_capable: bool,
    pub pending_tag: f32,
    pending_tag_fading: bool,
    pub height: Option<Rc<Cell<Option<f32>>>>,
    pub from_height: Option<f32>,
    pub placeholder_height: f32,
    placeholder_resizing: bool,
    pub image_consent: bool,
    blocked_tile_alpha: f32,
    pub blocked_native_fade: bool,
    reallow_caption: Option<(bool, f32)>,
    pub steady_images: bool,
    native_images: Option<native_images::Frame>,
    pub native_probes: Option<crate::scroll_anchor::NativeBodyProbes>,
    pub web_probes: Option<crate::scroll_anchor::WebBodyProbes>,
}

impl Frame {
    pub(super) fn view_action(&self, width: f32) -> Option<&'static str> {
        if self.selected_wide {
            return Some(SIMPLE_VIEW);
        }
        match &self.body {
            Body::Web(picture)
                if !picture.clipped && (picture.wide || width < 0.8 * picture.css_width) =>
            {
                Some(SIMPLE_VIEW)
            }
            Body::Native if self.offer_wide => Some(WIDE_VIEW),
            _ => None,
        }
    }

    /// Keep the rendered layers without measuring or warming a frozen copy.
    pub(super) fn retained(&self) -> Self {
        Self {
            renderer_painted: None,
            continuation: None,
            continuation_batch: None,
            height: None,
            native_probes: None,
            web_probes: None,
            ..self.clone()
        }
    }

    /// Compare the HTML state a settled search preview can draw.
    pub(super) fn same_preview(&self, other: &Self) -> bool {
        let pictures = |frame: &Self| {
            frame
                .native_images
                .as_ref()
                .and_then(|images| images.pictures.as_ref())
                .map(Arc::as_ptr)
        };
        let same_outgoing = match (&self.outgoing, &other.outgoing) {
            (Some(body), Some(other)) => body.same_as(other),
            (None, None) => true,
            _ => false,
        };
        self.body.same_as(&other.body)
            && same_outgoing
            && self.pan_left == other.pan_left
            && self.offer_wide == other.offer_wide
            && self.selected_wide == other.selected_wide
            && self.web_tag == other.web_tag
            && self.web_capable == other.web_capable
            && self.pending_tag == other.pending_tag
            && self.placeholder_height == other.placeholder_height
            && self.image_consent == other.image_consent
            && self.blocked_tile_alpha == other.blocked_tile_alpha
            && self.blocked_native_fade == other.blocked_native_fade
            && self.reallow_caption == other.reallow_caption
            && pictures(self) == pictures(other)
            && self
                .prompt
                .as_ref()
                .map(|prompt| (&prompt.incoming, prompt.raster_limited, prompt.height))
                == other
                    .prompt
                    .as_ref()
                    .map(|prompt| (&prompt.incoming, prompt.raster_limited, prompt.height))
    }

    pub(super) fn has_continuation_row(&self) -> bool {
        std::iter::once(&self.body)
            .chain(&self.outgoing)
            .any(|body| matches!(body, Body::Web(picture) if picture.clipped))
    }

    pub(super) fn native_caption_is_blocked(&self) -> bool {
        self.blocked_native_fade || self.reallow_caption.is_some_and(|(blocked, _)| blocked)
    }

    pub(super) fn native_image_frame(&self) -> Option<crate::render::RemoteImageFrame<'_>> {
        let images = self.native_images.as_ref()?;
        if self.native_caption_is_blocked() {
            return Some(crate::render::RemoteImageFrame {
                pictures: None,
                prior: None,
                progress: self
                    .reallow_caption
                    .map_or(self.blocked_tile_alpha, |(_, alpha)| alpha),
                caption_opacity: u8::MAX,
                loading: false,
                handoff: None,
            });
        }
        let progress = self.prompt.as_ref().map_or(images.progress, |prompt| {
            if !self.image_consent
                && caption_arrives_blocked(
                    prompt.incoming.as_ref(),
                    prompt.outgoing.iter().map(|(prompt, _)| prompt),
                )
            {
                motion::lerp(motion::ARRIVE_FROM, 1., prompt.progress)
            } else {
                images.progress
            }
        });
        let progress = if self.image_consent {
            progress
        } else {
            progress * self.blocked_tile_alpha
        };
        Some(crate::render::RemoteImageFrame {
            pictures: images.pictures.as_deref(),
            prior: images.prior.as_deref(),
            progress,
            caption_opacity: self
                .reallow_caption
                .map_or(u8::MAX, |(_, alpha)| (alpha * 255.).round() as u8),
            loading: images.loading,
            handoff: None,
        })
    }

    pub(super) fn body_animating(&self) -> bool {
        self.height_progress < 1.0 || self.placeholder_resizing || self.image_animating()
    }

    pub(super) fn opening_web(&self) -> bool {
        self.renderer_painted.is_some()
            && matches!(
                (&self.outgoing, &self.body),
                (Some(Body::Placeholder | Body::StoredText), Body::Web(_))
            )
    }

    pub(super) fn owns_body(&self) -> bool {
        !matches!(self.body, Body::Native)
            || self.outgoing.is_some()
            || self.body_alpha[1] < 1.
            || self.continuation.is_some()
    }

    fn image_animating(&self) -> bool {
        self.reallow_caption.is_some()
            || self
                .native_images
                .as_ref()
                .is_some_and(|images| images.progress < 1.)
    }

    pub(super) fn animating(&self) -> bool {
        self.panning
            || self.image_animating()
            || self.warming_native
            || self.fading
            || self.pending_tag_fading
            || self.placeholder_resizing
            || self
                .prompt
                .as_ref()
                .is_some_and(|prompt| prompt.progress < 1.0)
    }
}

pub(super) const SIMPLE_VIEW: &str = "Simple view";
pub(super) const WIDE_VIEW: &str = "Wide view";

#[derive(Clone)]
pub(super) struct PromptFrame {
    raster_limited: bool,
    incoming: Option<Prompt>,
    incoming_alpha: f32,
    outgoing: Vec<(Prompt, f32)>,
    observe_visibility: Option<Rc<Cell<Option<bool>>>>,
    height: f32,
    progress: f32,
}

#[derive(Clone, PartialEq, Eq)]
enum Prompt {
    Blocked {
        verified: bool,
    },
    Loading {
        verified: bool,
        always: bool,
    },
    Retrying,
    AllowedOnce {
        verified: bool,
    },
    AllowedSender,
    Native {
        always: bool,
    },
    RasterTooLarge {
        always: bool,
        load_images: bool,
    },
    WideRasterTooLarge {
        always: bool,
    },
    NativeUnavailable {
        verified: bool,
        always: bool,
        failure: remote_images::UnavailableImages,
        retried: bool,
    },
    Unavailable {
        verified: bool,
        always: bool,
        images: bool,
        failure: Option<remote_images::UnavailableImages>,
    },
}

pub(super) fn sender_address(address: &str) -> Option<String> {
    let (local, domain) = address.rsplit_once('@')?;
    if address.len() > 254
        || local.is_empty()
        || local.len() > 64
        || domain.is_empty()
        || local.contains('@')
        || address
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
        || !domain
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'))
    {
        return None;
    }
    Some(format!("{local}@{}", domain.to_ascii_lowercase()))
}

fn retire_images(images: impl IntoIterator<Item = Arc<gpui::RenderImage>>, app: &mut gpui::App) {
    let images: Vec<_> = images.into_iter().collect();
    if !images.is_empty() {
        // The active window is temporarily taken out of App during paint
        // and input. Release its textures after the window is restored.
        app.defer(move |app| {
            for image in images {
                app.drop_image(image, None);
            }
        });
    }
}

impl Reader {
    pub(super) fn new(reading: ReadingDefaults) -> Self {
        Self {
            reading,
            ..Self::default()
        }
    }

    pub(super) fn key_started(&mut self, now: Instant) {
        self.last_key = Some(now);
    }

    pub(super) fn open_thread(
        &mut self,
        messages: &[ConvMessage],
        motion: Motion,
        real: Instant,
        cx: &mut Context<Inbox>,
    ) -> bool {
        self.opening = None;
        if !motion.enabled() {
            return false;
        }
        let cards: HashSet<_> = messages.iter().rev()
            .filter(|message| message.expanded)
            .take(4)
            .filter(|message| matches!(&message.rich, Rich::Html(body)
                if body.web.source_bytes() <= webview::LARGE_HTML_BYTES && self.prefers_message_web(message)))
            .map(|message| message.id.clone())
            .collect();
        if cards.is_empty() {
            return false;
        }
        self.opening = Some(Opening {
            started: real,
            cards,
            has_layout: false,
        });
        cx.spawn(async move |this, cx| {
            let executor = cx.background_executor().clone();
            for deadline in [real + THREAD_HOLD, real + SNAPSHOT_BATCH] {
                executor
                    .timer(deadline.saturating_duration_since(Instant::now()))
                    .await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }
        })
        .detach();
        true
    }

    pub(super) fn holding_arrival(&self, real: Instant) -> bool {
        self.opening
            .as_ref()
            .is_some_and(|open| real.saturating_duration_since(open.started) < THREAD_HOLD)
    }

    pub(super) fn release_opening(&mut self) {
        self.opening = None;
    }

    fn known_sender(&self, address: Option<&str>) -> (Option<bool>, bool) {
        address
            .and_then(|sender| self.preferences.get(sender).copied())
            .unwrap_or_default()
    }

    fn verified(&self, body: &HtmlBody, sender: Option<&str>) -> bool {
        self.trusted_delivery
            && sender.is_some()
            && body
                .sender_attestation
                .as_deref()
                .and_then(sender_address)
                .as_deref()
                == sender
    }

    fn once(&self, message: &ConvMessage, body: &HtmlBody) -> bool {
        self.allowed_once
            .get(&message.id)
            .is_some_and(|(_, mail)| Weak::ptr_eq(mail, &Arc::downgrade(&body.web)))
    }

    fn key(
        &self,
        message: &ConvMessage,
        body: &HtmlBody,
        theme: &Theme,
        width: i32,
        folds_open: bool,
    ) -> Key {
        let sender = sender_address(&message.email);
        let images = (body.web.has_remote_images() || !body.remote_images.is_empty())
            && (self.once(message, body)
                || self.verified(body, sender.as_deref())
                    && self.known_sender(sender.as_deref()).1);
        let scheme = if theme.is_light() { "light" } else { "dark" };
        let (scheme, background) = body.web.appearance(scheme, theme.surface);
        let background = body.web.has_author_colors().then_some(background);
        let wide = self.showing_wide(&message.id, body);
        let paper = paper_width(body, width as f32, theme.ui_px, wide).round() as i32;
        Key {
            id: message.id.clone(),
            sender,
            mail: body.web.clone(),
            width: paper,
            viewport_width: (paper != width).then_some(width),
            scheme,
            background,
            text: (!body.web.has_author_colors()).then(|| WebTextStyle {
                family: theme.ui_family.clone(),
                size: theme.ui_px,
                foreground: theme.foreground,
                link: crate::theme::ensure_all(
                    theme.accent,
                    &[theme.background, theme.surface],
                    crate::theme::LINK_TEXT_CONTRAST,
                ),
                border: theme.border,
                inset: body.suggested == RenderMode::Web,
            }),
            images,
            output: WebOutput {
                wide,
                scale: self.device_scale.max(1.),
            },
            folds_open: background.is_none() && folds_open && body.folded.has_folds(),
        }
    }

    fn can_snapshot(body: &HtmlBody, folds_open: bool) -> bool {
        folds_open
            || !body.folded.has_folds()
            || body.web.has_author_colors()
            || body.web.mapped_history()
    }

    fn prefers_web(&self, id: &str, sender: Option<&str>, body: &HtmlBody) -> bool {
        !self.show_native_for.contains(id)
            && (self.showing_wide(id, body)
                || self
                    .show_web_for
                    .get(id)
                    .is_some_and(|mail| Weak::ptr_eq(mail, &Arc::downgrade(&body.web)))
                || self
                    .known_sender(sender)
                    .0
                    .unwrap_or(self.reading.web_view_for_bulk && body.suggested == RenderMode::Web))
    }

    fn showing_wide(&self, id: &str, body: &HtmlBody) -> bool {
        self.wide_for
            .get(id)
            .is_some_and(|mail| Weak::ptr_eq(mail, &Arc::downgrade(&body.web)))
    }

    pub(super) fn close_thread(&mut self) {
        self.image_feedback = None;
        self.image_downloads.cancel_unshown(|_| false);
        self.native_images.cancel();
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.key.images)
        {
            self.pending = None;
        }
        self.show_native_for.clear();
        self.wide_for.clear();
        self.pans.clear();
        self.pan_focus = None;
        self.continue_at.clear();
    }

    pub(super) fn settle_pans(&mut self) {
        for pan in self.pans.values_mut() {
            pan.settle();
        }
    }

    pub(super) fn pan_focused(&self) -> bool {
        self.pan_focus
            .as_ref()
            .and_then(|id| self.pans.get(id))
            .is_some_and(pan::Pan::can_pan)
    }

    pub(super) fn pan_key(&mut self, key: KeyId) -> Option<Action> {
        let focused = self.pan_focused();
        match key {
            KeyId::Char('h') if focused => Some(Action::PanWebLeft),
            KeyId::Char('l') if focused => Some(Action::PanWebRight),
            KeyId::Left
            | KeyId::Right
            | KeyId::Up
            | KeyId::Down
            | KeyId::Char('j' | 'k' | '0'..='9')
            | KeyId::Ctrl('d' | 'u') => None,
            _ => {
                self.pan_focus = None;
                None
            }
        }
    }

    pub(super) fn pan_scroll_key(&self, key: KeyId) -> KeyId {
        match (self.pan_focused(), key) {
            (true, KeyId::Char('j')) => KeyId::Down,
            (true, KeyId::Char('k')) => KeyId::Up,
            _ => key,
        }
    }

    pub(super) fn interrupt_continuation(&mut self) {
        for (id, _) in self.continue_at.drain() {
            if self.shown.get(&id).is_some_and(|shown| shown.body.is_web()) {
                self.show_native_for.remove(&id);
            }
        }
    }

    fn continuation_position(
        &self,
        id: &str,
        viewport: gpui::Bounds<gpui::Pixels>,
        line_height: f32,
    ) -> Option<(f32, Option<Arc<str>>)> {
        let shown = self.shown.get(id)?;
        let Body::Web(picture) = &shown.body else {
            return None;
        };
        if !picture.clipped {
            return None;
        }
        let (top, height) = shown.snapshot_geometry.get()?;
        let row_top = top + height;
        if f32::from(viewport.bottom()) < row_top
            || f32::from(viewport.top()) >= row_top + crate::render::CLIP_NOTICE_HEIGHT
        {
            return None;
        }
        let snapshot_fraction =
            (1. - (crate::render::CLIP_FADE_HEIGHT + line_height) / height).clamp(0., 1.);
        Some((
            snapshot_fraction * webview::SNAPSHOT_HEIGHT_LIMIT as f32 / picture.document_height,
            picture.resume_heading.clone(),
        ))
    }

    fn continue_in_native(
        &mut self,
        id: &str,
        mail: &Arc<WebMail>,
        (fraction, heading): (f32, Option<Arc<str>>),
        requested: Instant,
    ) {
        self.continue_at.insert(
            id.to_owned(),
            ContinueAt {
                fraction,
                heading,
                mail: Arc::downgrade(mail),
                acknowledged: false,
                requested,
                loading: false,
            },
        );
        self.show_native_for.insert(id.to_owned());
    }

    fn clear_native_override(&mut self, id: &str) {
        self.show_native_for.remove(id);
        self.continue_at.remove(id);
    }

    fn show_web(&mut self, id: String, body: &HtmlBody) {
        self.clear_native_override(&id);
        self.show_web_for.retain(|_, mail| mail.strong_count() > 0);
        self.show_web_for.insert(id, Arc::downgrade(&body.web));
    }

    pub(super) fn prefers_message_web(&self, message: &ConvMessage) -> bool {
        match &message.rich {
            Rich::PendingWeb => true,
            Rich::Html(body) => {
                self.prefers_web(&message.id, sender_address(&message.email).as_deref(), body)
            }
            _ => false,
        }
    }

    fn entry(&self, key: &Key) -> Option<&Cached> {
        self.cache
            .iter()
            .find(|cached| cached.matches_snapshot(key))
    }

    fn view_toggle(&self, key: &Key, waiting_for_web: bool) -> ViewToggle {
        if let Some(entry) = self
            .entry(key)
            .or_else(|| self.cache.iter().find(|cached| cached.same_raster(key)))
        {
            return if entry.overflow == Some(RenderError::TooWide) {
                ViewToggle::Wide
            } else {
                ViewToggle::Switch
            };
        }
        if !waiting_for_web
            && let Some(shown) = self.shown.get(&key.id)
            && Weak::ptr_eq(&shown.mail, &Arc::downgrade(&key.mail))
            && let Some(overflow) = &shown.native_overflow
            && overflow.width == key.viewport_width()
            && overflow.output == key.output
            && overflow.text == key.text
        {
            return if overflow.too_wide {
                ViewToggle::Wide
            } else {
                ViewToggle::Switch
            };
        }
        match key.snapshot_height() {
            Err(WebHeightLimit::Width) => ViewToggle::Wide,
            // Wait for WebKit's raster check without changing the sender's preference.
            Err(WebHeightLimit::ClippedWidth) if waiting_for_web => ViewToggle::WaitForSnapshot,
            _ => ViewToggle::Switch,
        }
    }

    fn image(&self, key: &Key) -> Option<(Snapshot, Key)> {
        self.entry(key)
            .and_then(|cached| Some((cached.picture.clone()?, cached.key.clone())))
    }

    pub(super) fn refresh_sender_preferences(
        &mut self,
        preferences: HashMap<String, (Option<bool>, bool)>,
        cx: &mut Context<Inbox>,
    ) {
        let previous = std::mem::replace(&mut self.preferences, preferences);
        for (sender, (_, allowed)) in previous {
            if allowed && !self.known_sender(Some(&sender)).1 {
                self.revoke_sender_images(&sender, cx);
            }
        }
    }

    fn revoke_sender_images(&mut self, sender: &str, cx: &mut Context<Inbox>) {
        self.allowed_once
            .retain(|_, (address, _)| address.as_deref() != Some(sender));
        self.evict_sender(sender, cx);
    }

    fn evict_sender(&mut self, sender: &str, cx: &mut Context<Inbox>) {
        self.image_downloads.revoke(sender);
        self.native_images.evict_sender(sender, cx);
        if self.pending.as_ref().is_some_and(|pending| {
            pending.key.images && pending.key.sender.as_deref() == Some(sender)
        }) {
            self.pending = None;
        }
        for shown in self
            .shown
            .values_mut()
            .filter(|shown| shown.image_consent && shown.sender.as_deref() == Some(sender))
        {
            let blocked = shown.picture_key.as_ref().and_then(|key| {
                let key = Key {
                    images: false,
                    ..key.clone()
                };
                let cached = self
                    .cache
                    .iter()
                    .find(|cached| cached.matches_snapshot(&key))?;
                Some((cached.picture.clone()?, cached.key.clone()))
            });
            shown.revoke_images(blocked);
        }
        let mut retired = Vec::new();
        self.cache.retain(|cached| {
            let remove = cached.key.images && cached.key.sender.as_deref() == Some(sender);
            if remove && let Some(picture) = &cached.picture {
                retired.push(picture.image.clone());
            }
            !remove
        });
        retire_images(retired, cx);
    }

    fn retry_images(&mut self, id: &str, images: bool) {
        if images {
            self.image_downloads.retry(id);
            self.native_images.retry(id);
        }
        self.cache.retain(|cached| {
            let retry = cached.key.id == id
                && cached.key.images == images
                && (cached.picture.is_none() || cached.image_failure.is_some());
            if retry && let Some(picture) = &cached.picture {
                self.retired.push(picture.image.clone());
            }
            !retry
        });
    }

    fn prune_cache(&mut self, wanted: &[Key], mut release: impl FnMut(Arc<gpui::RenderImage>)) {
        self.retired.retain(|image| {
            let held = self.shown.values().any(|shown| shown.holds(image));
            if !held {
                release(image.clone());
            }
            held
        });
        while self.cache.len() > CACHE_SIZE {
            let evict = self.cache.iter().position(|cached| {
                !wanted.iter().any(|key| cached.matches_snapshot(key))
                    && cached.picture.as_ref().is_none_or(|picture| {
                        !self.shown.values().any(|shown| shown.holds(&picture.image))
                    })
            });
            let Some(evict) = evict else { break };
            if let Some(picture) = self.cache.remove(evict).and_then(|cached| cached.picture) {
                release(picture.image);
            }
        }
    }

    pub(super) fn stop(&mut self) {
        self.image_feedback = None;
        self.image_downloads.cancel_unshown(|_| false);
        self.native_images.cancel();
        self.pending = None;
        self.shown.clear();
        self.release_opening();
    }

    fn follow_image_action(&mut self, id: &str, mail: &Arc<WebMail>) {
        self.image_feedback = Some(ImageFeedback {
            id: id.to_owned(),
            mail: Arc::downgrade(mail),
            banner_visible: Rc::default(),
            failure_until: Rc::default(),
        });
    }

    pub(super) fn image_notice(
        &mut self,
        session: &Session,
        frames: &mut HashMap<String, Frame>,
        now: Instant,
        cx: &mut Context<Inbox>,
    ) -> Option<ImageNotice> {
        let feedback = self.image_feedback.take()?;
        if !session.messages.iter().any(|message| {
            message.expanded
                && matches!(&message.rich, Rich::Html(body) if feedback.matches(&message.id, &body.web))
        }) {
            return None;
        }
        let frame = frames
            .get_mut(&feedback.id)
            .filter(|frame| frame.image_consent)?;
        let prompt = frame.prompt.as_mut()?;
        let offscreen = feedback.banner_visible.get() == Some(false);
        let mut failure_paint = None;
        let toast = match prompt.incoming.as_ref()? {
            Prompt::Loading { .. } => Toast::plain("Loading images…", false),
            Prompt::Retrying => Toast::plain("Retrying images…", false),
            prompt => {
                let (failure, retried) = match prompt {
                    Prompt::NativeUnavailable {
                        failure, retried, ..
                    } => (failure, *retried),
                    Prompt::Unavailable {
                        failure: Some(failure),
                        ..
                    } => (failure, false),
                    _ => return None,
                };
                let until = feedback.failure_until.get();
                if until.is_some_and(|until| until <= now) {
                    return None;
                }
                if offscreen && until.is_none() {
                    failure_paint = Some(ImageFailurePaint {
                        until: feedback.failure_until.clone(),
                        inbox: cx.weak_entity(),
                    });
                }
                let label = failure.native_label(true, retried);
                let retry = (failure.retryable()
                    && reading_key_target(session) == Some(feedback.id.as_str()))
                .then(|| reading_binding(&session.keymap, Action::AllowMessageImages))
                .flatten();
                match retry {
                    Some(key) => Toast::with_hint(label, key, " to retry"),
                    None => Toast::plain(label, false),
                }
            }
        };
        prompt.observe_visibility = Some(feedback.banner_visible.clone());
        self.image_feedback = Some(feedback);
        offscreen.then_some(ImageNotice {
            toast,
            failure_paint,
        })
    }

    pub(super) fn awaiting_snapshot(&self) -> bool {
        self.pending.is_some()
    }

    pub(super) fn awaiting_body_assets(&self) -> bool {
        self.awaiting_snapshot() || self.native_images.awaiting()
    }

    pub(super) fn awaiting_snapshot_links(&self) -> bool {
        self.awaiting_snapshot()
            || self.shown.values().any(|shown| {
                matches!(shown.body, Body::Placeholder | Body::StoredText)
                    || shown.body.is_web() && shown.outgoing.is_some()
            })
    }

    pub(super) fn release(&mut self, app: &mut gpui::App) {
        self.image_downloads = Default::default();
        self.native_images.release(app);
        self.pending.take();
        self.shown.clear();
        self.native_columns.clear();
        retire_images(
            self.cache
                .drain(..)
                .filter_map(|cached| cached.picture.map(|picture| picture.image))
                .chain(self.retired.drain(..)),
            app,
        );
    }

    fn start(&mut self, key: Key, cx: &mut Context<Inbox>) {
        self.start_with(key, cx, webview::render);
    }

    fn snapshot_pending(&self, key: &Key) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            pending.key.matches_snapshot(key) && pending.key.output == key.output
        })
    }

    fn start_with<F: Future<Output = webview::RenderResult> + 'static>(
        &mut self,
        key: Key,
        cx: &mut Context<Inbox>,
        render: impl FnOnce(WebRequest) -> F + 'static,
    ) {
        if self.snapshot_pending(&key) {
            return;
        }
        self.pending = None;
        let allowed = Arc::new(AtomicBool::new(key.images));
        let permission = allowed.clone();
        let download = self.image_downloads.job(&key);
        let fetch = key.clone();
        let install = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let width = fetch.width;
            let viewport_width = fetch.viewport_width;
            let background = fetch.background;
            let output = fetch.output;
            if fetch.mail.has_grouped_layouts() {
                let mail = fetch.mail.clone();
                let viewport = fetch.viewport_width();
                if cx
                    .background_spawn(async move { mail.prepare_width(viewport) })
                    .await
                {
                    // Reserve the corrected height before any image download.
                    let _ = this.update(cx, |_, cx| cx.notify());
                }
            }
            let (html, image_failure) = cx
                .background_spawn(async move {
                    if let Some(download) = download {
                        let (html, result) = remote_images::inline_page(
                            &fetch.mail,
                            fetch.scheme,
                            fetch.text.as_ref(),
                            &download,
                            || permission.load(Ordering::Acquire),
                        )
                        .await;
                        (html, result.err())
                    } else {
                        (
                            fetch
                                .mail
                                .page_with_style(fetch.scheme, fetch.text.as_ref(), |_| None),
                            None,
                        )
                    }
                })
                .await;
            let picture = render(WebRequest {
                html,
                width,
                viewport_width,
                background,
                output,
            })
            .await;
            let _ = this.update(cx, |inbox, cx| {
                let reader = &mut inbox.web_mail;
                if reader
                    .pending
                    .as_ref()
                    .is_none_or(|pending| pending.key != install)
                {
                    return;
                }
                reader.pending = None;
                let (picture, overflow) = match picture {
                    Ok(picture) => (picture, None),
                    Err(RenderError::Superseded) => {
                        cx.notify();
                        return;
                    }
                    Err(error) => (None, Some(error)),
                };
                if let Some(log) = &inbox.frames {
                    if overflow.is_some() {
                        log.borrow_mut().note("web_too_wide", 1.0);
                    } else if picture.is_some() {
                        log.borrow_mut().note("web_snapshot", 1.0);
                    }
                }
                reader.cache.push_back(Cached {
                    key: install,
                    picture,
                    overflow,
                    image_failure,
                });
                cx.notify();
            });
        });
        self.pending = Some(Pending {
            key,
            allowed,
            _task: task,
        });
    }

    fn snapshot_key(&self, message: &ConvMessage, theme: &Theme, width: i32) -> Option<Key> {
        let Rich::Html(body) = &message.rich else {
            return None;
        };
        (self.prefers_message_web(message) && Self::can_snapshot(body, false))
            .then(|| self.key(message, body, theme, width, false))
    }

    pub(super) fn prefetch(
        &mut self,
        message: Option<&ConvMessage>,
        theme: &Theme,
        width: f32,
        cx: &mut Context<Inbox>,
    ) {
        self.shown.clear();
        self.image_downloads.cancel_unshown(|_| false);
        self.native_images.cancel();
        let width = width.round().clamp(1., 1600.) as i32;
        let key = message
            .and_then(|message| self.snapshot_key(message, theme, width))
            .map(|key| Key {
                images: false,
                ..key
            });
        let keys: Vec<_> = key.into_iter().collect();
        self.request_snapshot(&keys, cx);
        self.prune_cache(&keys, |image| retire_images([image], cx));
    }

    fn next_snapshot<'a>(&self, keys: &'a [Key]) -> Option<&'a Key> {
        // A failed entry is available for explicit Retry. Keep servicing
        // subsequent cards without asking WebKit to repeat the failed load.
        keys.iter().find(|key| self.entry(key).is_none())
    }

    fn request_snapshot(&mut self, keys: &[Key], cx: &mut Context<Inbox>) {
        if let Some(key) = self.next_snapshot(keys) {
            self.start(key.clone(), cx);
        } else {
            self.pending = None;
        }
    }

    pub(super) fn has_frames(&self) -> bool {
        !self.shown.is_empty()
    }

    pub(super) fn previous_frames(&self, now: Instant) -> HashMap<String, Frame> {
        self.shown
            .iter()
            .map(|(id, shown)| (id.clone(), shown.frame(now)))
            .collect()
    }

    pub(super) fn frames(
        &mut self,
        messages: &[ConvMessage],
        (cursor, visible, folds_open): (Option<usize>, &[bool], &HashSet<String>),
        theme: &Theme,
        width: f32,
        (motion, now, real): (Motion, Instant, Instant),
        cx: &mut Context<Inbox>,
    ) -> HashMap<String, Frame> {
        let Some(cursor) = cursor else {
            // The list selection has moved, but the store hasn't returned its
            // conversation yet. Keep the previous reader and its native
            // download intact until the replacement actually arrives.
            self.pending = None;
            return self.previous_frames(now);
        };
        let card_width = width;
        let width = card_width.round().clamp(1., 1600.) as i32;
        if self.pan_focus.as_deref() != messages.get(cursor).map(|message| message.id.as_str()) {
            self.pan_focus = None;
        }
        let mut native_keys = Vec::new();
        let mut queue: Vec<_> = messages
            .iter()
            .enumerate()
            .filter(|(_, message)| message.expanded)
            .filter_map(|(index, message)| {
                let Rich::Html(body) = &message.rich else {
                    return None;
                };
                let open = folds_open.contains(&message.id);
                let key = self.key(message, body, theme, width, open);
                if !Self::can_snapshot(body, open)
                    || !self.prefers_web(&key.id, key.sender.as_deref(), body)
                {
                    if self.once(message, body) {
                        native_keys.push(key);
                    }
                    return None;
                }
                Some((
                    index != cursor,
                    !visible.get(index).copied().unwrap_or(false),
                    index,
                    key,
                ))
            })
            .collect();
        queue.sort_by_key(|(other, unseen, index, _)| (*other, *unseen, *index));
        let mut keys: Vec<_> = queue.into_iter().map(|(_, _, _, key)| key).collect();
        self.request_snapshot(&keys, cx);
        if let Some(open) = &mut self.opening
            && !open.has_layout
            && visible.contains(&true)
        {
            open.has_layout = true;
            open.cards.retain(|id| {
                messages
                    .iter()
                    .zip(visible)
                    .enumerate()
                    .any(|(index, (message, visible))| {
                        *id == message.id && (*visible || index == cursor)
                    })
            });
        }
        if self.opening.as_ref().is_some_and(|open| {
            real.saturating_duration_since(open.started) >= SNAPSHOT_BATCH
                || keys
                    .iter()
                    .filter(|key| open.cards.contains(&key.id))
                    .all(|key| self.entry(key).is_some())
        }) {
            self.release_opening();
        }
        for shown in self.shown.values() {
            if let (Some(key), Body::Web(picture), None) =
                (&shown.picture_key, &shown.body, shown.fade)
            {
                let width = picture.slot_width(key.viewport_width() as f32);
                let height = picture.display_height(width)
                    + if picture.clipped {
                        crate::render::CLIP_NOTICE_HEIGHT
                    } else {
                        0.
                    };
                if let Some(measured) = self
                    .measured
                    .iter_mut()
                    .find(|measured| measured.matches(key))
                {
                    measured.height = height;
                } else {
                    if self.measured.len() == MEASURED_HEIGHTS {
                        self.measured.pop_front();
                    }
                    self.measured.push_back(MeasuredHeight {
                        id: key.id.clone(),
                        mail: Arc::downgrade(&key.mail),
                        width: key.viewport_width(),
                        images: key.images,
                        output: key.output,
                        text: key.text.clone(),
                        height,
                    });
                }
            }
        }
        let mut frames = HashMap::new();
        let mut native_requests = Vec::new();
        let mut consented = HashSet::new();
        let idle = self
            .last_key
            .is_none_or(|key| real.saturating_duration_since(key) >= WRAP_INPUT_GRACE);
        for (index, message) in messages
            .iter()
            .enumerate()
            .filter(|(_, message)| message.expanded)
        {
            let Rich::Html(body) = &message.rich else {
                continue;
            };
            let open = folds_open.contains(&message.id);
            let key = self.key(message, body, theme, width, open);
            if key.images {
                consented.insert(message.id.as_str());
            }
            let web_capable = Self::can_snapshot(body, open);
            let web = web_capable && self.prefers_web(&key.id, key.sender.as_deref(), body);
            let grouped = self
                .opening
                .as_ref()
                .is_some_and(|open| open.cards.contains(&key.id));
            let entry = web.then(|| self.entry(&key)).flatten();
            let waiting_for_web = web && entry.is_none();
            let waiting_for_web_images =
                waiting_for_web && key.images && key.mail.has_remote_images();
            let snapshot_loading_images = waiting_for_web_images && self.snapshot_pending(&key);
            let web_retry = web
                .then(|| self.retry_until(&key))
                .flatten()
                .filter(|until| real < *until || entry.is_none());
            let overflow = entry.and_then(|entry| entry.overflow);
            let raster_limited = web
                && !key.output.wide
                && entry.map_or_else(
                    || {
                        self.shown
                            .get(&key.id)
                            .and_then(|shown| shown.raster_limit.as_ref())
                            .is_some_and(|prior| {
                                prior.output == key.output && prior.same_raster(&key)
                            })
                            || self.cache.iter().any(|cached| {
                                cached.overflow == Some(RenderError::TooLarge)
                                    && cached.same_raster(&key)
                            })
                    },
                    |entry| entry.overflow == Some(RenderError::TooLarge),
                );
            let too_wide = overflow == Some(RenderError::TooWide);
            let failed = web_retry.is_none() && entry.is_some_and(|entry| entry.picture.is_none());
            // A cached blocked page would replace pictures the reader can
            // already see. Keep the consented native body until Web is ready.
            let hold_native_images = web
                && key.images
                && entry.is_none()
                && self.native_images.has_pictures(&key)
                && self.shown.get(&key.id).is_some_and(|shown| {
                    matches!(shown.body, Body::Native)
                        && Weak::ptr_eq(&shown.mail, &Arc::downgrade(&key.mail))
                });
            let image = (web && !failed && !grouped && web_retry.is_none())
                .then(|| self.image(&key))
                .flatten();
            let large = key.mail.source_bytes() > webview::LARGE_HTML_BYTES;
            let estimate = if web && !failed && image.is_none() {
                if let Some(measured) = self.measured.iter().find(|measured| measured.matches(&key))
                {
                    Some(Ok(measured.height))
                } else {
                    Some(key.snapshot_height().map(|height| {
                        if height >= webview::SNAPSHOT_HEIGHT_LIMIT as f32 {
                            height + crate::render::CLIP_NOTICE_HEIGHT
                        } else {
                            height.max(48.)
                        }
                    }))
                }
            } else {
                None
            };
            let placeholder_height = estimate.and_then(Result::ok);
            let predicted_fallback = web
                && !key.output.wide
                && entry.is_none()
                && image.is_none()
                && placeholder_height.is_none();
            // A predicted width fallback lays out the actual native body at
            // the pane width while the worker confirms the document width.
            // An image fetch can outlast the initial renderer handoff.
            // Keep the message readable throughout that wait.
            let show_stored_text = large || waiting_for_web_images;
            let wait = placeholder_height.is_some() && !show_stored_text;
            let stored = placeholder_height.is_some() && show_stored_text;
            let check_native = !web && index == cursor && !key.output.wide;
            let offer_wide = !key.output.wide
                && (too_wide
                    || predicted_fallback && estimate == Some(Err(WebHeightLimit::Width))
                    || check_native && self.view_toggle(&key, false) == ViewToggle::Wide);
            let verified = self.verified(body, key.sender.as_deref());
            let always = verified && self.known_sender(key.sender.as_deref()).1;
            let width_fallback = overflow.is_some() || predicted_fallback;
            let native = !web
                || entry.is_some_and(|entry| entry.picture.is_none())
                || (width_fallback && self.native_images.has_download(&key));
            let has_native_images = !body.remote_images.is_empty();
            let native_consent = native && has_native_images && key.images;
            let visible = visible.get(index).copied().unwrap_or(false);
            if native_consent {
                native_requests.push((
                    index != cursor,
                    index == cursor || visible,
                    key.clone(),
                    &body.remote_images,
                ));
            }
            let retry_until = if native_consent {
                self.retry_until(&key)
                    .filter(|until| real < *until || self.native_images.needs_download(&key))
            } else {
                web_retry
            };
            let prompt = if too_wide && key.output.wide {
                Some(Prompt::WideRasterTooLarge { always })
            } else if overflow == Some(RenderError::TooLarge) && !native_consent {
                Some(Prompt::RasterTooLarge {
                    always,
                    load_images: has_native_images && !key.images,
                })
            } else if retry_until.is_some() {
                Some(Prompt::Retrying)
            } else if web && failed && !width_fallback {
                // Native images can still render in the fallback, and the
                // failure notice keeps the action to retry the web view.
                self.image_prompt(&key, true, verified, always)
            } else if hold_native_images {
                Some(self.native_images.prompt(&key, verified, always))
            } else if snapshot_loading_images && !native_consent {
                Some(Prompt::Loading { verified, always })
            } else if native_consent {
                Some(self.native_images.prompt(&key, verified, always))
            } else if width_fallback && has_native_images && key.images {
                Some(Prompt::Loading { verified, always })
            } else {
                self.image_prompt(&key, web && !width_fallback, verified, always)
            };

            let mail = Arc::downgrade(&key.mail);
            let initial = || {
                let picture = image.as_ref().map(|(image, _)| image.clone());
                let mut shown = Shown::new(mail.clone(), picture, wait, stored, prompt.clone());
                shown.sender.clone_from(&key.sender);
                shown
            };
            let shown = self
                .shown
                .entry(message.id.clone())
                .or_insert_with(&initial);
            if !Weak::ptr_eq(&shown.mail, &mail)
                || (shown.sender.is_some() && shown.sender != key.sender)
            {
                *shown = initial();
            } else if shown.sender.is_none() {
                // Learn the sender without dropping an existing raster.
                shown.sender.clone_from(&key.sender);
            }
            shown.web_capable = web_capable;
            if check_native
                && shown.native_overflow.as_ref().is_none_or(|prior| {
                    prior.width != key.viewport_width()
                        || prior.output != key.output
                        || prior.text != key.text
                        || prior.too_wide != offer_wide
                })
            {
                shown.native_overflow = Some(NativeOverflow {
                    width: key.viewport_width(),
                    output: key.output,
                    text: key.text.clone(),
                    too_wide: offer_wide,
                });
            }
            if self
                .continue_at
                .get(&message.id)
                .is_some_and(|resume| !Weak::ptr_eq(&resume.mail, &mail))
            {
                self.continue_at.remove(&message.id);
            }
            if web
                && has_native_images
                && key.images
                && !shown.image_consent
                && shown.blocked_web_tag.is_some()
                && matches!(shown.body, Body::Native)
            {
                shown.start_native_reallow_caption(motion, now);
            }
            if !web || !motion.enabled() || shown.reallow_caption(now).is_none() {
                shown.reallow_caption = None;
            }
            shown.native_images = has_native_images.then(|| {
                let mut images = self
                    .native_images
                    .frame(&key, key.images && (native || width_fallback));
                let leaving_loading_native = key.images
                    && image.is_some()
                    && (matches!(shown.body, Body::Native)
                        || matches!(shown.outgoing, Some(Body::Native)))
                    && shown
                        .native_images
                        .as_ref()
                        .is_some_and(|images| images.loading);
                images.loading |= waiting_for_web_images
                    && matches!(prompt, Some(Prompt::Loading { .. } | Prompt::Retrying))
                    || leaving_loading_native
                    || shown.reallow_caption.is_some();
                images
            });
            // If the blocked raster failed, let the offline text use the
            // old geometry once before releasing the anchor.
            if !web
                || failed
                    && shown
                        .revoke_scroll
                        .as_ref()
                        .is_some_and(|scroll| !scroll.needs_native_layout())
            {
                shown.revoke_scroll = None;
            }
            // The reader may find the column before allowing the image.
            if shown.revoke_scroll.is_some()
                || body.has_unsized_remote_images
                    && (key.images || body.track_blocked_table_position)
            {
                shown.native_position.get_or_insert_with(|| {
                    let column = if body.track_blocked_table_position {
                        self.native_columns
                            .entry(message.id.clone())
                            .or_default()
                            .clone()
                    } else {
                        Default::default()
                    };
                    crate::scroll_anchor::NativeBodyPosition::with_column(column)
                });
            }
            let resume = self.continue_at.get_mut(&message.id);
            let prewarm = index == cursor
                && visible
                && shown.outgoing.is_none()
                && shown.snapshot_geometry.get().is_some()
                && matches!(&shown.body, Body::Web(picture) if picture.clipped);
            let (warming, batch) = if resume.is_some() || prewarm {
                let first = resume.as_ref().is_some_and(|resume| !resume.acknowledged);
                // Prime wrapping while the clipped page is visible so the
                // continuation normally has a warm cache. Skip the first
                // snapshot paint and the first frame of a continuation.
                let may_wrap = idle && !first;
                let count = body.folded.document.blocks.len();
                let count = if resume.is_some() {
                    count
                } else {
                    count.min(MAX_PREFETCH_BLOCKS)
                };
                shown.prepare_native(width, theme, count, may_wrap)
            } else {
                (false, None)
            };
            if let Some(resume) = resume
                && matches!(shown.body, Body::Web(_))
            {
                let first = !std::mem::replace(&mut resume.acknowledged, true);
                if first || warming {
                    if first {
                        shown.finish_body_fade();
                    }
                    let mut frame = shown.frame(now);
                    resume.loading |= warming
                        && real.saturating_duration_since(resume.requested)
                            >= CONTINUATION_FEEDBACK;
                    frame.preparing_continuation = resume.loading;
                    frame.warming_native = first || batch.is_none();
                    frame.continuation_batch = batch;
                    frames.insert(message.id.clone(), frame);
                    continue;
                }
                self.wide_for.remove(&message.id);
            }
            if !key.mail.mapped_history()
                && shown
                    .picture_key
                    .as_ref()
                    .is_some_and(|prior| prior.folds_open && !key.folds_open)
            {
                // Use the native disclosure while the new page is prepared.
                // In particular, closing a fold immediately retires its ink.
                shown.body = Body::Native;
                shown.picture_key = None;
                shown.finish_body_fade();
            }
            // Finish an already visible offline handoff before swapping
            // its incoming raster. A fast request can otherwise discard
            // the still-visible native text underneath the blocked page.
            let image = image.filter(|(_, key)| {
                if !key.images && motion.enabled() && shown.restoring_native(now) {
                    // The visible offline text recovers before its blocked
                    // raster takes over.
                    return false;
                }
                !key.images
                    || !shown.replacing_blocked_tile()
                    || !shown
                        .picture_key
                        .as_ref()
                        .is_some_and(|prior| !prior.images)
                    || (shown.renderer_painted.is_none()
                        && shown.fade.is_none_or(|fade| !fade.running(now)))
            });
            let mut image_replacement = false;
            let blocking_web = web && !key.images && !failed && shown.blocked_web_tag.is_some();
            let next = if let Some((image, picture_key)) = image {
                image_replacement = picture_key.images
                    && shown
                        .picture_key
                        .as_ref()
                        .is_some_and(|prior| prior.same_page(&picture_key))
                    && matches!(&shown.body, Body::Web(old) if old.image.id != image.image.id);
                shown.picture_key = Some(picture_key);
                Body::Web(image)
            } else if web
                && !failed
                && shown.picture_key.as_ref().is_some_and(|picture| {
                    (!picture.images || key.images)
                        && (picture.same_raster(&key)
                            || picture.output.wide && key.output.wide
                            || waiting_for_web
                                && (!width_fallback
                                    || estimate == Some(Err(WebHeightLimit::ClippedWidth)))
                                && picture.same_raster_except_width(&key))
                })
            {
                // Keep the painted page while WebKit checks a resized
                // width, including an inconclusive clipped-height estimate.
                // An explicit image allow can also keep the blocked page.
                shown.body.clone()
            } else if blocking_web || shown.reallow_caption.is_some() {
                shown.body.clone()
            } else if (wait || stored) && !matches!(shown.body, Body::Native) {
                shown.picture_key = None;
                // The current native card can fade directly into its first
                // snapshot when the reader explicitly switches renderers.
                if wait {
                    Body::Placeholder
                } else {
                    Body::StoredText
                }
            } else {
                shown.picture_key = None;
                Body::Native
            };
            if let Some(height) = placeholder_height {
                shown.reserve_placeholder(height, motion, now);
            }
            shown.start_painted_fade(motion, now, real);
            if !blocking_web {
                shown.blocked_web_tag = None;
            }
            let blocked_wait =
                blocking_web && waiting_for_web && matches!(next, Body::Native | Body::StoredText);
            shown.pending_tag.update(
                !width_fallback
                    && (waiting_for_web_images && matches!(next, Body::Native) || blocked_wait),
                motion,
                now,
            );
            shown.update(next, prompt, web, motion, now);
            shown.raster_limit = raster_limited.then(|| key.clone());
            shown.retry_until = retry_until;
            shown.image_consent = key.images;
            let mut panning = false;
            let mut can_pan = false;
            if let Body::Web(picture) = &shown.body
                && picture.wide
            {
                let pan = self.pans.entry(message.id.clone()).or_default();
                pan.layout(card_width, picture.css_width, now);
                can_pan = pan.can_pan();
                (shown.pan_left, panning) = pan.drawn(now);
            }
            if (failed || matches!(shown.body, Body::Web(_)) && !can_pan)
                && self.pan_focus.as_deref() == Some(&message.id)
            {
                self.pan_focus = None;
            }
            let mut frame = shown.frame(now);
            if let Body::Web(picture) = &frame.body {
                if key.mail.has_remote_images() {
                    let position = shown.web_position.get_or_insert_with(Default::default);
                    frame.web_probes = Some(
                        position
                            .frame(
                                picture,
                                frame.outgoing.as_ref().and_then(|body| match body {
                                    Body::Web(picture) => Some(picture),
                                    _ => None,
                                }),
                                card_width,
                                image_replacement,
                                frame.height_progress,
                            )
                            .with_reader_line(key.text.as_ref().map(|text| {
                                let width = picture.slot_width(card_width);
                                px(fell_render::reader_line_height(text.size)
                                    * picture.display_width(width)
                                    / picture.css_width)
                            }))
                            .with_revocation(shown.revoke_scroll.clone()),
                    );
                    if frame.height_progress >= 1. {
                        shown.revoke_scroll = None;
                    }
                }
            } else if let Some(position) = &shown.web_position {
                position.clear();
            }
            frame.pan_focused = can_pan && self.pan_focus.as_deref() == Some(&message.id);
            frame.panning = panning;
            frame.offer_wide = offer_wide;
            frame.selected_wide = key.output.wide;
            frame.preparing_continuation = self
                .continue_at
                .get(&message.id)
                .is_some_and(|resume| resume.loading);
            if matches!(frame.body, Body::Web(_)) {
                frame.warming_native = warming && batch.is_none();
                frame.continuation_batch = batch;
            }
            if matches!(frame.body, Body::Native)
                && (frame.outgoing.is_none() || frame.body_alpha[0] == 0.)
                && let Some(resume) = self.continue_at.remove(&message.id)
            {
                frame.continuation = Some(crate::scroll_anchor::Continuation::new(
                    resume.fraction,
                    resume.heading,
                ));
            }
            frames.insert(message.id.clone(), frame);
        }
        self.shown.retain(|id, _| frames.contains_key(id));
        self.pans.retain(|id, _| self.wide_for.contains_key(id));
        if !native_requests
            .iter()
            .any(|(_, _, key, _)| self.native_images.pending_for(key))
        {
            self.native_images.cancel();
            native_requests.sort_by_key(|(other, _, _, _)| *other);
            if let Some((_, _, key, urls)) = native_requests
                .iter()
                .find(|(_, visible, key, _)| *visible && self.native_images.needs_download(key))
                && let Some(download) = self.image_downloads.job(key)
            {
                self.native_images.request(key, urls, download, cx);
            }
        }
        self.image_downloads.cancel_unshown(|message| {
            consented.contains(message.id.as_str())
                && self.shown.get(&message.id).is_some_and(|shown| {
                    shown.sender == message.sender && Weak::ptr_eq(&shown.mail, &message.mail)
                })
        });
        self.image_downloads.prune();
        self.native_images.prune(cx);
        // Keep a one-time snapshot eligible for reuse while its card is native.
        keys.extend(native_keys);
        self.prune_cache(&keys, |image| retire_images([image], cx));
        frames
    }

    fn image_prompt(&self, key: &Key, web: bool, verified: bool, always: bool) -> Option<Prompt> {
        let has_images = key.mail.has_remote_images();
        let entry = web.then(|| self.entry(key)).flatten();
        if let Some(cached) = entry
            && (cached.picture.is_none() || cached.image_failure.is_some())
        {
            return Some(Prompt::Unavailable {
                verified: verified && has_images,
                always,
                images: key.images,
                failure: cached.picture.as_ref().and(cached.image_failure.clone()),
            });
        }
        (has_images && (key.images || self.reading.remote_image_prompt)).then(|| {
            if !key.images {
                Prompt::Blocked { verified }
            } else if !web {
                Prompt::Native { always }
            } else if entry.is_none()
                && (!always
                    || self
                        .image_feedback
                        .as_ref()
                        .is_some_and(|feedback| feedback.matches(&key.id, &key.mail)))
            {
                Prompt::Loading { verified, always }
            } else if always {
                Prompt::AllowedSender
            } else {
                Prompt::AllowedOnce { verified }
            }
        })
    }

    fn retry_until(&self, key: &Key) -> Option<Instant> {
        self.shown.get(&key.id).and_then(|shown| {
            (shown.image_consent == key.images
                && Weak::ptr_eq(&shown.mail, &Arc::downgrade(&key.mail)))
            .then_some(shown.retry_until)
            .flatten()
        })
    }
}

pub(super) fn reading_key_target(session: &Session) -> Option<&str> {
    let message = if session.pane == Pane::Conversation {
        session.messages.get(session.message_cursor)
    } else {
        session
            .messages
            .iter()
            .rfind(|message| message.expanded && matches!(message.rich, Rich::Html(_)))
    }?;
    Some(&message.id)
}

pub(super) fn reading_binding(keys: &keymap::Keymap, action: Action) -> Option<String> {
    let bindings = keys.bindings_for(action);
    let binding = bindings
        .iter()
        .find(|binding| binding.keys.len() == 1)
        .or(bindings.first())?;
    let key = keymap::prefix_text(&binding.keys, &keys.leader_name);
    (!key.is_empty()).then_some(key)
}

pub(super) fn reading_key_chip(theme: &Theme, key: String) -> gpui::Div {
    div()
        .rounded_sm()
        .px(px(5.))
        .bg(rgb(theme.surface))
        .border_1()
        .border_color(rgb(theme.border))
        .text_color(rgb(crate::theme::note_text(theme.dimmed, theme.surface)))
        .font_family_opt(theme.mono_family.clone())
        .child(key)
}

impl Inbox {
    fn can_use_html_action(&self, id: &str, action: Action) -> bool {
        self.search_conversation_live()
            && self.open_thread == self.session.cursor_id
            // Clicking a row normally takes over the reader before it runs
            // the action. A repeat must leave the pending continuation alone.
            && (action != Action::ToggleWebView || !self.web_mail.continue_at.contains_key(id))
    }

    pub(super) fn pan_web(&mut self, direction: f32, cx: &mut Context<Self>) {
        if (self.session.pane != Pane::Conversation && !self.conv_layout_current)
            || !self.search_conversation_live()
            || self.open_thread != self.session.cursor_id
        {
            return;
        }
        let target = reading_key_target(&self.session);
        if let Some(pan) = target.and_then(|id| self.web_mail.pans.get_mut(id)) {
            let now = self.motion.clock.now();
            if pan.step(direction, self.motion.motion, now) {
                cx.notify();
            }
        }
    }

    pub(super) fn reveal_wide_link(&mut self, id: &str, span: (f32, f32)) {
        if let Some(pan) = self.web_mail.pans.get_mut(id) {
            pan.reveal(span, self.motion.motion, self.motion.clock.now());
        }
    }

    pub(super) fn focus_wide_web(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        if !self.can_use_html_action(id, Action::ToggleWebView)
            || !self.web_mail.pans.get(id).is_some_and(pan::Pan::can_pan)
        {
            return false;
        }
        let Some(index) = self
            .session
            .messages
            .iter()
            .position(|message| message.id == id)
        else {
            return false;
        };
        self.cancel_pending_keys(cx);
        self.focus_message(index);
        self.web_mail.pan_focus = Some(id.to_owned());
        cx.notify();
        true
    }

    pub(super) fn scroll_wide_web(
        &mut self,
        id: &str,
        event: &gpui::ScrollWheelEvent,
        cx: &mut Context<Self>,
    ) {
        if self.session.overlay != super::Overlay::None
            || !self.search_conversation_live()
            || self.open_thread != self.session.cursor_id
        {
            return;
        }
        let delta = event.delta.pixel_delta(px(32.));
        let (x, y) = (f32::from(delta.x), f32::from(delta.y));
        let horizontal = if x.abs() > y.abs() {
            x
        } else if event.modifiers.shift {
            y
        } else {
            return;
        };
        if horizontal != 0.
            && let Some(pan) = self.web_mail.pans.get_mut(id).filter(|pan| pan.can_pan())
            && pan.scroll(-horizontal, self.motion.clock.now())
        {
            self.reader_links.clear_hover();
            cx.notify();
            cx.stop_propagation();
        }
    }

    pub(super) fn click_html_action(&mut self, id: &str, action: Action, cx: &mut Context<Self>) {
        if !self.can_use_html_action(id, action) {
            return;
        }
        if let Some(index) = self
            .session
            .messages
            .iter()
            .position(|m| m.id == id && m.expanded)
        {
            self.cancel_pending_keys(cx);
            self.focus_message(index);
            self.html_reading_action(id, action, cx);
            cx.notify();
        }
    }

    pub(super) fn html_reading_key_action(&mut self, action: Action, cx: &mut Context<Self>) {
        if (self.session.pane == Pane::Conversation || self.conv_layout_current)
            && let Some(id) = reading_key_target(&self.session).map(str::to_owned)
        {
            self.html_reading_action(&id, action, cx);
        }
    }

    fn html_reading_action(&mut self, id: &str, action: Action, cx: &mut Context<Self>) {
        if !self.can_use_html_action(id, action) {
            return;
        }
        let Some(index) = self
            .session
            .messages
            .iter()
            .position(|message| message.id == id)
        else {
            return;
        };
        let message = &self.session.messages[index];
        let Rich::Html(body) = &message.rich else {
            self.session
                .show_toast("This message has no formatted body", false);
            return;
        };
        let sender = sender_address(&message.email);
        if action == Action::AllowMessageImages
            && let Some(shown) = self.web_mail.shown.get_mut(id)
        {
            if shown.retry_until.is_some() {
                return;
            }
            let retry = match shown.prompt.as_ref() {
                Some(Prompt::Unavailable {
                    images, failure, ..
                }) => Some((
                    *images,
                    failure
                        .as_ref()
                        .is_none_or(remote_images::UnavailableImages::retryable),
                )),
                Some(Prompt::NativeUnavailable { failure, .. }) => {
                    Some((true, failure.retryable()))
                }
                _ => None,
            };
            if let Some((images, retryable)) = retry {
                if retryable {
                    let deadline = Instant::now() + RETRY_MINIMUM;
                    shown.retry_until = Some(deadline);
                    if images {
                        self.web_mail.follow_image_action(id, &body.web);
                    }
                    self.web_mail.retry_images(id, images);
                    self.hold_html_reader_position();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(deadline.saturating_duration_since(Instant::now()))
                            .await;
                        let _ = this.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                    cx.notify();
                }
                return;
            }
        }
        if action != Action::ToggleWebView
            && action != Action::BlockSenderImages
            && !body.web.has_remote_images()
            && body.remote_images.is_empty()
        {
            return;
        }
        if action == Action::ToggleWebView {
            let body = Arc::clone(body);
            self.hold_html_reader_position();
            if let Some(position) = self.web_mail.continuation_position(
                id,
                self.conv_scroll.bounds(),
                self.theme.ui_px * 1.45,
            ) {
                self.reader_took_over(self.message_selected());
                self.motion.conv_glide = None;
                self.web_mail
                    .continue_in_native(id, &body.web, position, Instant::now());
                cx.notify();
                return;
            }
            if self.web_mail.showing_wide(id, &body) {
                self.web_mail.wide_for.remove(id);
                self.web_mail.pan_focus = None;
                self.web_mail.show_web_for.remove(id);
                self.web_mail.show_native_for.insert(id.to_owned());
                cx.notify();
                return;
            }
            let toggle = self.painted_reader.map_or(ViewToggle::Switch, |reader| {
                let width = reader.columns.header.width.round().clamp(1., 1600.) as i32;
                let open = self.session.is_open(id);
                let key = self.web_mail.key(
                    &self.session.messages[index],
                    &body,
                    &self.theme,
                    width,
                    open,
                );
                let waiting_for_web = Reader::can_snapshot(&body, open)
                    && self.web_mail.prefers_web(id, key.sender.as_deref(), &body);
                self.web_mail.view_toggle(&key, waiting_for_web)
            });
            if toggle == ViewToggle::WaitForSnapshot {
                return;
            }
            if toggle == ViewToggle::Wide {
                self.web_mail.clear_native_override(id);
                self.web_mail
                    .wide_for
                    .insert(id.to_owned(), Arc::downgrade(&body.web));
                self.web_mail.pans.remove(id);
                // A list shortcut can target another card while the current
                // reader header still owns the vertical anchor.
                if self.session.pane == Pane::List && self.session.message_cursor == index {
                    self.focus_message(index);
                    self.hold_html_reader_position();
                }
                if self.session.pane == Pane::Conversation {
                    self.web_mail.pan_focus = Some(id.to_owned());
                }
                cx.notify();
                return;
            }
            let next = !self.web_mail.prefers_web(id, sender.as_deref(), &body);
            // Reserve room for a visible header. Deep inside a long card,
            // the shorter renderer may have no content at the saved offset.
            if !self.preview_padding
                && index == self.session.message_cursor
                && index + 1 == self.session.messages.len()
                && let Some(y) = self.landing.position().map(|position| position.get())
                && y >= px(0.)
            {
                self.renderer_tail = Some((id.to_owned(), y));
            }
            self.web_mail.show_web_for.remove(id);
            self.web_mail.clear_native_override(id);
            if let Some(sender) = sender {
                self.web_mail
                    .preferences
                    .entry(sender.clone())
                    .or_default()
                    .0 = Some(next);
                self.persist_html_choice(sender, action, next, cx);
            } else if next {
                self.web_mail.show_web(id.to_owned(), &body);
            } else {
                self.web_mail.show_native_for.insert(id.to_owned());
            }
        } else if action == Action::AllowMessageImages {
            self.web_mail.follow_image_action(id, &body.web);
            self.web_mail
                .allowed_once
                .retain(|_, (_, mail)| mail.strong_count() > 0);
            self.web_mail
                .allowed_once
                .insert(id.to_owned(), (sender.clone(), Arc::downgrade(&body.web)));
            self.web_mail.retry_images(id, true);
            self.hold_html_reader_position();
        } else if let Some(sender) = sender {
            let allow = action == Action::AllowSenderImages;
            if allow && !self.web_mail.verified(body, Some(&sender)) {
                let notice = reading_binding(&self.session.keymap, Action::AllowMessageImages)
                    .map_or_else(
                        || "Sender unverified · Load images for this message".into(),
                        |key| format!("Sender unverified · {key} loads images once"),
                    );
                self.session.show_toast(notice, false);
                return;
            }
            self.web_mail
                .preferences
                .entry(sender.clone())
                .or_default()
                .1 = allow;
            if allow {
                self.web_mail.follow_image_action(id, &body.web);
                self.web_mail.retry_images(id, true);
            } else {
                self.web_mail.revoke_sender_images(&sender, cx);
            }
            self.hold_html_reader_position();
            self.persist_html_choice(sender, action, allow, cx);
        }
        self.session.messages[index].expanded = true;
        cx.notify();
    }

    fn hold_html_reader_position(&mut self) {
        self.release_landing();
        self.reveal.cancel_pending();
        // List-focus shortcuts can target a different HTML card. Keep the
        // reader's current header steady while that card changes height.
        let selected = self.session.message_cursor;
        if self.conv_layout_current
            && let Some(message) = self.session.messages.get(selected)
            && let Some(anchor) =
                ScrollAnchor::capture_message(&self.conv_scroll, selected, self.conv_message_start)
        {
            self.landing.hold_position(&message.id, anchor.y);
        }
    }

    fn persist_html_choice(
        &mut self,
        sender: String,
        action: Action,
        value: bool,
        cx: &mut Context<Self>,
    ) {
        let account = self.account_id.clone();
        if let Some(owner) = self
            .all_inboxes
            .as_ref()
            .and_then(super::all_inboxes::AllInboxes::reader)
        {
            owner.update(cx, |inbox, cx| {
                let prefs = inbox
                    .web_mail
                    .preferences
                    .entry(sender.clone())
                    .or_default();
                if action == Action::ToggleWebView {
                    prefs.0 = Some(value);
                } else {
                    prefs.1 = value;
                    if !value {
                        inbox.web_mail.revoke_sender_images(&sender, cx);
                    }
                }
                cx.notify();
            });
        }
        let reply = self.store.call(move |store| {
            if action == Action::ToggleWebView {
                store.set_sender_web_view(&account, &sender, value)
            } else {
                store.set_sender_remote_images(&account, &sender, value)
            }
        });
        cx.spawn(async move |this, cx| {
            if !matches!(reply.await, Ok(Ok(()))) {
                let _ = this.update(cx, |inbox, cx| {
                    inbox
                        .session
                        .show_toast("Couldn’t save the sender preference", false);
                    cx.notify();
                });
            }
        })
        .detach();
    }
}

#[derive(Clone, Copy)]
pub(super) struct PromptKeys<'a> {
    pub(super) keymap: &'a keymap::Keymap,
    /// In search, the chip occupies the same slot even while the field is editing.
    pub(super) search_alpha: Option<f32>,
}

pub(super) fn prompt(
    frame: &PromptFrame,
    theme: &Theme,
    message_id: &str,
    (live, target_keys): (bool, Option<PromptKeys<'_>>),
    width: f32,
    cx: &mut Context<Inbox>,
) -> AnyElement {
    div()
        .id(ElementId::from((
            ElementId::from("web-image-prompt"),
            message_id.to_owned(),
        )))
        .relative()
        .h(px(PROMPT_HEIGHT * frame.height))
        .mb(px(PROMPT_GAP * frame.height))
        .overflow_hidden()
        .bg(rgb(theme.recipient_surface))
        .rounded_sm()
        .flex()
        .items_center()
        .children(frame.raster_limited.then(|| {
            let reason = if width < 440. * (theme.ui_px - 1.) / 14. {
                "Simple view · Too large"
            } else {
                "Simple view · Page too large"
            };
            div()
                .pl(px(7.))
                .flex_none()
                .max_w(px(width * 0.55))
                .truncate()
                .text_size(px(theme.ui_px - 1.))
                .text_color(rgb(theme.recipient_text.0))
                .child(reason)
        }))
        .child(
            div()
                .relative()
                .min_w_0()
                .h_full()
                .flex_1()
                .children(frame.outgoing.iter().enumerate().map(
                    |(index_out, (outgoing, alpha))| {
                        prompt_layer(
                            outgoing,
                            theme,
                            message_id,
                            (false, target_keys),
                            (width, frame.raster_limited),
                            cx,
                        )
                        .id(("outgoing-prompt", index_out))
                        .opacity(*alpha)
                    },
                ))
                .children(frame.incoming.as_ref().map(|incoming| {
                    prompt_layer(
                        incoming,
                        theme,
                        message_id,
                        (live, target_keys),
                        (width, frame.raster_limited),
                        cx,
                    )
                    .id("incoming-prompt")
                    .opacity(frame.incoming_alpha)
                })),
        )
        .children(
            frame
                .observe_visibility
                .clone()
                .filter(|_| live)
                .map(|visible| {
                    gpui::canvas(
                        move |bounds, window, _| {
                            let on_screen = window.content_mask().bounds.contains(&bounds.center());
                            if visible.replace(Some(on_screen)) != Some(on_screen) {
                                window.request_animation_frame();
                            }
                        },
                        |_, (), _, _| {},
                    )
                    .absolute()
                    .inset_0()
                }),
        )
        .into_any_element()
}

fn prompt_layer(
    prompt: &Prompt,
    theme: &Theme,
    message_id: &str,
    (live, target_keys): (bool, Option<PromptKeys<'_>>),
    (width, raster_limited): (f32, bool),
    cx: &mut Context<Inbox>,
) -> gpui::Div {
    let sender_action = |verified: bool, always| {
        if always {
            Some(("Revoke", Action::BlockSenderImages))
        } else {
            verified.then_some(("Always allow", Action::AllowSenderImages))
        }
    };
    let text_scale = (theme.ui_px - 1.) / 14.;
    let (label, once, sender): (gpui::SharedString, _, _) = match prompt {
        Prompt::Blocked { verified } => {
            // Leave room for the fixed-width actions before expanding the label.
            let label_width = if *verified { 480. } else { 350. };
            let label_width = label_width * text_scale;
            let label = if width < label_width {
                "Images blocked"
            } else {
                "Remote images blocked"
            };
            (
                label.into(),
                Some((
                    Action::AllowMessageImages.label(),
                    Action::AllowMessageImages,
                )),
                verified.then_some(("Always allow", Action::AllowSenderImages)),
            )
        }
        Prompt::Loading { verified, always } => (
            if raster_limited {
                "Loading images…"
            } else {
                "Loading remote images…"
            }
            .into(),
            None,
            sender_action(*verified, *always),
        ),
        Prompt::Retrying => ("Retrying…".into(), None, None),
        Prompt::AllowedOnce { verified } => {
            let wide = if *verified { 500. } else { 380. };
            let label = if raster_limited {
                "Images allowed"
            } else if width < wide * text_scale {
                "Allowed for this message"
            } else {
                "Remote images allowed for this message"
            };
            (label.into(), None, sender_action(*verified, false))
        }
        Prompt::AllowedSender => {
            let label = if raster_limited {
                "Sender images allowed"
            } else if width < 440. * text_scale {
                "Allowed for this sender"
            } else {
                "Remote images allowed for this sender"
            };
            (label.into(), None, sender_action(true, true))
        }
        Prompt::Native { always } => (
            "Images show in web view".into(),
            Some(("Web view", Action::ToggleWebView)),
            always.then_some(("Revoke", Action::BlockSenderImages)),
        ),
        Prompt::RasterTooLarge {
            always,
            load_images,
        } => (
            "Simple view · Page too large".into(),
            load_images.then_some(("Load images", Action::AllowMessageImages)),
            always.then_some(("Revoke", Action::BlockSenderImages)),
        ),
        Prompt::WideRasterTooLarge { always } => (
            "Wide view · Page too large".into(),
            None,
            always.then_some(("Revoke", Action::BlockSenderImages)),
        ),
        Prompt::NativeUnavailable {
            verified,
            always,
            failure,
            retried,
        } => (
            failure
                .native_label(
                    raster_limited || width < COMPACT_FAILURE_WIDTH * text_scale,
                    *retried,
                )
                .into(),
            failure
                .retryable()
                .then_some(("Retry", Action::AllowMessageImages)),
            sender_action(*verified, *always),
        ),
        Prompt::Unavailable {
            verified,
            always,
            failure,
            ..
        } => (
            failure.as_ref().map_or_else(
                || "Couldn’t render web view · showing simple view".into(),
                |failure| failure.label(width < COMPACT_FAILURE_WIDTH).into(),
            ),
            failure
                .as_ref()
                .is_none_or(remote_images::UnavailableImages::retryable)
                .then_some(("Retry", Action::AllowMessageImages)),
            sender_action(*verified, *always),
        ),
    };
    let label = if raster_limited {
        if matches!(
            prompt,
            Prompt::RasterTooLarge { .. } | Prompt::WideRasterTooLarge { .. }
        ) {
            "".into()
        } else {
            format!("· {label}").into()
        }
    } else {
        label
    };
    let button = |(label, action): (&'static str, Action), cx: &mut Context<Inbox>| {
        let search_alpha = target_keys.and_then(|keys| keys.search_alpha);
        let key = target_keys
            .filter(|_| action != Action::BlockSenderImages)
            .and_then(|keys| reading_binding(keys.keymap, action));
        let label = match (action, width, key.is_some()) {
            (Action::AllowMessageImages, width, _)
                if width < COMPACT_PROMPT_WIDTH && label == "Load images" =>
            {
                "Load"
            }
            (Action::AllowSenderImages, width, true) if width < COMPACT_PROMPT_WIDTH => {
                if search_alpha.is_some() {
                    "Allow"
                } else {
                    ""
                }
            }
            _ => label,
        };
        div()
            .id(ElementId::from((
                ElementId::from(action.label()),
                message_id.to_owned(),
            )))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(6.))
            .rounded_sm()
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(crate::theme::ensure_all(
                theme.accent,
                &[theme.recipient_surface, theme.background],
                4.6,
            )))
            .when(live, |button| {
                let message_id = message_id.to_owned();
                button
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(theme.background)))
                    .on_click(cx.listener(move |inbox, _, window: &mut Window, cx| {
                        window.focus(&inbox.focus);
                        inbox.click_html_action(&message_id, action, cx);
                    }))
            })
            .children((!label.is_empty()).then_some(label))
            .children(
                key.map(|key| reading_key_chip(theme, key).opacity(search_alpha.unwrap_or(1.))),
            )
    };
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .gap(px(8.))
        .pr(px(7.))
        .pl(px(if raster_limited { 3. } else { 7. }))
        .text_size(px(theme.ui_px - 1.))
        .text_color(rgb(match prompt {
            Prompt::AllowedOnce { .. } | Prompt::AllowedSender | Prompt::Native { .. } => {
                crate::theme::note_text(theme.recipient_text.1, theme.recipient_surface)
            }
            _ => theme.recipient_text.0,
        }))
        .child(
            // Shape the text after flex allocates the space beside the buttons.
            // GPUI can otherwise reuse an unconstrained nowrap measurement.
            div().relative().min_w_0().flex_1().h_full().child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .truncate()
                    .child(label),
            ),
        )
        .children(once.map(|action| button(action, cx)))
        .children(sender.map(|action| button(action, cx)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_mail_without_a_bounded_paper_uses_the_reader_frame() {
        for source in ["<p>Story</p>", "<p style='color:#333'>Story</p>"] {
            let fluid = crate::mail_body::prepare_html(source, &[]);
            let frame = ReaderColumn {
                width: 1080.,
                inset: 32.,
            };
            let paper = paper_column(&fluid, frame, 13., false);
            assert_eq!((paper.width, paper.inset), (frame.width, frame.inset));
        }
    }

    #[test]
    fn bounded_web_paper_centers_within_the_frame() {
        let bounded = crate::mail_body::prepare_html("<div style='width:560px'>Story</div>", &[]);
        for frame in [
            ReaderColumn {
                width: 1046.,
                inset: 32.,
            },
            ReaderColumn {
                width: 768.,
                inset: 32.,
            },
            ReaderColumn {
                width: 708.,
                inset: 24.,
            },
            ReaderColumn {
                width: 500.,
                inset: 24.,
            },
        ] {
            let paper = paper_column(&bounded, frame, 15., false);
            assert_eq!(paper.width, 560_f32.min(frame.width));
            assert_eq!(paper.inset - frame.inset, (frame.width - paper.width) / 2.);
            let wide = paper_column(&bounded, frame, 15., true);
            assert_eq!((wide.width, wide.inset), (frame.width, frame.inset));
        }
    }

    #[test]
    fn overflowing_html_paper_draws_and_hits_links_at_the_captured_width() {
        use gpui::{TestAppContext, VisualTestContext, size};

        struct Preview {
            picture: Snapshot,
            frame: ReaderColumn,
        }

        impl gpui::Render for Preview {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let column = snapshot_column(&self.picture, self.frame);
                div().child(column.place(crate::render::web_snapshot(
                    &self.picture,
                    column.width,
                    0xffffff,
                    0x444444,
                    Some(("overflowing-paper", 0x2244cc)),
                    None,
                    (0., None),
                )))
            }
        }

        webview::run_webkit_test(
            "view::web_mail::tests::overflowing_html_paper_draws_and_hits_links_at_the_captured_width",
            || {
                let body = crate::mail_body::prepare_html(
                    concat!(
                        "<body style='margin:0;padding:0'><div style='width:600px;background:white'>",
                        "<img width='800' height='60' style='display:block;max-width:none' src='data:image/png;base64,",
                        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGPocdQCAAJUAPgArc2MAAAAAElFTkSuQmCC'>",
                        "<a style='margin-left:480px' href='https://example.test/story'>Story</a></div></body>",
                    ),
                    &[],
                );
                for (width, wide) in [(1000, false), (700, false), (700, true)] {
                    let frame = ReaderColumn {
                        width: width as f32,
                        inset: 32.,
                    };
                    assert_eq!(paper_width(&body, frame.width, 15., false), 600.);
                    let paper = paper_width(&body, frame.width, 15., wide) as i32;
                    let picture = futures::executor::block_on(webview::render(WebRequest {
                        html: body.web.page("light", |_| None),
                        width: paper,
                        viewport_width: (paper != width).then_some(width),
                        background: Some(0xffffff),
                        output: WebOutput { wide, scale: 1. },
                    }))
                    .unwrap()
                    .expect("WebKit painted the overflowing paper");
                    assert_eq!(picture.wide, wide);
                    // The capture includes the 800 px image and WebKit's gutters.
                    assert!(
                        (800. ..=828.).contains(&picture.css_width),
                        "{}",
                        picture.css_width
                    );
                    let expected_width = picture.css_width.min(frame.width);
                    let expected_inset = frame.inset + (frame.width - expected_width) / 2.;
                    let column = snapshot_column(&picture, frame);
                    assert_eq!(
                        (column.width, column.inset),
                        (expected_width, expected_inset)
                    );
                    assert!(
                        (picture.display_height(column.width)
                            - picture.height * expected_width / picture.width)
                            .abs()
                            < 0.01
                    );

                    let [link] = picture.links.as_ref() else {
                        panic!("expected one captured link");
                    };
                    assert_eq!(link.href, "https://example.test/story");
                    let [x, y, w, h] = link.rects[0];
                    let scale = expected_width / picture.width;
                    let mut app = TestAppContext::single();
                    let preview = app.add_window(|_, _| Preview { picture, frame });
                    let mut window = VisualTestContext::from_window(preview.into(), &app);
                    window.simulate_resize(size(px(frame.width + 2. * frame.inset), px(300.)));
                    window.update(|window, cx| window.draw(cx).clear());
                    let hit = window
                        .debug_bounds("mail-link-hit-0-0")
                        .expect("the rendered link fragment has a hit rectangle");
                    for (actual, expected) in [
                        (hit.left(), expected_inset + x * scale),
                        (hit.top(), y * scale),
                        (hit.size.width, w * scale),
                        (hit.size.height, h * scale),
                    ] {
                        assert!(
                            (actual - px(expected)).abs() <= px(1.),
                            "{width}px frame, Wide={wide}: expected {expected}px, got {hit:?}",
                        );
                    }
                }
            },
        );
    }

    fn malformed_native_image() -> remote_images::UnavailableImages {
        let download: Arc<remote_images::Download> = Arc::default();
        let (_, failure) = futures::executor::block_on(remote_images::native_page(
            &["not a URL".into()],
            Default::default(),
            &download.job(),
            || true,
        ));
        failure.expect("malformed image URL was rejected")
    }

    #[test]
    fn a_search_preview_refresh_keeps_the_current_web_request_only() {
        use gpui::VisualTestContext;

        let (mut app, handle) = super::super::tests::pending_inbox();
        app.simulate_window_resize(handle.into(), gpui::size(px(1280.), px(900.)));
        let mut view = VisualTestContext::from_window(*handle, &app);
        let allowed = Arc::new(AtomicBool::new(true));
        handle
            .update(&mut app, |inbox, _, _| {
                split_view(inbox);
                inbox.session.loading = false;
                let message = &inbox.session.messages[1];
                let Rich::Html(body) = &message.rich else {
                    panic!("HTML fixture");
                };
                inbox
                    .web_mail
                    .preferences
                    .insert(message.email.clone(), (Some(true), true));
                let key = inbox.web_mail.key(message, body, &inbox.theme, 600, false);
                assert!(key.images);
                inbox.web_mail.pending = Some(Pending {
                    key,
                    allowed: Arc::clone(&allowed),
                    _task: gpui::Task::ready(()),
                });
                let search = inbox.session.search.insert(Default::default());
                search.pending = true;
                search.hits.insert(
                    inbox.session.cursor_id.clone().unwrap(),
                    crate::model::search::Hit {
                        message: fell_core::MessageId(message.id.clone()),
                        related: false,
                        preview: None,
                        folder: Some("INBOX".into()),
                    },
                );
                assert!(inbox.open_thread.is_some());
                assert_eq!(inbox.open_thread, inbox.session.cursor_id);
                assert!(!inbox.search_preview_current());
            })
            .unwrap();

        view.update(|window, app| window.draw(app).clear());
        assert!(
            allowed.load(Ordering::Acquire),
            "the same reader still owns the request"
        );

        handle
            .update(&mut app, |inbox, _, _| {
                inbox.session.cursor_id = Some("other-thread".into());
            })
            .unwrap();
        view.update(|window, app| window.draw(app).clear());
        assert!(
            !allowed.load(Ordering::Acquire),
            "leaving the thread cancels the request"
        );
    }

    #[test]
    fn a_focused_narrow_search_open_has_a_web_body_before_matches_refresh() {
        use gpui::VisualTestContext;

        let (mut app, handle) = super::super::tests::pending_inbox();
        app.simulate_window_resize(handle.into(), gpui::size(px(490.), px(900.)));
        let mut view = VisualTestContext::from_window(*handle, &app);
        handle
            .update(&mut app, |inbox, _, _| {
                split_view(inbox);
                inbox.session.loading = false;
                inbox.session.pane = Pane::Conversation;
                inbox.session.message_cursor = 1;
                inbox.session.messages[0].expanded = false;
                inbox.motion.motion = Motion::new(false);
                inbox
                    .web_mail
                    .preferences
                    .insert("newer@example.test".into(), (Some(true), true));
                inbox.web_mail.shown.clear();
                let search = inbox.session.search.insert(Default::default());
                search.pending = true;
                search.hits.insert(
                    inbox.session.cursor_id.clone().unwrap(),
                    crate::model::search::Hit {
                        message: fell_core::MessageId("newer".into()),
                        related: false,
                        preview: None,
                        folder: Some("INBOX".into()),
                    },
                );
                assert_eq!(inbox.open_thread, inbox.session.cursor_id);
                assert!(!inbox.search_preview_current());
            })
            .unwrap();

        view.update(|window, app| window.draw(app).clear());
        handle
            .update(&mut app, |inbox, _, _| {
                let body = inbox.web_mail.shown.get("newer");
                assert!(matches!(
                    body.map(|shown| &shown.body),
                    Some(Body::StoredText)
                ));
                assert!(matches!(
                    body.and_then(|shown| shown.prompt.as_ref()),
                    Some(Prompt::Loading { always: true, .. })
                ));
                assert!(
                    inbox
                        .web_mail
                        .pending
                        .as_ref()
                        .is_some_and(|pending| { pending.key.id == "newer" && pending.key.images })
                );
            })
            .unwrap();
    }

    #[test]
    fn arrival_hold_expires_at_150_ms_without_a_snapshot() {
        let started = Instant::now();
        let reader = Reader {
            opening: Some(Opening {
                started,
                cards: HashSet::from(["newsletter".into()]),
                has_layout: true,
            }),
            ..Reader::default()
        };
        assert!(reader.holding_arrival(started + Duration::from_millis(149)));
        assert!(!reader.holding_arrival(started + Duration::from_millis(150)));
        assert!(reader.opening.is_some());
        assert!(reader.cache.is_empty());
    }

    fn split_view(inbox: &mut Inbox) {
        let message = inbox.session.messages[0].clone();
        let messages = ["older", "newer"].map(|id| {
            let mut message = message.clone();
            message.id = id.into();
            message.email = format!("{id}@example.test");
            message.expanded = true;
            message.body_state = fell_core::BodyState::Stored;
            message.rich = crate::present::Rich::Html(Arc::new(crate::mail_body::prepare_html(
                r#"<p>Personal note</p><img src="https://example.test/image" alt="Photo">"#,
                &[("X-Fell-Verified-Sender".into(), message.email.clone())],
            )));
            message
        });
        inbox.session.set_messages(messages.into());
        inbox.settle_pending_bodies();
        inbox.session.pane = Pane::List;
        inbox.conv_layout_current = true;
        inbox.web_mail.trusted_delivery = true;
    }

    #[test]
    fn a_blocked_native_table_can_track_the_column_before_consent() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.session.messages[1].rich = Rich::Html(Arc::new(crate::mail_body::prepare_html(
                "<table><tr><td><img src='https://example.test/map' alt='Map'></td>+                 <td><p>First line</p><p>Second line</p></td></tr></table>",
                &[],
            )));
            let now = Instant::now();
            let frames = inbox.web_mail.frames(
                &inbox.session.messages,
                (Some(1), &[true; 2], &HashSet::new()),
                &inbox.theme,
                600.,
                (Motion::new(false), now, now),
                cx,
            );
            assert!(!frames["newer"].image_consent);
            assert!(frames["newer"].native_probes.is_some());
            assert!(frames["older"].native_probes.is_none());
        });
    }

    #[test]
    fn web_view_default_applies_only_without_a_sender_choice() {
        let html = "<table role='presentation'><tr><td><div style='display:flex'>News</div></td></tr></table>";
        let bulk = crate::mail_body::prepare_html(html, &[("Precedence".into(), "bulk".into())]);
        let personal = crate::mail_body::prepare_html(html, &[]);
        let sender = "reader@example.test";
        let mut reader = Reader::default();

        assert!(reader.prefers_web("bulk", Some(sender), &bulk));
        assert!(!reader.prefers_web("personal", Some(sender), &personal));
        reader
            .preferences
            .insert(sender.into(), (Some(false), false));
        assert!(!reader.prefers_web("bulk", Some(sender), &bulk));

        reader.reading.web_view_for_bulk = false;
        assert!(!reader.prefers_web("bulk", None, &bulk));
        assert!(!reader.prefers_web("personal", None, &personal));
        reader
            .preferences
            .insert(sender.into(), (Some(true), false));
        assert!(reader.prefers_web("bulk", Some(sender), &bulk));
        assert!(reader.prefers_web("personal", Some(sender), &personal));
    }

    #[test]
    fn hiding_the_blocked_image_prompt_keeps_consent_rules() {
        super::super::tests::with_pending_inbox(|inbox, _| {
            split_view(inbox);
            let reader = &mut inbox.web_mail;
            let message = &inbox.session.messages[0];
            let Rich::Html(body) = &message.rich else {
                panic!("HTML fixture")
            };
            let key = |reader: &Reader| reader.key(message, body, &inbox.theme, 600, false);
            assert!(!key(reader).images);
            assert!(matches!(
                reader.image_prompt(&key(reader), true, true, false),
                Some(Prompt::Blocked { verified: true })
            ));

            reader.reading.remote_image_prompt = false;
            assert!(!key(reader).images);
            assert!(
                reader
                    .image_prompt(&key(reader), true, true, false)
                    .is_none()
            );

            reader
                .preferences
                .insert(message.email.clone(), (None, true));
            assert!(key(reader).images);
            assert!(matches!(
                reader.image_prompt(&key(reader), true, true, true),
                Some(Prompt::AllowedSender)
            ));
            reader.trusted_delivery = false;
            assert!(!key(reader).images);
            reader.trusted_delivery = true;
            reader
                .preferences
                .insert(message.email.clone(), (None, false));
            assert!(!key(reader).images);

            reader.allowed_once.insert(
                message.id.clone(),
                (Some(message.email.clone()), Arc::downgrade(&body.web)),
            );
            assert!(key(reader).images);
        });
    }

    #[test]
    fn a_cold_consented_web_open_shows_stored_text_while_images_load() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.session.messages[0].expanded = false;
            let message = &inbox.session.messages[1];
            inbox
                .web_mail
                .preferences
                .insert(message.email.clone(), (Some(true), true));
            let now = Instant::now();
            let frames = inbox.web_mail.frames(
                &inbox.session.messages,
                (Some(1), &[false, true], &HashSet::new()),
                &inbox.theme,
                600.,
                (Motion::new(false), now, now),
                cx,
            );
            let waiting = &frames["newer"];
            assert!(matches!(waiting.body, Body::StoredText));
            assert!(matches!(
                waiting.prompt.as_ref().unwrap().incoming,
                Some(Prompt::Loading { always: true, .. })
            ));
            assert!(inbox.web_mail.pending.as_ref().unwrap().key.images);
        });
    }

    #[test]
    fn a_blocked_snapshot_replaces_stored_text_without_overlapping_it() {
        let now = Instant::now();
        let motion = Motion::new(true);
        for last_row_color in [None, Some(0xffffff)] {
            let mut shown = Shown::new(Weak::new(), None, false, true, None);
            shown.revoke_images(None);
            assert!(matches!(shown.body, Body::StoredText));
            shown.update(
                Body::Web(Snapshot {
                    last_row_color,
                    ..snapshot()
                }),
                None,
                true,
                motion,
                now,
            );
            shown.renderer_painted.as_ref().unwrap().set(Some(now));
            shown.start_painted_fade(motion, now, now);
            let leaving = shown.frame(now + RENDERER_EXIT / 2).body_alpha;
            assert!(leaving[0] >= motion::ARRIVE_FROM);
            assert_eq!(leaving[1], 0.);
            let arriving = shown.frame(now + RENDERER_EXIT).body_alpha;
            assert_eq!(arriving, [0., motion::ARRIVE_FROM]);
        }
    }

    #[test]
    fn a_cold_web_failure_offers_retry_after_the_retry_notice() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.session.messages[0].expanded = false;
            let message = &inbox.session.messages[1];
            inbox
                .web_mail
                .preferences
                .insert(message.email.clone(), (Some(true), true));
            let Rich::Html(body) = &message.rich else {
                panic!("HTML fixture");
            };
            let allowed = inbox.web_mail.key(message, body, &inbox.theme, 600, false);
            assert!(allowed.images);
            let render = |inbox: &mut Inbox, now, cx: &mut Context<Inbox>| {
                inbox
                    .web_mail
                    .frames(
                        &inbox.session.messages,
                        (Some(1), &[false, true], &HashSet::new()),
                        &inbox.theme,
                        600.,
                        (Motion::new(false), now, now),
                        cx,
                    )
                    .remove("newer")
                    .unwrap()
            };
            let now = Instant::now();
            assert!(matches!(
                render(inbox, now, cx).prompt.unwrap().incoming,
                Some(Prompt::Loading { .. })
            ));
            inbox
                .web_mail
                .native_images
                .install_test_pictures(&allowed, crate::render::RemotePictures::default());
            let failed = || Cached {
                key: allowed.clone(),
                picture: None,
                overflow: None,
                image_failure: None,
            };
            inbox.web_mail.cache.push_back(failed());
            assert!(matches!(
                render(inbox, now, cx).prompt.unwrap().incoming,
                Some(Prompt::Unavailable {
                    images: true,
                    failure: None,
                    ..
                })
            ));
            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);
            let retry_until = inbox.web_mail.shown["newer"].retry_until.unwrap();
            assert!(inbox.web_mail.entry(&allowed).is_none());
            assert!(matches!(
                render(inbox, now, cx).prompt.unwrap().incoming,
                Some(Prompt::Retrying)
            ));

            inbox.web_mail.cache.push_back(failed());
            assert!(matches!(
                render(inbox, retry_until, cx).prompt.unwrap().incoming,
                Some(Prompt::Unavailable {
                    images: true,
                    failure: None,
                    ..
                })
            ));
        });
    }

    #[test]
    fn a_queued_web_image_open_only_shows_loading_when_its_request_starts() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            for message in &inbox.session.messages {
                inbox
                    .web_mail
                    .preferences
                    .insert(message.email.clone(), (Some(true), true));
            }
            let now = Instant::now();
            let frames = inbox.web_mail.frames(
                &inbox.session.messages,
                (Some(1), &[true, true], &HashSet::new()),
                &inbox.theme,
                600.,
                (Motion::new(false), now, now),
                cx,
            );
            assert_eq!(inbox.web_mail.pending.as_ref().unwrap().key.id, "newer");
            assert!(matches!(frames["older"].body, Body::StoredText));
            assert!(matches!(
                frames["older"].prompt.as_ref().unwrap().incoming,
                Some(Prompt::AllowedSender)
            ));
            assert!(matches!(
                frames["newer"].prompt.as_ref().unwrap().incoming,
                Some(Prompt::Loading { .. })
            ));
        });
    }

    #[test]
    fn a_fitted_web_snapshot_stays_visible_while_its_width_changes() {
        check_web_snapshot_during_resize(false);
    }

    #[test]
    fn a_clipped_web_snapshot_stays_visible_until_webkit_confirms_overflow() {
        check_web_snapshot_during_resize(true);
    }

    fn check_web_snapshot_during_resize(tall: bool) {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.session.messages[0].expanded = false;
            if tall {
                inbox.session.messages[1].rich =
                    Rich::Html(Arc::new(crate::mail_body::prepare_html(
                        "<div style='width:600px;height:10000px'>Newsletter</div>",
                        &[],
                    )));
            }
            let message = &inbox.session.messages[1];
            let Rich::Html(body) = &message.rich else {
                panic!("HTML fixture");
            };
            inbox
                .web_mail
                .preferences
                .insert(message.email.clone(), (Some(true), false));
            let before = inbox.web_mail.key(message, body, &inbox.theme, 700, false);
            let resized = inbox.web_mail.key(message, body, &inbox.theme, 560, false);
            let narrower = inbox.web_mail.key(message, body, &inbox.theme, 500, false);
            let mut original = snapshot_with_size(before.width as u32, 400);
            original.clipped = tall;
            if tall {
                assert!(before.snapshot_height().is_ok());
                assert_eq!(resized.snapshot_height(), Err(WebHeightLimit::ClippedWidth));
            }
            let original_id = original.image.id;
            inbox.web_mail.cache.push_back(Cached {
                key: before.clone(),
                picture: Some(original),
                overflow: None,
                image_failure: None,
            });
            let now = Instant::now();
            let render = |inbox: &mut Inbox, width: f32, cx: &mut Context<Inbox>| {
                inbox
                    .web_mail
                    .frames(
                        &inbox.session.messages,
                        (Some(1), &[false, true], &HashSet::new()),
                        &inbox.theme,
                        width,
                        (Motion::new(false), now, now),
                        cx,
                    )
                    .remove("newer")
                    .unwrap()
            };
            for width in [700., 520., 560.] {
                assert!(matches!(
                    render(inbox, width, cx).body,
                    Body::Web(picture) if picture.image.id == original_id
                ));
            }
            assert!(inbox.web_mail.pending.as_ref().unwrap().key == resized);

            if tall {
                inbox.web_mail.cache.push_back(Cached {
                    key: resized,
                    picture: None,
                    overflow: Some(RenderError::TooWide),
                    image_failure: None,
                });
                let frame = render(inbox, 560., cx);
                assert!(matches!(frame.body, Body::Native));
                assert!(frame.offer_wide);
                return;
            }

            let replacement = snapshot_with_size(560, 480);
            let replacement_id = replacement.image.id;
            inbox.web_mail.cache.push_back(Cached {
                key: resized,
                picture: Some(replacement),
                overflow: None,
                image_failure: None,
            });
            assert!(matches!(
                render(inbox, 560., cx).body,
                Body::Web(picture) if picture.image.id == replacement_id
            ));
            inbox.web_mail.cache.push_back(Cached {
                key: narrower,
                picture: None,
                overflow: None,
                image_failure: None,
            });
            assert!(matches!(render(inbox, 500., cx).body, Body::Native));
        });
    }

    #[test]
    fn a_blocked_web_raster_only_stays_visible_if_it_was_already_shown() {
        for already_shown in [false, true] {
            super::super::tests::with_pending_inbox(|inbox, cx| {
                split_view(inbox);
                inbox.session.messages[0].expanded = false;
                let message = &inbox.session.messages[1];
                let sender = message.email.clone();
                let Rich::Html(body) = &message.rich else {
                    panic!("HTML fixture");
                };
                let width = 440;
                let blocked = inbox
                    .web_mail
                    .key(message, body, &inbox.theme, width, false);
                let picture = snapshot();
                let blocked_id = picture.image.id;
                inbox.web_mail.cache.push_back(Cached {
                    key: blocked.clone(),
                    picture: Some(picture),
                    overflow: None,
                    image_failure: None,
                });
                inbox
                    .web_mail
                    .preferences
                    .insert(sender.clone(), (Some(true), false));
                let now = Instant::now();
                let render = |inbox: &mut Inbox, cx: &mut Context<Inbox>| {
                    inbox
                        .web_mail
                        .frames(
                            &inbox.session.messages,
                            (Some(1), &[false, true], &HashSet::new()),
                            &inbox.theme,
                            width as f32,
                            (Motion::new(false), now, now),
                            cx,
                        )
                        .remove("newer")
                        .unwrap()
                };
                if already_shown {
                    assert!(
                        matches!(render(inbox, cx).body, Body::Web(p) if p.image.id == blocked_id)
                    );
                }

                inbox
                    .web_mail
                    .preferences
                    .insert(sender, (Some(true), true));
                let waiting = render(inbox, cx);
                if already_shown {
                    assert!(matches!(waiting.body, Body::Web(p) if p.image.id == blocked_id));
                } else {
                    assert!(matches!(waiting.body, Body::StoredText));
                }
                let allowed = Key {
                    images: true,
                    ..blocked
                };
                assert!(
                    inbox
                        .web_mail
                        .pending
                        .as_ref()
                        .is_some_and(|pending| pending.key == allowed)
                );

                let picture = snapshot();
                let allowed_id = picture.image.id;
                inbox.web_mail.cache.push_back(Cached {
                    key: allowed,
                    picture: Some(picture),
                    overflow: None,
                    image_failure: None,
                });
                assert!(matches!(render(inbox, cx).body, Body::Web(p) if p.image.id == allowed_id));
            });
        }
    }

    #[test]
    fn a_loaded_native_image_stays_visible_until_the_allowed_web_raster_arrives() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.session.messages[0].expanded = false;
            let message = &inbox.session.messages[1];
            inbox
                .web_mail
                .preferences
                .insert(message.email.clone(), (Some(false), true));
            let Rich::Html(body) = &message.rich else {
                panic!("HTML fixture");
            };
            let width = 530;
            let key = inbox
                .web_mail
                .key(message, body, &inbox.theme, width, false);
            assert!(key.images);
            let mut png = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgba8(2, 2)
                .write_to(&mut png, image::ImageFormat::Png)
                .unwrap();
            let mut pictures = crate::render::RemotePictures::default();
            let url = body.remote_images[0].clone();
            pictures.insert(&url, png.get_ref()).unwrap();
            inbox
                .web_mail
                .native_images
                .install_test_pictures(&key, pictures);
            inbox.web_mail.cache.push_front(Cached {
                key: Key {
                    images: false,
                    ..key.clone()
                },
                picture: Some(snapshot()),
                overflow: None,
                image_failure: None,
            });
            let now = Instant::now();
            let render = |inbox: &mut Inbox, cx: &mut Context<Inbox>| {
                inbox
                    .web_mail
                    .frames(
                        &inbox.session.messages,
                        (Some(1), &[false, true], &HashSet::new()),
                        &inbox.theme,
                        width as f32,
                        (Motion::new(false), now, now),
                        cx,
                    )
                    .remove("newer")
                    .unwrap()
            };
            assert!(matches!(render(inbox, cx).body, Body::Native));

            inbox.html_reading_action("newer", Action::ToggleWebView, cx);
            let waiting = render(inbox, cx);
            assert!(matches!(waiting.body, Body::Native));
            assert!(
                waiting
                    .native_image_frame()
                    .unwrap()
                    .pictures
                    .unwrap()
                    .contains(&url)
            );
            assert!(matches!(
                waiting.prompt.and_then(|prompt| prompt.incoming),
                Some(Prompt::AllowedSender)
            ));
            assert_eq!(waiting.pending_tag, 1.);

            let picture = snapshot();
            let display = picture.image.id;
            inbox.web_mail.cache.push_front(Cached {
                key,
                picture: Some(picture),
                overflow: None,
                image_failure: None,
            });
            let ready = render(inbox, cx);
            assert!(matches!(ready.body, Body::Web(picture) if picture.image.id == display));
            assert_eq!(ready.pending_tag, 0.);
            assert!(matches!(
                ready.prompt.and_then(|prompt| prompt.incoming),
                Some(Prompt::AllowedSender)
            ));
        });
    }

    #[test]
    fn sender_image_action_reports_the_pending_web_snapshot() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.html_reading_action("newer", Action::ToggleWebView, cx);
            inbox.html_reading_action("newer", Action::AllowSenderImages, cx);
            let reader = &mut inbox.web_mail;
            let message = &inbox.session.messages[1];
            let Rich::Html(body) = &message.rich else {
                panic!("HTML fixture")
            };
            assert!(reader.prefers_message_web(message));
            let key = reader.key(message, body, &inbox.theme, 600, false);
            assert!(key.images);
            let pending = reader.image_prompt(&key, true, true, true);
            assert!(matches!(
                pending,
                Some(Prompt::Loading {
                    verified: true,
                    always: true,
                })
            ));

            let mut other = key.clone();
            other.id = "older".into();
            assert!(matches!(
                reader.image_prompt(&other, true, true, true),
                Some(Prompt::AllowedSender)
            ));

            let mut shown = Shown::new(Arc::downgrade(&body.web), None, false, false, pending);
            shown.image_consent = true;
            let now = Instant::now();
            let session = &inbox.session;
            let mut frames = HashMap::from([(key.id.clone(), shown.frame(now))]);
            let visible = reader
                .image_feedback
                .as_ref()
                .unwrap()
                .banner_visible
                .clone();
            visible.set(Some(true));
            assert!(reader.image_notice(session, &mut frames, now, cx).is_none());
            visible.set(Some(false));
            assert_eq!(
                reader
                    .image_notice(session, &mut frames, now, cx)
                    .map(|notice| notice.toast),
                Some(Toast::plain("Loading images…", false)),
            );

            reader.cache.push_back(Cached {
                key: key.clone(),
                picture: Some(snapshot()),
                overflow: None,
                image_failure: None,
            });
            shown.prompt = reader.image_prompt(&key, true, true, true);
            assert!(matches!(shown.prompt, Some(Prompt::AllowedSender)));
            frames.insert(key.id, shown.frame(now));
            assert!(reader.image_notice(session, &mut frames, now, cx).is_none());
            assert!(reader.image_feedback.is_none());
        });
    }

    #[test]
    fn image_feedback_follows_the_action_and_yields_to_the_banner() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);
            let reader = &mut inbox.web_mail;
            let now = Instant::now();
            let mut shown = Shown::new(
                Weak::new(),
                None,
                false,
                false,
                Some(Prompt::Loading {
                    verified: true,
                    always: false,
                }),
            );
            shown.image_consent = true;
            let mut frames = HashMap::from([("newer".into(), shown.frame(now))]);
            let session = &inbox.session;

            assert!(reader.image_notice(session, &mut frames, now, cx).is_none());
            let visible = frames["newer"]
                .prompt
                .as_ref()
                .unwrap()
                .observe_visibility
                .as_ref()
                .unwrap()
                .clone();
            visible.set(Some(true));
            assert!(reader.image_notice(session, &mut frames, now, cx).is_none());
            visible.set(Some(false));
            assert_eq!(
                reader
                    .image_notice(session, &mut frames, now, cx)
                    .map(|notice| notice.toast),
                Some(Toast::plain("Loading images…", false)),
            );

            // A malformed URL produces a retryable failure before any fetch.
            shown.prompt = Some(Prompt::NativeUnavailable {
                verified: true,
                always: false,
                failure: malformed_native_image(),
                retried: false,
            });
            frames.insert("newer".into(), shown.frame(now));
            assert_eq!(
                reader
                    .image_notice(session, &mut frames, now, cx)
                    .map(|notice| notice.toast),
                Some(Toast::with_hint(
                    "Image unavailable",
                    "i".into(),
                    " to retry"
                )),
            );

            shown.prompt = Some(Prompt::AllowedOnce { verified: true });
            frames.insert("newer".into(), shown.frame(now));
            assert!(reader.image_notice(session, &mut frames, now, cx).is_none());
            assert!(reader.image_feedback.is_none());
        });
    }

    #[test]
    fn a_covered_image_failure_keeps_its_full_display_time() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);
            let now = Instant::now();
            let reader = &mut inbox.web_mail;
            reader
                .image_feedback
                .as_ref()
                .unwrap()
                .banner_visible
                .set(Some(false));
            let mut shown = Shown::new(
                Weak::new(),
                None,
                false,
                false,
                Some(Prompt::NativeUnavailable {
                    verified: true,
                    always: false,
                    failure: malformed_native_image(),
                    retried: false,
                }),
            );
            shown.image_consent = true;
            let mut frames = HashMap::from([("newer".into(), shown.frame(now))]);
            let session = &mut inbox.session;
            session.show_toast("A higher-priority notice", false);
            let hidden = reader.image_notice(session, &mut frames, now, cx);
            assert_eq!(
                session
                    .status_notice()
                    .or(hidden.as_ref().map(|notice| &notice.toast))
                    .unwrap()
                    .text,
                "A higher-priority notice"
            );

            let uncovered_at = now + 2 * IMAGE_FAILURE_NOTICE;
            session.clear_toast();
            let set_banner = |reader: &Reader, visible| {
                reader
                    .image_feedback
                    .as_ref()
                    .unwrap()
                    .banner_visible
                    .set(Some(visible));
            };
            set_banner(reader, true);
            assert!(
                reader
                    .image_notice(session, &mut frames, uncovered_at, cx)
                    .is_none()
            );
            let revealed_at = uncovered_at + IMAGE_FAILURE_NOTICE;
            set_banner(reader, false);
            let revealed = reader
                .image_notice(session, &mut frames, revealed_at, cx)
                .expect("the covered failure was still available");
            let original = Toast::with_hint("Image unavailable", "i".into(), " to retry");
            assert_eq!(revealed.toast, original);

            // Serving the notice to the status slot may still leave it
            // waiting for the outgoing text to finish fading.
            let painted_at = revealed_at + motion::FADE;
            let paint = revealed.failure_paint.unwrap();
            assert_eq!(paint.until.get(), None);
            paint.painted(painted_at, cx);
            let expires_at = painted_at + IMAGE_FAILURE_NOTICE;
            assert_eq!(paint.until.get(), Some(expires_at));
            assert_eq!(
                reader
                    .image_notice(
                        session,
                        &mut frames,
                        expires_at - Duration::from_millis(1),
                        cx
                    )
                    .map(|notice| notice.toast),
                Some(original)
            );
            assert!(
                reader
                    .image_notice(session, &mut frames, expires_at, cx)
                    .is_none()
            );
        });
    }

    #[test]
    fn prompt_actions_keep_the_clicked_id_with_list_focus() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            assert_eq!(reading_key_target(&inbox.session), Some("newer"));
            // The prompt forwards its own stable ID even when the keyboard
            // still targets the newest card in the split view.
            inbox.html_reading_action("older", Action::AllowMessageImages, cx);
            assert!(inbox.web_mail.allowed_once.contains_key("older"));
            assert!(!inbox.web_mail.allowed_once.contains_key("newer"));
            inbox.html_reading_action("older", Action::AllowSenderImages, cx);
            assert!(inbox.web_mail.known_sender(Some("older@example.test")).1);
            assert!(!inbox.web_mail.known_sender(Some("newer@example.test")).1);
            inbox.html_reading_key_action(Action::AllowMessageImages, cx);
            assert!(inbox.web_mail.allowed_once.contains_key("newer"));
            inbox.click_html_action("older", Action::AllowMessageImages, cx);
            assert_eq!(inbox.session.pane, Pane::Conversation);
            assert!(inbox.message_selected());
            assert_eq!(reading_key_target(&inbox.session), Some("older"));
        });
    }

    #[test]
    fn image_consent_preserves_each_messages_renderer() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.html_reading_action("newer", Action::ToggleWebView, cx);
            inbox.html_reading_action("older", Action::AllowMessageImages, cx);
            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);
            inbox.html_reading_action("older", Action::AllowSenderImages, cx);
            assert!(inbox.web_mail.allowed_once.contains_key("older"));
            assert!(inbox.web_mail.allowed_once.contains_key("newer"));
            assert!(
                !inbox
                    .web_mail
                    .prefers_message_web(&inbox.session.messages[0])
            );
            assert!(
                inbox
                    .web_mail
                    .prefers_message_web(&inbox.session.messages[1])
            );

            inbox.html_reading_action("newer", Action::ToggleWebView, cx);
            assert!(
                !inbox
                    .web_mail
                    .prefers_message_web(&inbox.session.messages[1])
            );
            assert!(inbox.web_mail.allowed_once.contains_key("newer"));
        });
    }

    #[test]
    fn revoking_images_cancels_the_native_download() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            let frames = |inbox: &mut Inbox, cx: &mut Context<Inbox>| {
                let now = Instant::now();
                inbox.web_mail.frames(
                    &inbox.session.messages,
                    (Some(0), &[true, true], &HashSet::new()),
                    &inbox.theme,
                    500.,
                    (Motion::new(false), now, now),
                    cx,
                )
            };
            let blocked = frames(inbox, cx);
            let blocked = &blocked["older"];
            assert!(matches!(blocked.body, Body::Native));
            assert!(matches!(
                blocked.prompt.as_ref().unwrap().incoming,
                Some(Prompt::Blocked { verified: true })
            ));
            assert!(!blocked.image_consent);
            let images = blocked.native_image_frame().unwrap();
            assert!(!images.loading);
            assert!(images.pictures.is_none());
            // This frame must schedule neither the native HTTP job nor a
            // WebKit snapshot. The consent step below exercises scheduling.
            assert!(!inbox.web_mail.native_images.awaiting());
            assert!(inbox.web_mail.pending.is_none());

            inbox.click_html_action("older", Action::AllowMessageImages, cx);
            let loading = frames(inbox, cx);
            assert!(matches!(loading["older"].body, Body::Native));
            assert!(loading["older"].native_image_frame().unwrap().loading);
            assert!(inbox.web_mail.native_images.awaiting());
            assert!(inbox.web_mail.pending.is_none());

            for cursor in [Some(1), None] {
                let now = Instant::now();
                inbox.web_mail.frames(
                    &inbox.session.messages,
                    (cursor, &[false, true], &HashSet::new()),
                    &inbox.theme,
                    500.,
                    (Motion::new(false), now, now),
                    cx,
                );
                assert!(inbox.web_mail.native_images.awaiting());
            }

            inbox.html_reading_action("older", Action::AllowSenderImages, cx);
            assert!(inbox.web_mail.known_sender(Some("older@example.test")).1);
            inbox.html_reading_action("older", Action::BlockSenderImages, cx);
            assert!(!inbox.web_mail.native_images.awaiting());
            assert!(!inbox.web_mail.allowed_once.contains_key("older"));
            let blocked = frames(inbox, cx);
            assert!(matches!(blocked["older"].body, Body::Native));
            assert!(!blocked["older"].image_consent);
            assert!(!blocked["older"].native_image_frame().unwrap().loading);
        });
    }

    #[test]
    fn downloads_share_only_the_consented_body_and_revoke_replaces_the_cache() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            let key = |inbox: &Inbox| {
                let message = &inbox.session.messages[1];
                let Rich::Html(body) = &message.rich else {
                    panic!("HTML fixture");
                };
                inbox.web_mail.key(message, body, &inbox.theme, 500, false)
            };
            assert!(inbox.web_mail.image_downloads.job(&key(inbox)).is_none());
            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);
            let allowed = key(inbox);
            let downloads = &mut inbox.web_mail.image_downloads;
            let native = downloads.job(&allowed).unwrap();
            let web = downloads
                .job(&Key {
                    width: 450,
                    ..allowed.clone()
                })
                .unwrap();
            assert!(native.shares_cache(&web));
            let other = downloads
                .job(&Key {
                    mail: Arc::new(WebMail::prepare("<img src='https://example.test/image'>")),
                    ..allowed.clone()
                })
                .unwrap();
            assert!(!native.shares_cache(&other));
            let other_account = Reader::default().image_downloads.job(&allowed).unwrap();
            assert!(!native.shares_cache(&other_account));

            inbox.web_mail.close_thread();
            assert!(!native.active());
            let reopened = inbox.web_mail.image_downloads.job(&allowed).unwrap();
            assert!(reopened.active());
            assert!(reopened.shares_cache(&native));

            inbox.html_reading_action("newer", Action::BlockSenderImages, cx);
            assert!(!reopened.active());
            inbox.html_reading_action("newer", Action::ToggleWebView, cx);
            let blocked = key(inbox);
            assert!(!blocked.images);
            inbox.web_mail.request_snapshot(&[blocked], cx);
            let pending = inbox.web_mail.pending.as_ref().unwrap();
            assert!(!pending.allowed.load(Ordering::Acquire));
            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);
            let fresh = inbox.web_mail.image_downloads.job(&key(inbox)).unwrap();
            assert!(fresh.active());
            assert!(!fresh.shares_cache(&reopened));
        });
    }

    #[test]
    fn refreshing_sender_preferences_keeps_unrelated_images_and_pending_loads() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.html_reading_action("older", Action::ToggleWebView, cx);
            inbox.html_reading_action("newer", Action::ToggleWebView, cx);
            inbox.html_reading_action("older", Action::AllowMessageImages, cx);
            inbox.html_reading_action("older", Action::AllowSenderImages, cx);
            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);

            let width = 450;
            let keys: Vec<_> = inbox
                .session
                .messages
                .iter()
                .map(|message| {
                    let Rich::Html(body) = &message.rich else {
                        panic!("HTML fixture");
                    };
                    inbox
                        .web_mail
                        .key(message, body, &inbox.theme, width, false)
                })
                .collect();
            for key in &keys {
                assert!(key.images);
                inbox.web_mail.cache.push_back(Cached {
                    key: key.clone(),
                    picture: Some(snapshot()),
                    overflow: None,
                    image_failure: None,
                });
            }
            let now = Instant::now();
            inbox.web_mail.frames(
                &inbox.session.messages,
                (Some(1), &[true, true], &HashSet::new()),
                &inbox.theme,
                width as f32,
                (Motion::new(false), now, now),
                cx,
            );
            assert!(inbox.web_mail.shown["older"].body.is_web());
            let Body::Web(newer) = &inbox.web_mail.shown["newer"].body else {
                panic!("newer snapshot has not landed");
            };
            let newer_image = newer.image.clone();

            // The newer card is showing its current raster while its next
            // render is pending. No real image download is needed in this test.
            let pending = Arc::new(AtomicBool::new(true));
            inbox.web_mail.pending = Some(Pending {
                key: Key {
                    width: width + 16,
                    ..keys[1].clone()
                },
                allowed: pending.clone(),
                _task: gpui::Task::ready(()),
            });
            let mut preferences = inbox.web_mail.preferences.clone();
            preferences.get_mut("older@example.test").unwrap().1 = false;
            inbox.web_mail.refresh_sender_preferences(preferences, cx);

            let reader = &inbox.web_mail;
            assert!(!reader.known_sender(Some("older@example.test")).1);
            assert!(!reader.allowed_once.contains_key("older"));
            assert!(reader.prefers_message_web(&inbox.session.messages[0]));
            assert!(matches!(reader.shown["older"].body, Body::Native));
            assert!(reader.entry(&keys[0]).is_none());
            assert!(reader.allowed_once.contains_key("newer"));
            assert!(reader.prefers_message_web(&inbox.session.messages[1]));
            assert!(
                matches!(reader.shown.get("newer").map(|shown| &shown.body), Some(Body::Web(picture))
                    if Arc::ptr_eq(&picture.image, &newer_image)),
                "the other sender's visible snapshot disappeared",
            );
            assert!(reader.entry(&keys[1]).is_some());
            assert_eq!(reader.pending.as_ref().unwrap().key.id, "newer");
            assert!(pending.load(Ordering::Acquire));

            inbox
                .web_mail
                .revoke_sender_images("newer@example.test", cx);
            assert!(inbox.web_mail.pending.is_none());
            assert!(!pending.load(Ordering::Acquire));
        });
    }

    #[test]
    fn revoking_during_a_renderer_fade_keeps_the_native_text_until_web_is_blocked() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            let now = Instant::now();
            let motion = Motion::new(true);
            let frames = |inbox: &mut Inbox, cx: &mut Context<Inbox>, at| {
                inbox.web_mail.frames(
                    &inbox.session.messages,
                    (Some(1), &[true, true], &HashSet::new()),
                    &inbox.theme,
                    500.,
                    (motion, at, at),
                    cx,
                )
            };
            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);
            frames(inbox, cx, now);
            inbox.html_reading_action("newer", Action::ToggleWebView, cx);
            let pending = frames(inbox, cx, now);
            assert!(matches!(pending["newer"].body, Body::Native));
            assert!(pending["newer"].native_image_frame().unwrap().loading);
            assert_eq!(pending["newer"].pending_tag, motion::ARRIVE_FROM);

            let reader = &mut inbox.web_mail;
            let key = reader.pending.as_ref().unwrap().key.clone();
            assert!(key.images);
            let picture = snapshot();
            reader.cache.push_back(Cached {
                key: key.clone(),
                picture: Some(picture.clone()),
                overflow: None,
                image_failure: None,
            });
            let before_revoke = frames(inbox, cx, now + motion::QUICK);
            assert!(matches!(before_revoke["newer"].body, Body::Web(_)));
            assert!(matches!(
                before_revoke["newer"].outgoing,
                Some(Body::Native)
            ));
            assert!(before_revoke["newer"].native_image_frame().unwrap().loading);

            inbox.html_reading_action("newer", Action::BlockSenderImages, cx);
            for at in [now + motion::QUICK, now + motion::FADE * 3] {
                let blocked = frames(inbox, cx, at);
                let frame = &blocked["newer"];
                assert!(matches!(frame.body, Body::Native));
                assert_eq!(frame.body_alpha, [0., 1.]);
                assert!(frame.outgoing.is_none());
                assert!(frame.native_image_frame().unwrap().pictures.is_none());
                assert!(!frame.native_image_frame().unwrap().loading);
                assert!(!frame.image_consent);
                assert!(frame.pending_tag >= motion::ARRIVE_FROM);
            }
            assert!(!inbox.web_mail.shown["newer"].holds(&picture.image));
            let blocked_key = inbox.web_mail.pending.as_ref().unwrap().key.clone();
            assert!(!blocked_key.images);
            inbox.web_mail.cache.push_back(Cached {
                key: blocked_key,
                picture: Some(snapshot()),
                overflow: None,
                image_failure: None,
            });
            let ready_at = now + motion::FADE * 4;
            let ready = frames(inbox, cx, ready_at);
            assert!(matches!(ready["newer"].body, Body::Web(_)));
            assert!(matches!(ready["newer"].outgoing, Some(Body::Native)));
            ready["newer"]
                .renderer_painted
                .as_ref()
                .unwrap()
                .set(Some(ready_at));
            frames(inbox, cx, ready_at);
            let fading_caption = frames(inbox, cx, ready_at + motion::QUICK / 2);
            assert_eq!(fading_caption["newer"].body_alpha, [1., 0.]);
            assert!((0. ..1.).contains(&fading_caption["newer"].blocked_tile_alpha));
            let reallow_at = ready_at + motion::QUICK / 2;
            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);
            let reallowed = frames(inbox, cx, reallow_at);
            let frame = &reallowed["newer"];
            assert!(frame.image_consent);
            assert!(frame.blocked_native_fade);
            assert_eq!(frame.body_alpha, fading_caption["newer"].body_alpha);
            let caption = frame.native_image_frame().unwrap();
            assert_eq!(
                caption.progress,
                fading_caption["newer"]
                    .native_image_frame()
                    .unwrap()
                    .progress
            );
            assert!(!caption.loading);
            assert!(caption.pictures.is_none());
            assert!(matches!(
                frame.prompt.as_ref().unwrap().incoming,
                Some(Prompt::Loading { .. })
            ));
            let fading_web = frames(inbox, cx, ready_at + motion::QUICK * 3 / 2);
            assert!(fading_web["newer"].body_alpha[1] > 0.);
            assert_eq!(fading_web["newer"].blocked_tile_alpha, 0.);

            let allowed_key = inbox.web_mail.pending.as_ref().unwrap().key.clone();
            assert!(allowed_key.images);
            let allowed = snapshot();
            inbox.web_mail.cache.push_back(Cached {
                key: allowed_key,
                picture: Some(allowed.clone()),
                overflow: None,
                image_failure: None,
            });
            let before_second_revoke = frames(inbox, cx, ready_at + motion::QUICK * 3 / 2);
            assert!(matches!(
                before_second_revoke["newer"].outgoing,
                Some(Body::Native)
            ));
            assert_eq!(
                before_second_revoke["newer"].body_alpha,
                fading_web["newer"].body_alpha
            );
            assert!(!inbox.web_mail.shown["newer"].holds(&allowed.image));
            inbox.html_reading_action("newer", Action::BlockSenderImages, cx);
            let blocked_again = frames(inbox, cx, ready_at + motion::QUICK * 3 / 2);
            assert_eq!(
                blocked_again["newer"].body_alpha,
                fading_web["newer"].body_alpha
            );
            assert!(matches!(
                blocked_again["newer"].outgoing,
                Some(Body::Native)
            ));
            assert!(!inbox.web_mail.shown["newer"].holds(&allowed.image));
        });
    }

    #[test]
    fn reallowing_before_the_blocked_web_raster_preserves_the_native_caption() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            let now = Instant::now();
            let frames = |inbox: &mut Inbox, cx: &mut Context<Inbox>, at| {
                inbox.web_mail.frames(
                    &inbox.session.messages,
                    (Some(1), &[true, true], &HashSet::new()),
                    &inbox.theme,
                    500.,
                    (Motion::new(true), at, at),
                    cx,
                )
            };
            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);
            frames(inbox, cx, now);
            inbox.html_reading_action("newer", Action::ToggleWebView, cx);
            frames(inbox, cx, now + motion::QUICK);
            inbox.html_reading_action("newer", Action::BlockSenderImages, cx);
            frames(inbox, cx, now + motion::QUICK);
            let grant = now + motion::QUICK + RENDERER_EXIT / 2;
            let before = frames(inbox, cx, grant);
            let from = before["newer"].native_image_frame().unwrap().progress;
            assert!((motion::ARRIVE_FROM..1.).contains(&from));

            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);
            let start = frames(inbox, cx, grant);
            let caption = start["newer"].native_image_frame().unwrap();
            assert!(start["newer"].image_consent);
            assert!(start["newer"].native_caption_is_blocked());
            assert_eq!(start["newer"].body_alpha, [0., 1.]);
            assert_eq!(caption.progress, from);
            assert!(!caption.loading);
            assert!(caption.pictures.is_none());

            let leaving = frames(inbox, cx, grant + RENDERER_EXIT / 2);
            assert!(leaving["newer"].native_caption_is_blocked());
            assert!(leaving["newer"].native_image_frame().unwrap().progress < from);
            let arriving = frames(inbox, cx, grant + RENDERER_EXIT + PROMPT_ENTER / 2);
            let caption = arriving["newer"].native_image_frame().unwrap();
            assert!(!arriving["newer"].native_caption_is_blocked());
            assert!(caption.loading);
            assert!((1..u8::MAX).contains(&caption.caption_opacity));
            assert!(caption.pictures.is_none());
        });
    }

    fn snapshot() -> Snapshot {
        snapshot_with_size(1, 1)
    }

    fn snapshot_with_size(width: u32, height: u32) -> Snapshot {
        Snapshot {
            image: Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                image::Frame::new(image::RgbaImage::new(width, height))
            ])),
            width: width as f32,
            height: height as f32,
            css_width: width as f32,
            wide: false,
            clipped: false,
            document_height: height as f32,
            resume_heading: None,
            last_row_color: Some(0),
            links: Arc::default(),
            text: None,
            fallback_links: Arc::default(),
            remote_rasters: Arc::default(),
            scroll_anchors: Arc::default(),
        }
    }

    #[test]
    fn a_cold_web_landing_does_not_overshoot_as_the_body_grows() {
        check_cold_web_landing(false, false);
    }

    #[test]
    fn an_aligned_web_header_stays_in_place_as_the_body_grows() {
        check_cold_web_landing(true, false);
    }

    #[test]
    fn a_settled_web_opening_follows_later_growth_at_the_scroll_end() {
        check_cold_web_landing(true, true);
    }

    fn check_cold_web_landing(aligned: bool, follow_after_opening: bool) {
        use gpui::VisualTestContext;

        let (mut app, handle) = super::super::tests::pending_inbox();
        let width = if aligned { 490. } else { 1280. };
        app.simulate_window_resize(handle.into(), gpui::size(px(width), px(900.)));
        let mut view = VisualTestContext::from_window(*handle, &app);
        handle
            .update(&mut app, |inbox, _, _| {
                split_view(inbox);
                inbox.session.loading = false;
                inbox.session.messages[0].expanded = false;
                inbox.session.message_cursor = 1;
                inbox.motion.motion = Motion::new(false);
                inbox
                    .web_mail
                    .preferences
                    .insert("newer@example.test".into(), (Some(true), false));
                if aligned {
                    inbox.session.pane = Pane::Conversation;
                    inbox.preview_padding = true;
                    inbox.preview_laid_out = true;
                    inbox.land_on_reader();
                } else {
                    inbox.release_landing();
                }
            })
            .unwrap();
        view.update(|window, app| window.draw(app).clear());
        let header = |inbox: &Inbox| {
            ScrollAnchor::capture_message(&inbox.conv_scroll, 1, inbox.conv_message_start)
                .expect("cursor header is visible")
                .y
        };
        let before = handle
            .update(&mut app, |inbox, _, _| {
                assert!(matches!(
                    inbox.web_mail.shown["newer"].body,
                    Body::Placeholder
                ));
                assert!(inbox.conv_layout_current);
                let before = header(inbox);
                if aligned {
                    assert!(before.abs() <= px(1.));
                    assert!(inbox.conv_scroll.offset().y < px(0.));
                } else {
                    assert!(before > px(0.));
                }
                let message = &inbox.session.messages[1];
                let Rich::Html(body) = &message.rich else {
                    panic!("HTML fixture")
                };
                let width = inbox.painted_reader.unwrap().columns.header.width.round() as i32;
                let key = inbox
                    .web_mail
                    .key(message, body, &inbox.theme, width, false);
                inbox.web_mail.cache.push_front(Cached {
                    key,
                    picture: Some(snapshot_with_size(
                        width as u32,
                        if follow_after_opening { 500 } else { 900 },
                    )),
                    overflow: None,
                    image_failure: None,
                });
                inbox.motion.motion = Motion::new(true);
                inbox.land_on_reader();
                before
            })
            .unwrap();
        view.update(|window, app| window.draw(app).clear());
        let from = handle
            .update(&mut app, |inbox, _, _| {
                assert!(
                    inbox.web_mail.shown["newer"]
                        .frame(inbox.frame_now)
                        .opening_web()
                );
                assert_eq!(header(inbox), before);
                if aligned {
                    assert!(inbox.body_landing.is_none());
                    None
                } else {
                    let (from, _) = inbox
                        .body_landing
                        .expect("first Web frame starts a landing");
                    assert_eq!(from, inbox.conv_scroll.bounds().top() + before);
                    Some(from)
                }
            })
            .unwrap();
        let mut previous = before;
        for step in 1..=40 {
            let progress = step as f32 / 40.;
            handle
                .update(&mut app, |inbox, _, _| {
                    let now = inbox.motion.clock.now();
                    let shown = inbox.web_mail.shown.get_mut("newer").unwrap();
                    shown.renderer_painted = None;
                    shown.fade = Some(Transition::new(
                        now - RENDERER_CHANGE.mul_f32(progress),
                        RENDERER_CHANGE,
                    ));
                    if let Some(from) = from {
                        inbox.body_landing = Some((
                            from,
                            Transition::new(now - motion::PANE.mul_f32(progress), motion::PANE),
                        ));
                    }
                })
                .unwrap();
            view.update(|window, app| window.draw(app).clear());
            let y = handle
                .update(&mut app, |inbox, _, _| header(inbox))
                .unwrap();
            assert!(y >= px(-1.), "step {step}: header overshot by {:?}", -y);
            assert!(y <= previous + px(1.), "step {step}: header moved back");
            previous = y;
        }
        assert!(previous.abs() <= px(1.));
        if follow_after_opening {
            let former_end = handle
                .update(&mut app, |inbox, _, _| {
                    let end = inbox.conv_scroll.max_offset().height;
                    assert_eq!(inbox.conv_scroll.offset().y, -end);
                    let shown = &inbox.web_mail.shown["newer"];
                    assert!(!shown.frame(inbox.frame_now).animating());
                    let key = shown.picture_key.clone().unwrap();
                    let picture = snapshot_with_size(key.width as u32, 1300);
                    inbox.web_mail.cache.push_front(Cached {
                        key,
                        picture: Some(picture),
                        overflow: None,
                        image_failure: None,
                    });
                    end
                })
                .unwrap();
            view.update(|window, app| window.draw(app).clear());
            handle
                .update(&mut app, |inbox, _, _| {
                    let now = inbox.motion.clock.now();
                    let shown = inbox.web_mail.shown.get_mut("newer").unwrap();
                    shown.fade = Some(Transition::new(now - motion::FADE / 2, motion::FADE));
                })
                .unwrap();
            view.update(|window, app| window.draw(app).clear());
            handle
                .update(&mut app, |inbox, _, _| {
                    let end = inbox.conv_scroll.max_offset().height;
                    assert!(end > former_end);
                    assert_eq!(
                        inbox.conv_scroll.offset().y,
                        -end,
                        "later passive growth should keep the tail in view"
                    );
                })
                .unwrap();
        }
    }

    #[test]
    fn cached_search_preview_refreshes_when_the_web_placeholder_leaves() {
        super::super::tests::with_pending_inbox(|inbox, _| {
            split_view(inbox);
            inbox.session.search.insert(Default::default()).editing = true;
            let now = Instant::now();
            let mut shown = Shown::new(Weak::new(), None, true, false, None);
            shown.update(Body::Web(snapshot()), None, true, Motion::new(true), now);
            let opening = shown.frame(now);
            assert!(opening.opening_web());
            // Exercise cache identity independently of the animation gate.
            let mut web = HashMap::from([("newer".into(), opening)]);
            let (opening_revision, _) = inbox
                .search_preview_for(
                    (true, true),
                    false,
                    "Subject",
                    (super::super::ReaderColumns::split(800., 15.), 0.),
                    &web,
                )
                .unwrap();

            shown.finish_body_fade();
            web.insert("newer".into(), shown.frame(now));
            let (settled_revision, _) = inbox
                .search_preview_for(
                    (true, true),
                    false,
                    "Subject",
                    (super::super::ReaderColumns::split(800., 15.), 0.),
                    &web,
                )
                .unwrap();
            assert_ne!(opening_revision, settled_revision);
        });
    }

    #[test]
    fn cached_search_preview_refreshes_when_the_image_prompt_height_changes() {
        super::super::tests::with_pending_inbox(|inbox, _| {
            split_view(inbox);
            inbox.session.search.insert(Default::default()).editing = true;
            let now = Instant::now();
            let picture = snapshot();
            let mut shown = Shown::new(Weak::new(), Some(picture.clone()), false, false, None);
            shown.update(
                Body::Web(picture),
                Some(Prompt::Blocked { verified: true }),
                true,
                Motion::new(true),
                now,
            );
            let opening = shown.frame(now + motion::FADE / 2);
            let settled = shown.frame(now + motion::FADE);
            assert!(opening.prompt.as_ref().unwrap().height < 1.);
            assert_eq!(settled.prompt.as_ref().unwrap().height, 1.);
            let mut web = HashMap::from([("newer".into(), opening)]);
            let (opening_revision, _) = inbox
                .search_preview_for(
                    (true, true),
                    false,
                    "Subject",
                    (super::super::ReaderColumns::split(800., 15.), 0.),
                    &web,
                )
                .unwrap();

            web.insert("newer".into(), settled);
            let (settled_revision, _) = inbox
                .search_preview_for(
                    (true, true),
                    false,
                    "Subject",
                    (super::super::ReaderColumns::split(800., 15.), 0.),
                    &web,
                )
                .unwrap();
            assert_ne!(opening_revision, settled_revision);
        });
    }

    #[test]
    fn toggling_to_a_taller_web_view_keeps_the_selected_header_in_place() {
        check_web_view_landing(1, "w", false);
    }

    #[test]
    fn toggling_to_a_taller_web_view_keeps_the_first_card_in_place() {
        check_web_view_landing(0, "w", false);
    }

    #[test]
    fn toggling_to_a_shorter_web_view_keeps_the_selected_header_in_place() {
        check_web_view_landing(1, "w", true);
    }

    #[test]
    fn loading_images_keeps_the_selected_header_in_place() {
        check_web_view_landing(1, "i", false);
    }

    #[test]
    fn loading_images_in_web_view_keeps_the_text_at_the_viewport_top() {
        for (animate, line_growth) in [(false, 240.), (true, 240.), (true, 0.)] {
            check_web_image_landing(animate, line_growth);
        }
    }

    fn check_web_image_landing(animate: bool, line_growth: f32) {
        let (mut app, window) = super::super::tests::pending_inbox();
        window
            .update(&mut app, |inbox, window, cx| {
                split_view(inbox);
                inbox.session.pane = Pane::Conversation;
                inbox.session.loading = false;
                inbox.session.messages[1].expanded = false;
                inbox.session.message_cursor = 0;
                inbox
                    .web_mail
                    .preferences
                    .insert("older@example.test".into(), (Some(true), false));
                window.focus(&inbox.focus);
                cx.notify();
            })
            .unwrap();
        let put_snapshot = |inbox: &mut Inbox, height, images| {
            let message = &inbox.session.messages[0];
            let Rich::Html(body) = &message.rich else {
                panic!("HTML fixture");
            };
            let width = inbox.painted_reader.unwrap().columns.header.width.round() as i32;
            let mut key = inbox
                .web_mail
                .key(message, body, &inbox.theme, width, false);
            key.images = images;
            let mut picture = snapshot_with_size(key.width as u32, height);
            let y = if images { 100. + line_growth } else { 100. };
            picture.scroll_anchors = Arc::new([webview::WebAnchor {
                text: true,
                lines: vec![[y, y + 20.]],
            }]);
            inbox.web_mail.cache.push_back(Cached {
                key,
                picture: Some(picture),
                overflow: None,
                image_failure: None,
            });
        };
        window
            .update(&mut app, |inbox, _, cx| {
                put_snapshot(inbox, 1600, false);
                inbox.motion.motion = Motion::new(false);
                cx.notify();
            })
            .unwrap();
        window
            .update(&mut app, |inbox, _, cx| {
                inbox.release_landing();
                inbox.conv_scroll.set_offset(gpui::point(px(0.), px(-400.)));
                cx.notify();
            })
            .unwrap();
        let initial_height = window
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.conv_scroll.offset().y, px(-400.));
                assert!(matches!(inbox.web_mail.shown["older"].body, Body::Web(_)));
                put_snapshot(inbox, 1840, true);
                inbox.motion.motion = Motion::new(animate);
                inbox.conv_scroll.bounds_for_item(0).unwrap().size.height
            })
            .unwrap();
        app.dispatch_keystroke(window.into(), gpui::Keystroke::parse("i").unwrap());
        if animate {
            for fraction in [0.25, 0.5, 1.] {
                window
                    .update(&mut app, |inbox, _, cx| {
                        let now = inbox.motion.clock.now();
                        let duration = motion::FADE;
                        let shown = inbox.web_mail.shown.get_mut("older").unwrap();
                        shown.fade =
                            Some(Transition::new(now - duration.mul_f32(fraction), duration));
                        cx.notify();
                    })
                    .unwrap();
                window
                    .update(&mut app, |inbox, _, _| {
                        let height = inbox.conv_scroll.bounds_for_item(0).unwrap().size.height;
                        let growth = height - initial_height;
                        assert!(growth > px(0.));
                        let line_growth = growth * (line_growth / 240.);
                        assert!(
                            (inbox.conv_scroll.offset().y + px(400.) + line_growth).abs() <= px(1.)
                        );
                    })
                    .unwrap();
            }
        }
        window.update(&mut app, |_, _, cx| cx.notify()).unwrap();
        window
            .update(&mut app, |inbox, _, _| {
                assert!((inbox.conv_scroll.offset().y + px(400. + line_growth)).abs() <= px(1.));
            })
            .unwrap();
    }

    #[test]
    fn loading_images_above_the_reader_cursor_keeps_its_header_in_place() {
        let (mut app, window) = super::super::tests::pending_inbox();
        window
            .update(&mut app, |inbox, window, cx| {
                split_view(inbox);
                inbox.session.loading = false;
                inbox.session.messages[1].rich = Rich::Plain;
                let mut tail = inbox.session.messages[1].clone();
                tail.id = "plain-tail".into();
                tail.body = crate::text_render::render_stored_body(
                    Some(&"A longer plain-text message.\n\n".repeat(48)),
                    "",
                    "Plans",
                );
                inbox.session.messages.push(tail);
                inbox.release_landing();
                window.focus(&inbox.focus);
                cx.notify();
            })
            .unwrap();
        let selected_y = |inbox: &Inbox| {
            inbox.conv_scroll.bounds_for_item(1).unwrap().top() + inbox.conv_scroll.offset().y
        };
        let (original_y, original_height, snapshot_id) = window
            .update(&mut app, |inbox, _, _| {
                assert_eq!(inbox.session.message_cursor, 1);
                assert_eq!(reading_key_target(&inbox.session), Some("older"));
                assert_eq!(inbox.conv_scroll.offset().y, px(0.));
                assert!(inbox.conv_scroll.max_offset().height > px(0.));
                let viewport = inbox.conv_scroll.bounds();
                let original_y = selected_y(inbox);
                assert!(original_y > viewport.top() && original_y < viewport.bottom());
                let target = &inbox.session.messages[0];
                let Rich::Html(body) = &target.rich else {
                    panic!("HTML fixture");
                };
                let width = inbox.painted_reader.unwrap().columns.header.width.round() as i32;
                let mut key = inbox.web_mail.key(target, body, &inbox.theme, width, false);
                key.images = true;
                let height = inbox.conv_scroll.bounds_for_item(0).unwrap().size.height;
                let picture =
                    snapshot_with_size(width as u32, f32::from(height).ceil() as u32 + 200);
                let snapshot_id = picture.image.id;
                inbox.web_mail.cache.push_back(Cached {
                    key,
                    picture: Some(picture),
                    overflow: None,
                    image_failure: None,
                });
                inbox
                    .web_mail
                    .preferences
                    .insert("older@example.test".into(), (Some(true), false));
                (original_y, height, snapshot_id)
            })
            .unwrap();
        app.dispatch_keystroke(window.into(), gpui::Keystroke::parse("i").unwrap());
        for elapsed in [RENDERER_CHANGE / 2, RENDERER_CHANGE] {
            window
                .update(&mut app, |inbox, _, cx| {
                    let now = inbox.motion.clock.now();
                    let shown = inbox.web_mail.shown.get_mut("older").unwrap();
                    assert!(
                        matches!(&shown.body, Body::Web(picture) if picture.image.id == snapshot_id)
                    );
                    shown.renderer_painted = None;
                    shown.fade = Some(Transition::new(now - elapsed, RENDERER_CHANGE));
                    cx.notify();
                })
                .unwrap();
            window
                .update(&mut app, |inbox, _, _| {
                    assert_eq!(inbox.session.message_cursor, 1);
                    assert!(
                        inbox.conv_scroll.bounds_for_item(0).unwrap().size.height > original_height
                    );
                    assert_eq!(selected_y(inbox), original_y);
                })
                .unwrap();
        }
    }

    fn check_web_view_landing(selected: usize, binding: &str, shorter: bool) {
        let loads_images = binding == "i";
        let (mut app, window) = super::super::tests::pending_inbox();
        // GPUI draws notified test windows synchronously. Keep the executor
        // parked so the inbox's startup reply cannot replace the fixture.
        window
            .update(&mut app, |inbox, window, cx| {
                split_view(inbox);
                inbox.session.pane = Pane::Conversation;
                inbox.session.message_cursor = selected;
                inbox.session.loading = false;
                if selected == 0 {
                    inbox.session.messages[0].body_state = fell_core::BodyState::Stored;
                    inbox.session.messages[0].expanded = true;
                }
                inbox.session.messages[0].rich =
                    Rich::Html(Arc::new(crate::mail_body::prepare_html(
                        &"<p>The path leads down to the pier.</p>".repeat(24),
                        &[],
                    )));
                if loads_images {
                    inbox.session.messages[0].expanded = false;
                    inbox.session.messages[selected].rich =
                        Rich::Html(Arc::new(crate::mail_body::prepare_html(
                            r#"<p>The path leads down to the pier.</p><img src="https://example.test/pier.png" alt="Pier">"#,
                            &[],
                        )));
                }
                inbox.land_on_reader();
                window.focus(&inbox.focus);
                cx.notify();
            })
            .unwrap();
        let geometry = |inbox: &Inbox| {
            let card = inbox.conv_scroll.bounds_for_item(selected).unwrap();
            (card.top() + inbox.conv_scroll.offset().y, card.size.height)
        };
        let (original_y, original_height, message_id, snapshot_id) = window
            .update(&mut app, |inbox, _, _| {
                let (y, height) = geometry(inbox);
                if selected == 0 {
                    assert_eq!(y, inbox.conv_scroll.bounds().top());
                    assert_eq!(inbox.conv_scroll.offset().y, px(0.));
                    assert!(inbox.conv_scroll.max_offset().height > px(0.));
                } else {
                    assert!(y > inbox.conv_scroll.bounds().top());
                    assert_eq!(
                        inbox.conv_scroll.offset().y,
                        -inbox.conv_scroll.max_offset().height
                    );
                }
                let message = &inbox.session.messages[selected];
                let Rich::Html(body) = &message.rich else {
                    panic!("HTML fixture");
                };
                let width = inbox
                    .painted_reader
                    .unwrap()
                    .columns
                    .header
                    .width
                    .round()
                    .clamp(1., 1600.) as i32;
                let mut key = inbox
                    .web_mail
                    .key(message, body, &inbox.theme, width, false);
                key.images = loads_images;
                let picture_height = if shorter {
                    48
                } else if loads_images {
                    f32::from(inbox.conv_scroll.bounds().size.height).ceil() as u32 + 160
                } else {
                    f32::from(height).ceil() as u32 + 160
                };
                let picture = snapshot_with_size(key.width as u32, picture_height);
                let snapshot_id = picture.image.id;
                inbox.web_mail.cache.push_back(Cached {
                    key,
                    picture: Some(picture),
                    overflow: None,
                    image_failure: None,
                });
                if loads_images {
                    inbox
                        .web_mail
                        .preferences
                        .insert(message.email.clone(), (Some(true), false));
                }
                (y, height, message.id.clone(), snapshot_id)
            })
            .unwrap();
        app.dispatch_keystroke(window.into(), gpui::Keystroke::parse(binding).unwrap());
        for elapsed in [RENDERER_CHANGE / 2, RENDERER_CHANGE] {
            window
                .update(&mut app, |inbox, _, cx| {
                    let now = inbox.motion.clock.now();
                    let shown = inbox.web_mail.shown.get_mut(&message_id).unwrap();
                    assert!(
                        matches!(&shown.body, Body::Web(picture) if picture.image.id == snapshot_id)
                    );
                    shown.renderer_painted = None;
                    shown.fade = Some(Transition::new(now - elapsed, RENDERER_CHANGE));
                    cx.notify();
                })
                .unwrap();
            window
                .update(&mut app, |inbox, _, _| {
                    let (y, height) = geometry(inbox);
                    if !shorter {
                        assert!(height > original_height);
                    }
                    assert_eq!(y, original_y);
                })
                .unwrap();
        }
        if shorter {
            // The shorter card is already at the end. An ordinary scroll
            // key releases the anchor but must keep the same scroll range.
            app.dispatch_keystroke(window.into(), gpui::Keystroke::parse("down").unwrap());
            window
                .update(&mut app, |inbox, _, _| {
                    assert!(!inbox.landing.preserves_position());
                    assert_eq!(geometry(inbox).0, original_y);
                })
                .unwrap();
            // Address the same card even if the scroll key changed the
            // reading cursor. The live keyboard round trip is also captured.
            window
                .update(&mut app, |inbox, _, cx| {
                    inbox.click_html_action(&message_id, Action::ToggleWebView, cx);
                })
                .unwrap();
            window
                .update(&mut app, |inbox, _, cx| {
                    let now = inbox.motion.clock.now();
                    let shown = inbox.web_mail.shown.get_mut(&message_id).unwrap();
                    assert!(matches!(shown.body, Body::Native));
                    shown.renderer_painted = None;
                    shown.fade = Some(Transition::new(now - RENDERER_CHANGE, RENDERER_CHANGE));
                    cx.notify();
                })
                .unwrap();
            window
                .update(&mut app, |inbox, _, _| {
                    assert_eq!(geometry(inbox), (original_y, original_height));
                })
                .unwrap();
        }
    }

    #[test]
    fn switching_accounts_reschedules_a_superseded_snapshot() {
        let worker = Rc::new(webview::TestWorker::default());
        use gpui::AppContext as _;

        let mut app = gpui::TestAppContext::single();
        app.background_executor.allow_parking();
        let mut inbox = |id: &str| {
            app.new(|cx| {
                let mut inbox = Inbox::with_startup(
                    crate::mailbox::Startup {
                        keymap: Default::default(),
                        split: Some(0.4),
                        read_dwell_ms: 0,
                        error: None,
                        account_missing: true,
                        config: None,
                        path: Err("in-memory test".into()),
                    },
                    false,
                    None,
                    cx,
                );
                inbox.account_id.0 = id.into();
                inbox
            })
        };
        let first = inbox("first");
        let second = inbox("second");
        let first_key = Key {
            id: "first-account".into(),
            sender: None,
            mail: Arc::new(WebMail::prepare("<p>First account</p>")),
            width: 440,
            viewport_width: None,
            scheme: "light",
            background: Some(0xffffff),
            text: None,
            folds_open: false,
            images: false,
            output: WebOutput::FITTED,
        };
        let second_key = Key {
            id: "second-account".into(),
            mail: Arc::new(WebMail::prepare("<p>Second account</p>")),
            ..first_key.clone()
        };
        let request = |reader: &mut Reader, key: &Key, cx: &mut Context<Inbox>| {
            let key = reader.next_snapshot(std::slice::from_ref(key)).unwrap();
            let worker = worker.clone();
            reader.start_with(key.clone(), cx, move |request| async move {
                worker.render(request).await
            });
        };

        first.update(&mut app, |inbox, cx| {
            request(&mut inbox.web_mail, &first_key, cx);
        });
        app.run_until_parked();
        worker.start_next();

        second.update(&mut app, |inbox, cx| {
            request(&mut inbox.web_mail, &second_key, cx);
        });
        app.run_until_parked();
        worker.start_next();
        worker.finish(snapshot());
        app.run_until_parked();

        app.run_until_parked();
        first.update(&mut app, |inbox, cx| {
            assert!(inbox.web_mail.pending.is_none());
            assert!(inbox.web_mail.entry(&first_key).is_none());
            request(&mut inbox.web_mail, &first_key, cx);
        });
        app.run_until_parked();
        worker.start_next();
        worker.finish(snapshot());
        app.run_until_parked();

        first.update(&mut app, |inbox, _| {
            assert!(inbox.web_mail.image(&first_key).is_some());
        });
        second.update(&mut app, |inbox, _| {
            assert!(inbox.web_mail.image(&second_key).is_some());
        });
    }

    #[test]
    fn toggle_web_uses_a_message_override_without_a_sender_key() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            for email in ["unknown", "a b@example.test", "a@café.test"] {
                let mut messages = inbox.session.messages.as_slice().to_vec();
                messages[0].email = email.into();
                let mut body = crate::mail_body::prepare_html("<p>News</p>", &[]);
                body.suggested = RenderMode::Web;
                messages[0].rich = Rich::Html(Arc::new(body));
                inbox.session.set_messages(messages);

                assert!(
                    inbox
                        .web_mail
                        .prefers_message_web(&inbox.session.messages[0])
                );
                inbox.html_reading_action("older", Action::ToggleWebView, cx);
                assert!(
                    !inbox
                        .web_mail
                        .prefers_message_web(&inbox.session.messages[0])
                );
                inbox.html_reading_action("older", Action::ToggleWebView, cx);
                assert!(
                    inbox
                        .web_mail
                        .prefers_message_web(&inbox.session.messages[0])
                );
                assert!(inbox.web_mail.preferences.is_empty());
                inbox.web_mail.close_thread();
            }
        });
    }

    #[test]
    fn clipped_mail_toggles_the_sender_at_the_top_and_continues_at_the_row() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            let sender = "newer@example.test";
            inbox
                .web_mail
                .preferences
                .insert(sender.into(), (Some(true), false));
            let picture = Snapshot {
                clipped: true,
                document_height: 16_384.,
                ..snapshot()
            };
            inbox.web_mail.shown.insert(
                "newer".into(),
                Shown::new(Weak::new(), Some(picture), false, false, None),
            );
            let geometry = inbox.web_mail.shown["newer"].snapshot_geometry.clone();
            let viewport = inbox.conv_scroll.bounds();
            let height = webview::SNAPSHOT_HEIGHT_LIMIT as f32;
            geometry.set(Some((f32::from(viewport.top()), height)));
            inbox.html_reading_action("newer", Action::ToggleWebView, cx);
            assert_eq!(
                inbox.web_mail.known_sender(Some(sender)),
                (Some(false), false)
            );
            assert!(inbox.web_mail.show_native_for.is_empty());
            inbox.html_reading_action("newer", Action::ToggleWebView, cx);

            geometry.set(Some((f32::from(viewport.bottom()) - height, height)));
            inbox.html_reading_action("newer", Action::ToggleWebView, cx);
            assert!(
                !inbox
                    .web_mail
                    .prefers_message_web(&inbox.session.messages[1])
            );
            assert_eq!(
                inbox.web_mail.known_sender(Some(sender)),
                (Some(true), false)
            );
            let before_fade = height - crate::render::CLIP_FADE_HEIGHT - inbox.theme.ui_px * 1.45;
            assert_eq!(
                inbox
                    .web_mail
                    .continue_at
                    .get("newer")
                    .map(|resume| resume.fraction),
                Some(before_fade / 16_384.)
            );
            inbox.web_mail.stop();
            inbox.web_mail.prefetch(None, &inbox.theme, 460., cx);
            assert!(inbox.web_mail.show_native_for.contains("newer"));
            assert!(inbox.web_mail.continue_at.contains_key("newer"));
            let current = inbox.open_thread.clone().unwrap();
            inbox.mark_open(current, None);
            assert!(
                !inbox
                    .web_mail
                    .prefers_message_web(&inbox.session.messages[1])
            );
            inbox.mark_open("another-thread".into(), None);
            assert!(
                inbox
                    .web_mail
                    .prefers_message_web(&inbox.session.messages[1])
            );
            assert!(inbox.web_mail.continue_at.is_empty());
        });
    }

    #[test]
    fn the_continuation_key_frame_keeps_the_web_body_until_warming_finishes() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.session.pane = Pane::Conversation;
            inbox.session.message_cursor = 1;
            let source = "<p>Harbour almanac</p>".repeat(CONTINUATION_BATCH * 2 + 3)
                + "<img src='https://example.test/map' alt='Map'>";
            let body = Arc::new(crate::mail_body::prepare_html(&source, &[]));
            let message = &mut inbox.session.messages[1];
            message.rich = Rich::Html(body.clone());
            let id = message.id.clone();
            let picture = Snapshot {
                clipped: true,
                document_height: 16_384.,
                ..snapshot()
            };
            let mail = Arc::downgrade(&body.web);
            let shown = Shown::new(mail, Some(picture), false, false, None);
            let height = webview::SNAPSHOT_HEIGHT_LIMIT as f32;
            let top = f32::from(inbox.conv_scroll.bounds().top());
            shown.snapshot_geometry.set(Some((top - height, height)));
            inbox.web_mail.shown.insert(id.clone(), shown);
            inbox.html_reading_key_action(Action::ToggleWebView, cx);
            let requested = inbox.web_mail.continue_at[&id].requested;
            let render = |inbox: &mut Inbox, cx: &mut Context<Inbox>, now| {
                inbox
                    .web_mail
                    .frames(
                        std::slice::from_ref(&inbox.session.messages[1]),
                        (Some(0), &[true], &HashSet::new()),
                        &inbox.theme,
                        440.,
                        (Motion::new(false), now, now),
                        cx,
                    )
                    .remove(&id)
                    .unwrap()
            };
            let first = render(inbox, cx, requested);
            assert!(matches!(first.body, Body::Web(_)));
            assert!(first.warming_native);
            assert!(!first.preparing_continuation);
            assert!(first.continuation_batch.is_none());
            inbox.click_html_action(&id, Action::ToggleWebView, cx);
            assert_eq!(inbox.web_mail.continue_at[&id].requested, requested);
            assert!(inbox.web_mail.continue_at[&id].acknowledged);
            inbox.html_reading_key_action(Action::AllowMessageImages, cx);
            let consent =
                inbox
                    .web_mail
                    .key(&inbox.session.messages[1], &body, &inbox.theme, 440, false);
            let download = inbox.web_mail.image_downloads.job(&consent).unwrap();
            let loading_at = requested + CONTINUATION_FEEDBACK;
            let loading = render(inbox, cx, loading_at);
            assert!(loading.preparing_continuation);
            assert!(inbox.web_mail.native_images.pending_for(&consent));
            assert!(download.active());
            inbox.html_reading_key_action(Action::ToggleWebView, cx);
            assert_eq!(inbox.web_mail.continue_at[&id].requested, requested);
            let mut warmed = 0;
            loop {
                let frame = render(inbox, cx, loading_at);
                let retained = frame.retained();
                assert!(retained.body.same_as(&frame.body));
                assert!(retained.continuation_batch.is_none());
                assert!(retained.continuation.is_none());
                assert!(retained.height.is_none());
                let Some(batch) = frame.continuation_batch else {
                    assert!(matches!(frame.body, Body::Native));
                    assert!(frame.continuation.is_some());
                    break;
                };
                assert!(matches!(frame.body, Body::Web(_)));
                assert_eq!(batch.blocks.start, warmed);
                assert!(batch.blocks.len() <= CONTINUATION_BATCH);
                warmed = batch.blocks.end;
                batch.prepared.set(warmed);
            }
            assert_eq!(warmed, body.folded.document.blocks.len());
            inbox.html_reading_key_action(Action::ToggleWebView, cx);
            assert!(!inbox.web_mail.show_native_for.contains(&id));
            assert!(
                inbox
                    .web_mail
                    .prefers_web(&id, Some("newer@example.test"), &body)
            );
        });
    }

    #[test]
    fn a_refined_placeholder_resizes_from_the_painted_height() {
        let now = Instant::now();
        let mut shown = Shown::new(Weak::new(), None, true, false, None);
        let motion = Motion::new(true);
        shown.reserve_placeholder(200., motion, now);
        assert_eq!(shown.frame(now).placeholder_height, 200.);

        shown.height.set(Some(200.));
        shown.reserve_placeholder(700., motion, now);
        let start = shown.frame(now);
        assert_eq!(start.placeholder_height, 200.);
        assert!(start.body_animating());
        let middle = now + motion::FADE / 2;
        let height = shown.frame(middle).placeholder_height;
        assert!((200. ..700.).contains(&height));

        shown.reserve_placeholder(500., motion, middle);
        assert_eq!(shown.frame(middle).placeholder_height, height);
        shown.reserve_placeholder(500., Motion::new(false), middle);
        assert_eq!(shown.frame(middle).placeholder_height, 500.);
        assert!(!shown.frame(middle).body_animating());
    }

    #[test]
    fn a_renderer_handoff_only_holds_an_image_that_was_ready_at_start() {
        let mail = Arc::new(WebMail::prepare("<img src='https://example.test/map.png'>"));
        let key = Key {
            id: "map".into(),
            sender: None,
            mail: mail.clone(),
            width: 440,
            viewport_width: None,
            scheme: "dark",
            background: None,
            text: None,
            images: true,
            output: WebOutput::FITTED,
            folds_open: false,
        };
        let mut downloads = native_images::Downloads::default();
        downloads.install_test_pictures(&key, Default::default());
        let ready = downloads.frame(&key, false);
        let web = Body::Web(snapshot());
        let motion = Motion::new(true);
        let now = Instant::now();
        let mut late = Shown::new(Arc::downgrade(&mail), None, false, false, None);
        late.update(web.clone(), None, true, motion, now);
        late.native_images = Some(ready.clone());
        assert!(!late.frame(now + motion::QUICK).steady_images);

        let mut settled = Shown::new(Arc::downgrade(&mail), None, false, false, None);
        settled.native_images = Some(ready);
        settled.update(web, None, true, motion, now);
        assert!(settled.frame(now).steady_images);
        settled.body_painted.as_ref().unwrap().set(Some(BodyPaint {
            alpha: [0.6, 0.],
            ..settled.body_start
        }));
        let recaptured = now + Duration::from_millis(30);
        settled.update(Body::Web(snapshot()), None, true, motion, recaptured);
        let frame = settled.frame(recaptured);
        assert_eq!(frame.body_alpha, [0.6, 0.]);
        assert!(frame.steady_images);
        settled.body_painted.as_ref().unwrap().set(Some(BodyPaint {
            alpha: [0., 0.6],
            ..settled.body_start
        }));
        settled.update(Body::Native, None, false, motion, now + motion::QUICK);
        assert!(settled.frame(now + motion::QUICK).steady_images);
        settled.update(
            Body::Native,
            None,
            false,
            Motion::new(false),
            now + motion::QUICK,
        );
        assert!(!settled.frame(now + motion::QUICK).steady_images);
    }

    #[test]
    fn revoking_a_web_fade_restores_the_painted_native_opacity() {
        let mail = Arc::new(WebMail::prepare("<img src='https://example.test/map.png'>"));
        let key = Key {
            id: "map".into(),
            sender: None,
            mail: mail.clone(),
            width: 440,
            viewport_width: None,
            scheme: "dark",
            background: None,
            text: None,
            images: true,
            output: WebOutput::FITTED,
            folds_open: false,
        };
        let now = Instant::now();
        for enabled in [true, false] {
            let mut shown = Shown::new(Arc::downgrade(&mail), None, false, false, None);
            shown.update(Body::Web(snapshot()), None, true, Motion::new(true), now);
            shown.image_consent = true;
            shown.picture_key = Some(key.clone());
            shown.body_painted.as_ref().unwrap().set(Some(BodyPaint {
                alpha: [0.4, 0.],
                ..shown.body_start
            }));

            shown.revoke_images(Some((
                snapshot(),
                Key {
                    images: false,
                    ..key.clone()
                },
            )));
            assert!(matches!(shown.body, Body::Native));
            assert!(shown.outgoing.is_none());
            assert!(shown.picture_key.is_none());
            assert!(!shown.image_consent);
            assert!(shown.restoring_native(now));
            shown.update(Body::Native, None, true, Motion::new(enabled), now);
            if enabled {
                let first = shown.frame(now);
                assert!(first.owns_body());
                assert_eq!(first.body_alpha, [0., 0.4]);
                let midpoint = now + motion::FADE / 2;
                let frame = shown.frame(midpoint);
                let midway = frame.body_alpha[1];
                assert!((0.4..1.).contains(&midway));
                assert!(!shown.frame(now + motion::FADE).owns_body());
                assert!(!shown.restoring_native(now + motion::FADE));

                // A user can allow images again before the recovery settles.
                let (slot, paint) = frame.body_paint.unwrap();
                slot.set(Some(paint));
                shown.update(
                    Body::Web(snapshot()),
                    None,
                    true,
                    Motion::new(true),
                    midpoint,
                );
                assert_eq!(shown.frame(midpoint).body_alpha, [midway, 0.]);
            } else {
                assert_eq!(shown.frame(now).body_alpha, [0., 1.]);
                assert!(!shown.frame(now).owns_body());
            }
        }
    }

    #[test]
    fn switching_renderers_fades_through_while_loading_images_keeps_the_old_snapshot() {
        let now = Instant::now();
        let motion = Motion::new(true);
        for to_web in [true, false] {
            let mut shown = Shown::new(Weak::new(), (!to_web).then(snapshot), false, false, None);
            let target = if to_web {
                Body::Web(snapshot())
            } else {
                Body::Native
            };
            shown.update(target, None, to_web, motion, now);
            let painted = now + Duration::from_millis(200);
            assert_eq!(shown.frame(painted).body_alpha, [1., 0.]);
            shown.renderer_painted.as_ref().unwrap().set(Some(painted));
            shown.start_painted_fade(motion, painted, painted);
            let at = |ms| shown.frame(painted + Duration::from_millis(ms));
            assert_eq!(at(0).body_alpha, [1., 0.]);
            assert!((at(30).body_alpha[0] - 0.7).abs() < 0.001);
            assert_eq!(at(60).body_alpha, [0., motion::ARRIVE_FROM]);
            assert!(at(60).body_animating());
            assert_eq!(at(140).body_alpha, [0., 1.]);
            assert!(!at(140).body_animating());
            for ms in 0..=140 {
                let [outgoing, incoming] = at(ms).body_alpha;
                assert_eq!(outgoing * incoming, 0., "{ms} ms");
                assert!(outgoing.max(incoming) >= motion::ARRIVE_FROM, "{ms} ms");
            }
        }
        let mut shown = Shown::new(Weak::new(), Some(snapshot()), false, false, None);
        shown.update(Body::Web(snapshot()), None, true, motion, now);
        let [outgoing, incoming] = shown.frame(now + motion::FADE / 2).body_alpha;
        assert_eq!(outgoing, 1.);
        assert!(incoming > 0. && incoming < 1.);
    }

    #[test]
    fn colorless_switches_fade_both_layers_without_a_gap() {
        let now = Instant::now();
        let motion = Motion::new(true);
        let mut colorless = snapshot();
        colorless.last_row_color = None;
        for (from, to) in [
            (Body::Native, Body::Web(colorless.clone())),
            (Body::Web(colorless), Body::Native),
        ] {
            let mut shown = Shown::new(Weak::new(), None, false, false, None);
            shown.body = from;
            let web = to.is_web();
            shown.update(to, None, web, motion, now);
            let painted = now + Duration::from_millis(300);
            assert_eq!(shown.frame(painted).body_alpha, [1., 0.]);
            shown.renderer_painted.as_ref().unwrap().set(Some(painted));
            shown.start_painted_fade(motion, painted, painted);
            let mut last = [1., 0.];
            for ms in 1..=80 {
                let [outgoing, incoming] =
                    shown.frame(painted + Duration::from_millis(ms)).body_alpha;
                if ms < 80 {
                    assert!(outgoing < 1. && incoming > 0., "{ms} ms");
                }
                assert!(outgoing <= last[0] && incoming >= last[1], "{ms} ms");
                last = [outgoing, incoming];
            }
            assert_eq!(shown.frame(painted + COLORLESS_CHANGE).body_alpha, [0., 1.]);
        }
    }

    #[test]
    fn reversing_a_renderer_swap_keeps_the_last_painted_body_and_opacity() {
        let now = Instant::now();
        let motion = Motion::new(true);
        for (ms, visible_web) in [(25, false), (85, true)] {
            let mut shown = Shown::new(Weak::new(), None, false, false, None);
            shown.update(Body::Web(snapshot()), None, true, motion, now);
            shown.renderer_painted.as_ref().unwrap().set(Some(now));
            shown.start_painted_fade(motion, now, now);
            let painted = shown.frame(now + Duration::from_millis(ms));
            let (slot, paint) = painted.body_paint.unwrap();
            slot.set(Some(paint));
            shown.height.set(Some(260.));

            // The clock may be past the seam even though no intervening
            // frame painted. Keep the last presented layer.
            let reversed_at = now + Duration::from_millis(95);
            shown.update(Body::Native, None, false, motion, reversed_at);
            let reversed = shown.frame(reversed_at);
            assert!(matches!(reversed.body, Body::Native));
            assert_eq!(reversed.body_alpha, [paint.alpha[1], paint.alpha[0]]);
            assert_eq!(reversed.web_tag, painted.web_tag);
            assert_eq!(reversed.from_height, Some(260.));
            assert_eq!(reversed.height_progress, 0.);
            if let Some(painted) = reversed.renderer_painted {
                painted.set(Some(reversed_at));
                shown.start_painted_fade(motion, reversed_at, reversed_at);
            }
            for step in 0..=120 {
                let alpha = shown
                    .frame(reversed_at + Duration::from_millis(step))
                    .body_alpha;
                if !visible_web {
                    assert_eq!(alpha[0], 0.);
                    assert!(alpha[1] >= paint.alpha[0]);
                }
                assert!(alpha[0].max(alpha[1]) >= motion::ARRIVE_FROM);
            }
            assert_eq!(
                shown.frame(reversed_at + RENDERER_CHANGE).body_alpha,
                [0., 1.]
            );
        }
    }

    #[test]
    fn a_renderer_reversal_before_any_paint_settles_the_unchanged_body() {
        let now = Instant::now();
        let motion = Motion::new(true);
        let mut shown = Shown::new(Weak::new(), None, false, false, None);
        shown.update(Body::Web(snapshot()), None, true, motion, now);
        shown.update(Body::Native, None, false, motion, now);
        let frame = shown.frame(now);
        assert!(frame.outgoing.is_none());
        assert_eq!(frame.body_alpha, [0., 1.]);
    }

    #[test]
    fn returning_to_a_snapshot_keeps_it_painted_under_the_placeholder() {
        let now = Instant::now();
        let motion = Motion::new(true);
        let snapshot = snapshot();
        let mut shown = Shown::new(Weak::new(), Some(snapshot.clone()), false, false, None);
        shown.update(Body::Placeholder, None, true, motion, now);
        let interrupted_at = now + motion::FADE / 2;
        let painted = shown.frame(interrupted_at);
        let (slot, paint) = painted.body_paint.unwrap();
        slot.set(Some(paint));
        assert!(paint.alpha[0] > 0. && paint.alpha[1] > 0.);

        shown.update(Body::Web(snapshot), None, true, motion, interrupted_at);
        let reversed = shown.frame(interrupted_at);
        assert_eq!(reversed.body_alpha, [paint.alpha[1], paint.alpha[0]]);
    }

    #[test]
    fn blocked_image_tiles_and_the_native_caption_do_not_overlap() {
        let now = Instant::now();
        let motion = Motion::new(true);
        let mail = Arc::new(WebMail::prepare(
            "<img src='https://example.test/pier' alt='Pier'>",
        ));
        let mut picture = snapshot();
        picture.last_row_color = None;
        let mut shown = Shown::new(Arc::downgrade(&mail), None, false, false, None);
        for (target, web, consent) in [
            (Body::Web(picture.clone()), true, false),
            (Body::Native, false, false),
            (Body::Web(picture), true, true),
        ] {
            shown.update(target, None, web, motion, now);
            shown.image_consent = consent;
            shown.renderer_painted.as_ref().unwrap().set(Some(now));
            shown.start_painted_fade(motion, now, now);
            for ms in 0..=140 {
                let [outgoing, incoming] = shown.frame(now + Duration::from_millis(ms)).body_alpha;
                assert_eq!(outgoing * incoming, 0., "{ms} ms");
            }
            shown.finish_body_fade();
        }
    }

    #[test]
    fn opening_and_closing_native_history_reuses_the_compact_web_raster() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            let mut message = inbox.session.messages[0].clone();
            message.email = "mira@harbor.test".into();
            message.expanded = true;
            let body = Arc::new(crate::mail_body::prepare_html(
                include_str!("../../../fell-render/fixtures/web-gmail-reply.html"),
                &[("Subject".into(), "Re: Pier lanterns".into())],
            ));
            message.rich = Rich::Html(body.clone());
            let id = message.id.clone();
            inbox.session.messages = vec![message];
            let message = &inbox.session.messages[0];
            let reader = &mut inbox.web_mail;
            reader
                .preferences
                .insert(sender_address(&message.email).unwrap(), (Some(true), false));
            let closed = reader.key(message, &body, &inbox.theme, 440, false);
            let open = reader.key(message, &body, &inbox.theme, 440, true);
            assert!(!open.same_page(&closed));
            assert!(open.matches_snapshot(&closed));
            let picture = Snapshot {
                last_row_color: None,
                ..snapshot()
            };
            let image_id = picture.image.id;
            reader.cache.push_back(Cached {
                key: closed,
                picture: Some(picture),
                overflow: None,
                image_failure: None,
            });
            for open in [false, true, false] {
                assert_eq!(inbox.session.is_open(&id), open);
                let now = Instant::now();
                let frames = reader.frames(
                    &inbox.session.messages,
                    (Some(0), &[true], &inbox.session.quotes_open),
                    &inbox.theme,
                    440.,
                    (Motion::new(false), now, now),
                    cx,
                );
                assert!(
                    matches!(&frames[&id].body, Body::Web(picture) if picture.image.id == image_id)
                );
                assert!(reader.pending.is_none());
                inbox.session.toggle_quotes(0);
            }
        });
    }

    #[test]
    fn shift_wheel_pans_by_the_dominant_axis() {
        assert_eq!(shift_wheel_over_wide_card(false), (80., px(0.)));
    }

    #[test]
    fn shift_wheel_at_the_pan_edge_scrolls_the_parent() {
        assert_eq!(shift_wheel_over_wide_card(true), (1600., px(-40.)));
    }

    fn shift_wheel_over_wide_card(start_at_edge: bool) -> (f32, gpui::Pixels) {
        use gpui::{Entity, Modifiers, Render, ScrollDelta, ScrollHandle, ScrollWheelEvent};
        use gpui::{VisualTestContext, point};

        struct ReaderScroll {
            inbox: Entity<Inbox>,
            scroll: ScrollHandle,
            pan_left: Rc<Cell<Option<f32>>>,
            start_at_edge: bool,
        }

        impl Render for ReaderScroll {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let inbox = self.inbox.clone();
                let pan_left = self.pan_left.clone();
                let start_at_edge = self.start_at_edge;
                div()
                    .id("wide-scroll-test")
                    .w(px(400.))
                    .h(px(300.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(
                        div()
                            .flex_none()
                            .h(px(800.))
                            .on_scroll_wheel(move |event, _, cx| {
                                inbox.update(cx, |inbox, cx| {
                                    split_view(inbox);
                                    let now = inbox.motion.clock.now();
                                    let pan =
                                        inbox.web_mail.pans.entry("older".into()).or_default();
                                    pan.layout(400., 2400., now);
                                    if start_at_edge {
                                        pan.scroll(800., now);
                                    }
                                    inbox.scroll_wide_web("older", event, cx);
                                    let pan = inbox.web_mail.pans.get_mut("older").unwrap();
                                    pan_left.set(Some(pan.drawn(now).0));
                                });
                            }),
                    )
            }
        }

        let (mut app, handle) = super::super::tests::pending_inbox();
        let inbox = handle.root(&mut app).unwrap();
        let scroll = ScrollHandle::new();
        let pan_left = Rc::new(Cell::new(None));
        let scroller = app.add_window(|_, _| ReaderScroll {
            inbox,
            scroll: scroll.clone(),
            pan_left: pan_left.clone(),
            start_at_edge,
        });
        let mut view = VisualTestContext::from_window(*scroller, &app);
        view.update(|window, app| window.draw(app).clear());
        assert!(scroll.max_offset().height >= px(40.));
        view.simulate_event(ScrollWheelEvent {
            position: point(px(50.), px(50.)),
            delta: ScrollDelta::Pixels(point(px(-2.), px(-40.))),
            modifiers: Modifiers {
                shift: true,
                ..Modifiers::default()
            },
            ..ScrollWheelEvent::default()
        });

        (
            pan_left.get().expect("wheel reached the card"),
            scroll.offset().y,
        )
    }

    #[test]
    fn opening_a_wide_preview_keeps_the_selected_message_anchored() {
        use gpui::VisualTestContext;

        let (mut app, handle) = super::super::tests::pending_inbox();
        handle
            .update(&mut app, |inbox, _, _| {
                split_view(inbox);
                inbox.session.message_cursor = 0;
                inbox.reveal = super::super::Reveal::Reading { selected: true };
                inbox.session.messages[1].rich =
                    Rich::Html(Arc::new(crate::mail_body::prepare_html(
                        "<table width='4000'><tr><td>Wide newsletter</td></tr></table>",
                        &[("Precedence".into(), "bulk".into())],
                    )));
            })
            .unwrap();
        let mut view = VisualTestContext::from_window(*handle, &app);
        view.update(|window, app| window.draw(app).clear());
        handle
            .update(&mut app, |inbox, _, cx| {
                assert_eq!(reading_key_target(&inbox.session), Some("newer"));
                let before =
                    ScrollAnchor::capture_message(&inbox.conv_scroll, 0, inbox.conv_message_start)
                        .expect("selected header is visible");
                inbox.html_reading_key_action(Action::ToggleWebView, cx);

                assert_eq!(inbox.session.pane, Pane::List);
                assert_eq!(inbox.session.message_cursor, 0);
                let landing = inbox
                    .hold_landing()
                    .expect("selected header stays anchored");
                assert_eq!(landing.index, before.index);
                assert_eq!(landing.y, before.y);
                assert!(inbox.web_mail.wide_for.contains_key("newer"));
                assert!(inbox.web_mail.pan_focus.is_none());
            })
            .unwrap();
    }

    #[test]
    fn explicitly_fitting_a_wide_message_is_temporary_and_honors_the_raster_limit() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            let message = &mut inbox.session.messages[0];
            message.rich = Rich::Html(Arc::new(crate::mail_body::prepare_html(
                concat!(
                    "<table role='presentation' width='1200'><tr><td><div style='display:flex'>",
                    "Harbor news<img src='https://example.test/harbor'>",
                    "</div></td></tr></table>",
                ),
                &[("Precedence".into(), "bulk".into())],
            )));
            let Rich::Html(body) = &message.rich else {
                panic!("HTML fixture")
            };
            let body = body.clone();
            assert_eq!(body.suggested, RenderMode::Web);
            let id = message.id.clone();
            let address = message.email.clone();
            let width = 432;
            let mut columns = super::super::ReaderColumns::split(490., inbox.theme.ui_px);
            columns.header.width = width as f32;
            inbox.painted_reader = Some(super::super::ReaderLayout {
                columns,
                left: 0.,
                focus: 1.,
                message_cursor: 0,
            });
            let frame = |inbox: &mut Inbox, cx: &mut Context<Inbox>| {
                let now = Instant::now();
                inbox
                    .web_mail
                    .frames(
                        &inbox.session.messages,
                        (Some(0), &[true, true], &HashSet::new()),
                        &inbox.theme,
                        width as f32,
                        (Motion::new(false), now, now),
                        cx,
                    )
                    .remove(&id)
                    .unwrap()
            };
            assert!(matches!(frame(inbox, cx).body, Body::Native));
            inbox.html_reading_action(&id, Action::AllowMessageImages, cx);
            let consent = frame(inbox, cx);
            assert!(matches!(consent.body, Body::Native));
            assert!(matches!(
                consent.prompt.unwrap().incoming,
                Some(Prompt::Loading { .. })
            ));
            assert!(!inbox.web_mail.native_images.awaiting());

            inbox.session.chord.push(inbox.session.keymap.leader);
            inbox.click_html_action(&id, Action::ToggleWebView, cx);
            assert!(inbox.session.chord.is_empty());
            assert!(inbox.web_mail.showing_wide(&id, &body));
            assert!(!inbox.web_mail.pan_focused());
            let loading_wide = frame(inbox, cx);
            assert!(matches!(loading_wide.body, Body::Native));
            assert_eq!(loading_wide.view_action(width as f32), Some(SIMPLE_VIEW));
            inbox.html_reading_action(&id, Action::ToggleWebView, cx);
            assert_eq!(frame(inbox, cx).view_action(width as f32), Some(WIDE_VIEW));
            inbox.html_reading_action(&id, Action::ToggleWebView, cx);
            assert_eq!(
                frame(inbox, cx).view_action(width as f32),
                Some(SIMPLE_VIEW)
            );
            let key = inbox.web_mail.key(
                &inbox.session.messages[0],
                &body,
                &inbox.theme,
                width,
                false,
            );
            assert!(key.output.wide && key.images);
            assert!(
                inbox
                    .web_mail
                    .pending
                    .as_ref()
                    .is_some_and(|pending| pending.key == key)
            );
            let picture = Snapshot {
                wide: true,
                css_width: 1228.,
                ..snapshot()
            };
            inbox.web_mail.cache.push_back(Cached {
                key: key.clone(),
                picture: Some(picture.clone()),
                overflow: None,
                image_failure: None,
            });
            let painted = frame(inbox, cx);
            assert_eq!(painted.view_action(1100.), Some("Simple view"));
            assert!(matches!(painted.body, Body::Web(shown) if shown.image.id == picture.image.id));
            assert!(inbox.web_mail.pan_focused());
            assert_eq!(inbox.web_mail.pan_scroll_key(KeyId::Char('j')), KeyId::Down);
            assert_eq!(inbox.web_mail.pan_scroll_key(KeyId::Char('k')), KeyId::Up);
            assert_eq!(
                inbox.web_mail.pan_key(KeyId::Char('h')),
                Some(Action::PanWebLeft)
            );
            assert_eq!(
                inbox.web_mail.pan_key(KeyId::Char('l')),
                Some(Action::PanWebRight)
            );
            assert_eq!(inbox.web_mail.pan_key(KeyId::Ctrl('d')), None);
            assert!(inbox.web_mail.pan_focus.is_some());
            assert_eq!(inbox.web_mail.pan_key(KeyId::Escape), None);
            for (key, normal) in [('h', Action::Back), ('l', Action::Label)] {
                let key = KeyId::Char(key);
                assert_eq!(inbox.web_mail.pan_key(key), None);
                assert!(matches!(
                    keymap::match_seq(&inbox.session.keymap, &[key]),
                    keymap::SeqMatch::Action(action) if action == normal
                ));
            }
            inbox.session.chord.push(inbox.session.keymap.leader);
            assert!(inbox.focus_wide_web(&id, cx));
            assert!(inbox.session.chord.is_empty());
            inbox.focus_message(1);
            assert!(!inbox.web_mail.pan_focused());
            assert_eq!(
                inbox.web_mail.pan_scroll_key(KeyId::Char('j')),
                KeyId::Char('j')
            );
            inbox.focus_message(0);
            inbox.html_reading_action(&id, Action::ToggleWebView, cx);
            assert!(matches!(frame(inbox, cx).body, Body::Native));
            assert!(!inbox.web_mail.showing_wide(&id, &body));
            assert_eq!(inbox.web_mail.known_sender(Some(&address)).0, None);

            inbox.html_reading_action(&id, Action::ToggleWebView, cx);
            inbox.web_mail.cache.pop_back();
            assert!(matches!(frame(inbox, cx).body, Body::Native));
            // Install the worker's width refusal for a fitted request. The
            // WebKit corpus checks that wide rendering still refuses rasters wider than 8192 pixels.
            inbox.web_mail.cache.push_back(Cached {
                key,
                picture: None,
                overflow: Some(RenderError::TooWide),
                image_failure: None,
            });
            let refused = frame(inbox, cx);
            assert!(matches!(refused.body, Body::Native));
            assert_eq!(refused.view_action(width as f32), Some(SIMPLE_VIEW));
            assert!(matches!(
                refused.prompt.unwrap().incoming,
                Some(Prompt::WideRasterTooLarge { .. })
            ));

            inbox.web_mail.close_thread();
            assert!(!inbox.web_mail.showing_wide(&id, &body));
            assert_eq!(inbox.web_mail.known_sender(Some(&address)).0, None);
            assert!(matches!(frame(inbox, cx).body, Body::Native));
        });
    }

    #[test]
    fn a_page_over_the_raster_limit_can_load_images_in_simple_view() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            let message = &mut inbox.session.messages[0];
            let body = Arc::new(crate::mail_body::prepare_html(
                "<table role='presentation' width='600'><tr><td style='height:10000px'>\
                 <img src='https://dispatch.test/story.jpg'>Story</td></tr></table>",
                &[("Precedence".into(), "bulk".into())],
            ));
            assert!(!body.remote_images.is_empty());
            message.rich = Rich::Html(body.clone());
            let id = message.id.clone();
            let sender = sender_address(&message.email).unwrap();
            inbox
                .web_mail
                .preferences
                .insert(sender, (Some(true), false));
            let width = 432.;
            let key = inbox
                .web_mail
                .key(message, &body, &inbox.theme, width as i32, false);
            let refusal = |images| Cached {
                key: Key {
                    images,
                    ..key.clone()
                },
                picture: None,
                overflow: Some(RenderError::TooLarge),
                image_failure: None,
            };
            inbox.web_mail.cache.push_back(refusal(false));
            let frame = |inbox: &mut Inbox, cx: &mut Context<Inbox>| {
                let now = Instant::now();
                inbox
                    .web_mail
                    .frames(
                        &inbox.session.messages,
                        (Some(0), &[true, true], &HashSet::new()),
                        &inbox.theme,
                        width,
                        (Motion::new(false), now, now),
                        cx,
                    )
                    .remove(&id)
                    .unwrap()
            };
            let blocked = frame(inbox, cx);
            assert!(matches!(blocked.body, Body::Native));
            assert_eq!(blocked.view_action(width), None);
            assert!(matches!(
                blocked.prompt.unwrap().incoming,
                Some(Prompt::RasterTooLarge {
                    load_images: true,
                    ..
                })
            ));

            inbox.html_reading_action(&id, Action::AllowMessageImages, cx);
            let loading = frame(inbox, cx);
            assert!(loading.prompt.unwrap().raster_limited);
            inbox.web_mail.cache.push_back(refusal(true));
            let allowed = frame(inbox, cx);
            assert!(matches!(allowed.body, Body::Native));
            let prompt = allowed.prompt.as_ref().unwrap();
            assert!(prompt.raster_limited);
            assert!(matches!(prompt.incoming, Some(Prompt::Loading { .. })));
            assert!(inbox.web_mail.native_images.awaiting());

            let now = Instant::now();
            let mut frames = HashMap::from([(id.clone(), allowed)]);
            let reader = &mut inbox.web_mail;
            let session = &inbox.session;
            assert!(reader.image_notice(session, &mut frames, now, cx).is_none());
            let visible = frames[&id]
                .prompt
                .as_ref()
                .unwrap()
                .observe_visibility
                .clone()
                .unwrap();
            visible.set(Some(false));
            assert_eq!(
                reader
                    .image_notice(session, &mut frames, now, cx)
                    .map(|notice| notice.toast),
                Some(Toast::plain("Loading images…", false)),
            );
            visible.set(Some(true));
            assert!(reader.image_notice(session, &mut frames, now, cx).is_none());
            assert!(frames[&id].prompt.as_ref().unwrap().raster_limited);

            reader.shown.get_mut(&id).unwrap().prompt = Some(Prompt::NativeUnavailable {
                verified: false,
                always: false,
                failure: malformed_native_image(),
                retried: false,
            });
            inbox.html_reading_action(&id, Action::AllowMessageImages, cx);
            let retry = frame(inbox, cx).prompt.unwrap();
            assert!(retry.raster_limited);
            assert!(matches!(retry.incoming, Some(Prompt::Retrying)));
        });
    }

    #[test]
    fn tall_overflow_waits_for_webkit_before_toggling_or_offering_wide_view() {
        let key = Key {
            id: "newsletter".into(),
            sender: None,
            mail: Arc::new(WebMail::prepare(
                "<div style='width:600px;height:10000px'>Newsletter</div>",
            )),
            width: 432,
            viewport_width: None,
            scheme: "light",
            background: Some(0xffffff),
            text: None,
            folds_open: false,
            images: false,
            output: WebOutput::FITTED,
        };
        let mut reader = Reader::default();
        assert_eq!(reader.view_toggle(&key, false), ViewToggle::Switch);
        assert_eq!(reader.view_toggle(&key, true), ViewToggle::WaitForSnapshot);

        let larger_scale = Key {
            output: WebOutput {
                wide: false,
                scale: 2.,
            },
            ..key.clone()
        };
        reader.cache.push_back(Cached {
            key: key.clone(),
            picture: None,
            overflow: Some(RenderError::TooWide),
            image_failure: None,
        });
        assert_eq!(reader.view_toggle(&key, true), ViewToggle::Wide);
        assert!(reader.entry(&larger_scale).is_none());
        assert_eq!(
            reader.view_toggle(&larger_scale, true),
            ViewToggle::WaitForSnapshot
        );

        reader.cache.push_back(Cached {
            key: larger_scale.clone(),
            picture: None,
            overflow: Some(RenderError::TooLarge),
            image_failure: None,
        });
        assert_eq!(reader.view_toggle(&larger_scale, true), ViewToggle::Switch);
        assert_eq!(reader.view_toggle(&larger_scale, false), ViewToggle::Switch);
        assert_eq!(reader.view_toggle(&key, true), ViewToggle::Wide);
    }

    #[test]
    fn a_fitted_snapshot_stays_cached_when_the_display_scale_changes() {
        let key = Key {
            id: "newsletter".into(),
            sender: None,
            mail: Arc::new(WebMail::prepare("<p>Newsletter</p>")),
            width: 432,
            viewport_width: None,
            scheme: "light",
            background: Some(0xffffff),
            text: None,
            folds_open: false,
            images: false,
            output: WebOutput::FITTED,
        };
        let mut reader = Reader::default();
        let picture = snapshot();
        reader.cache.push_back(Cached {
            key: key.clone(),
            picture: Some(picture.clone()),
            overflow: None,
            image_failure: None,
        });
        let larger_scale = Key {
            output: WebOutput {
                wide: false,
                scale: 2.,
            },
            ..key
        };
        assert!(
            reader
                .next_snapshot(std::slice::from_ref(&larger_scale))
                .is_none()
        );
        assert_eq!(
            reader.image(&larger_scale).unwrap().0.image.id,
            picture.image.id
        );
    }

    #[test]
    fn retry_evicts_a_failed_snapshot_even_if_the_images_downloaded() {
        let blocked = Key {
            id: "newsletter".into(),
            sender: None,
            mail: Arc::new(WebMail::prepare("<p>News</p>")),
            width: 640,
            viewport_width: None,
            scheme: "light",
            background: Some(0xffffff),
            text: None,
            folds_open: false,
            images: false,
            output: WebOutput::FITTED,
        };
        let allowed = Key {
            images: true,
            ..blocked.clone()
        };
        let mut reader = Reader::default();
        reader.cache.extend([
            Cached {
                key: blocked.clone(),
                picture: Some(snapshot()),
                overflow: None,
                image_failure: None,
            },
            Cached {
                key: allowed.clone(),
                picture: None,
                overflow: None,
                image_failure: None,
            },
        ]);
        assert!(reader.entry(&allowed).is_some());
        reader.retry_images(&allowed.id, true);
        assert!(reader.entry(&allowed).is_none());
        assert!(reader.entry(&blocked).is_some());
        assert!(reader.image(&blocked).is_some());
        assert!(reader.image(&allowed).is_none());
    }

    #[test]
    fn a_failed_blocked_snapshot_offers_retry_without_consent() {
        let key = Key {
            id: "newsletter".into(),
            sender: None,
            mail: Arc::new(WebMail::prepare(r#"<img src="https://example.test/hero">"#)),
            width: 460,
            viewport_width: None,
            scheme: "light",
            background: Some(0xffffff),
            text: None,
            folds_open: false,
            images: false,
            output: WebOutput::FITTED,
        };
        let mut reader = Reader::default();
        reader.cache.push_back(Cached {
            key: key.clone(),
            picture: None,
            overflow: None,
            image_failure: None,
        });
        assert!(matches!(
            reader.image_prompt(&key, true, true, false),
            Some(Prompt::Unavailable {
                images: false,
                verified: true,
                ..
            })
        ));
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            let message = &inbox.session.messages[0];
            let Rich::Html(body) = &message.rich else {
                panic!("HTML fixture")
            };
            let mut reader = Reader::default();
            let key = reader.key(message, body, &inbox.theme, 460, false);
            reader
                .preferences
                .insert(message.email.clone(), (Some(true), false));
            reader.cache.push_back(Cached {
                key,
                picture: None,
                overflow: None,
                image_failure: None,
            });
            let now = Instant::now();
            let frames = reader.frames(
                &inbox.session.messages,
                (Some(0), &[true, true], &HashSet::new()),
                &inbox.theme,
                460.,
                (Motion::new(true), now, now),
                cx,
            );
            assert!(matches!(frames["older"].body, Body::Native));
            assert!(matches!(
                frames["older"].prompt.as_ref().unwrap().incoming,
                Some(Prompt::Unavailable { images: false, .. })
            ));
        });
        let keys = [key.clone()];
        assert!(reader.next_snapshot(&keys).is_none());
        reader.retry_images(&key.id, false);
        assert!(
            reader
                .next_snapshot(&keys)
                .is_some_and(|retry| !retry.images)
        );
    }

    #[test]
    fn pruning_keeps_a_snapshot_held_by_a_non_cursor_card() {
        let key = Key {
            id: "newsletter".into(),
            sender: None,
            mail: Arc::new(WebMail::prepare("<p>News</p>")),
            width: 460,
            viewport_width: None,
            scheme: "light",
            background: Some(0xffffff),
            text: None,
            folds_open: false,
            images: false,
            output: WebOutput::FITTED,
        };
        let mut reader = Reader::default();
        let held = snapshot();
        reader.shown.insert(
            key.id.clone(),
            Shown::new(
                Arc::downgrade(&key.mail),
                Some(held.clone()),
                false,
                false,
                None,
            ),
        );
        reader.cache.push_back(Cached {
            key: key.clone(),
            picture: Some(held.clone()),
            overflow: None,
            image_failure: None,
        });
        reader.cache.extend((0..CACHE_SIZE).map(|id| Cached {
            key: Key {
                id: id.to_string(),
                ..key.clone()
            },
            picture: Some(snapshot()),
            overflow: None,
            image_failure: None,
        }));
        let mut released = Vec::new();
        reader.prune_cache(&[], |image| released.push(image.id));
        assert_eq!(reader.cache.len(), CACHE_SIZE);
        assert_eq!(released.len(), 1);
        assert_ne!(released[0], held.image.id);
        assert!(reader.entry(&key).is_some());
    }

    #[test]
    fn an_expanded_native_body_transitions_from_its_painted_height() {
        let mut shown = Shown::new(Weak::new(), None, false, false, None);
        shown.height.set(Some(350.));
        let now = Instant::now();
        let motion = Motion::new(true);
        shown.update(Body::Web(snapshot()), None, true, motion, now);
        let frame = shown.frame(now);
        assert_eq!(frame.from_height, Some(350.));
        assert!(matches!(frame.outgoing, Some(Body::Native)));
        assert_eq!(frame.web_tag, Some(0.));
        let painted = now + Duration::from_millis(200);
        assert_eq!(shown.frame(painted).web_tag, Some(0.));
        frame.renderer_painted.unwrap().set(Some(painted));
        shown.start_painted_fade(motion, painted, painted);
        let frame = shown.frame(painted + RENDERER_CHANGE / 2);
        assert_eq!(frame.web_tag, Some(motion::ease_out(0.5)));
    }

    #[test]
    fn a_fast_download_replaces_the_unpainted_loading_label() {
        let blocked = Prompt::Blocked { verified: false };
        let mut shown = Shown::new(Weak::new(), None, true, false, Some(blocked.clone()));
        let now = Instant::now();
        let motion = Motion::new(true);
        shown.update(
            Body::Placeholder,
            Some(Prompt::Loading {
                verified: false,
                always: false,
            }),
            true,
            motion,
            now,
        );
        let finished = now + motion::FADE / 4;
        let loading = shown.frame(finished).prompt.unwrap();
        shown.update(
            Body::Placeholder,
            Some(Prompt::AllowedOnce { verified: false }),
            true,
            motion,
            finished,
        );
        let allowed = shown.frame(finished).prompt.unwrap();
        assert_eq!(allowed.incoming_alpha, 0.0);
        assert!(allowed.outgoing[0].0 == blocked);
        assert_eq!(allowed.outgoing[0].1, loading.outgoing[0].1);
        assert_eq!(allowed.outgoing.len(), 1);
        assert_eq!(loading.incoming_alpha, 0.);
        let arriving = shown
            .frame(finished + RENDERER_EXIT + PROMPT_ENTER / 2)
            .prompt
            .unwrap();
        assert!(arriving.incoming_alpha > 0.);
        assert_eq!(arriving.outgoing[0].1, 0.);
    }

    #[test]
    fn a_failure_reveals_the_prompt_and_retry_keeps_its_height() {
        let now = Instant::now();
        let motion = Motion::new(true);
        let mut shown = Shown::new(Weak::new(), None, true, false, None);
        shown.update(
            Body::Native,
            Some(Prompt::Unavailable {
                verified: false,
                always: false,
                images: false,
                failure: None,
            }),
            true,
            motion,
            now,
        );
        let start = shown.frame(now).prompt.unwrap();
        let mid = shown.frame(now + motion::FADE / 3).prompt.unwrap();
        assert_eq!(start.height, 0.);
        assert!(mid.height > 0. && mid.height < 1.);
        assert_eq!(mid.incoming_alpha, mid.height);

        let retry = now + motion::FADE;
        shown.update(Body::Native, Some(Prompt::Retrying), true, motion, retry);
        let frame = shown.frame(retry).prompt.unwrap();
        assert_eq!(frame.height, 1.);
        assert_eq!(frame.incoming_alpha, 0.);
        assert!(matches!(frame.incoming, Some(Prompt::Retrying)));
        let leaving = shown.frame(retry + RENDERER_EXIT / 2).prompt.unwrap();
        assert_eq!(leaving.incoming_alpha, 0.);
        assert!(leaving.outgoing[0].1 > 0.);
        let entering = shown.frame(retry + PROMPT_SWAP * 3 / 4).prompt.unwrap();
        assert!(entering.incoming_alpha > 0. && entering.incoming_alpha < 1.);
        assert_eq!(entering.outgoing[0].1, 0.);
        let entered = shown.frame(retry + PROMPT_SWAP).prompt.unwrap();
        assert_eq!(entered.incoming_alpha, 1.);
    }

    #[test]
    fn a_retry_label_hands_off_to_the_failure_without_a_blank_frame() {
        let now = Instant::now();
        let motion = Motion::new(true);
        let mut shown = Shown::new(Weak::new(), None, false, false, Some(Prompt::Retrying));
        shown.update(
            Body::Native,
            Some(Prompt::Unavailable {
                verified: false,
                always: false,
                images: true,
                failure: None,
            }),
            true,
            motion,
            now,
        );
        let halfway_out = shown.frame(now + RENDERER_EXIT / 2).prompt.unwrap();
        assert_eq!(halfway_out.incoming_alpha, 0.);
        assert!(halfway_out.outgoing[0].1 >= motion::ARRIVE_FROM);
        let seam = shown.frame(now + RENDERER_EXIT).prompt.unwrap();
        assert_eq!(seam.incoming_alpha, motion::ARRIVE_FROM);
        assert_eq!(seam.outgoing[0].1, 0.);
        assert_eq!(seam.height, 1.);
        let arriving = shown
            .frame(now + (RENDERER_EXIT + PROMPT_SWAP) / 2)
            .prompt
            .unwrap();
        assert!(arriving.incoming_alpha > 0.);
        assert_eq!(arriving.outgoing[0].1, 0.);
    }

    #[test]
    fn a_prompt_click_finds_its_card_after_an_insertion() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            let [first, second] = inbox.session.messages.as_slice() else {
                panic!("two messages")
            };
            let target = second.id.clone();
            let mut inserted = first.clone();
            inserted.id = "inserted".into();
            inserted.email = "inserted@example.test".into();
            for message in [first, second] {
                let Rich::Html(body) = &message.rich else {
                    panic!("HTML fixture")
                };
                let key = inbox.web_mail.key(message, body, &inbox.theme, 440, false);
                assert!(matches!(
                    inbox.web_mail.image_prompt(&key, false, true, false),
                    Some(Prompt::Blocked { .. })
                ));
            }
            inbox.session.messages.insert(0, inserted);
            inbox.click_html_action(&target, Action::AllowMessageImages, cx);
            assert_eq!(inbox.session.message_cursor, 2);
            assert!(inbox.web_mail.allowed_once.contains_key(&target));
            assert_eq!(inbox.web_mail.allowed_once.len(), 1);
        });
    }

    #[test]
    fn native_round_trip_keeps_the_one_time_snapshot_under_cache_pressure() {
        super::super::tests::with_pending_inbox(|inbox, cx| {
            split_view(inbox);
            inbox.html_reading_action("newer", Action::AllowMessageImages, cx);
            inbox.html_reading_action("newer", Action::ToggleWebView, cx);
            let message = &inbox.session.messages[1];
            let Rich::Html(body) = &message.rich else {
                panic!("HTML fixture")
            };
            let key = inbox.web_mail.key(message, body, &inbox.theme, 440, false);
            assert!(key.images);
            let image = snapshot();
            inbox.web_mail.cache.push_back(Cached {
                key: key.clone(),
                picture: Some(image.clone()),
                overflow: None,
                image_failure: None,
            });
            for n in 0..CACHE_SIZE {
                let key = Key {
                    id: n.to_string(),
                    ..key.clone()
                };
                inbox.web_mail.cache.push_back(Cached {
                    key,
                    picture: None,
                    overflow: None,
                    image_failure: None,
                });
            }
            for expect_web in [false, true] {
                inbox.html_reading_action("newer", Action::ToggleWebView, cx);
                let now = Instant::now();
                let frames = inbox.web_mail.frames(
                    &inbox.session.messages,
                    (Some(1), &[true, true], &HashSet::new()),
                    &inbox.theme,
                    440.,
                    (Motion::new(false), now, now),
                    cx,
                );
                assert_eq!(
                    matches!(&frames["newer"].body, Body::Web(shown) if shown.image.id == image.image.id),
                    expect_web
                );
                assert!(
                    inbox
                        .web_mail
                        .next_snapshot(std::slice::from_ref(&key))
                        .is_none()
                );
            }
        });
    }
}
