//! Copy buttons beside the people and the subject in the reader header.
//!
//! A header row that names a person (or the subject) registers a copy
//! region while it prepaints. While the pointer is over that text, a small
//! button fades in just past the end of it, painted over whatever follows,
//! so nothing moves. The button takes its own clicks: neither the text
//! beneath it nor the recipient row's disclosure sees them. A click copies
//! the address (or the subject) whole, and the button shows a check until
//! the pointer leaves. The right-click menu offers the same through
//! [`CopyTarget`].

use super::*;
use gpui::{BorderStyle, Corners, Edges, Hsla, PathBuilder, quad};

/// The button's side, and its gap from the end of the text.
const BUTTON_PX: f32 = 16.;
const GAP_PX: f32 = 3.;

/// The room a list of people keeps after each person for their button, so
/// it never covers the next one.
pub(crate) const COPY_SLOT_PX: f32 = BUTTON_PX + GAP_PX + 2.;

/// What a copy region copies whole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CopyTarget {
    Person {
        name: Option<Arc<str>>,
        email: Arc<str>,
    },
    Subject(Arc<str>),
}

impl CopyTarget {
    pub(crate) fn person(name: Option<&str>, email: &str) -> Self {
        Self::Person {
            name: name
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(Arc::from),
            email: Arc::from(email.trim()),
        }
    }

    pub(crate) fn subject(subject: &str) -> Self {
        Self::Subject(Arc::from(subject))
    }

    /// The text a click on the button copies.
    pub(crate) fn text(&self) -> String {
        match self {
            Self::Person { email, .. } => crate::present::display_safe(email),
            Self::Subject(subject) => crate::present::one_line(subject),
        }
    }

    /// What the status bar says once it is copied.
    pub(crate) fn notice(&self) -> String {
        match self {
            Self::Person { .. } => format!("Copied {}", self.text()),
            Self::Subject(_) => "Copied subject".into(),
        }
    }
}

/// What the view does with a click on a copy button: put the text on the
/// clipboard and say so, on the same frame.
pub(crate) type OnCopy = Rc<dyn Fn(&CopyTarget, &mut Window, &mut App)>;

/// The colours copy buttons paint with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CopyColors {
    /// The resting icon: quiet, like the address beside it.
    pub icon: u32,
    /// The icon under the pointer.
    pub hover_icon: u32,
    /// The button's fill under the pointer.
    pub hover_fill: u32,
    /// The check after a copy.
    pub done: u32,
}

pub(super) struct CopyRegion {
    target: CopyTarget,
    /// The region's visible bounds.
    bounds: Bounds<Pixels>,
    leaves: Range<usize>,
    hitbox: Hitbox,
    /// What the button paints over: the card or the reader.
    fill: u32,
}

struct Button {
    target: CopyTarget,
    /// The alpha the current fade started from.
    from: f32,
    fade: Option<Transition>,
    /// Fading in (or shown), as opposed to leaving.
    rising: bool,
    /// When the check replaced the icon.
    copied: Option<Option<Transition>>,
    /// Where this frame draws it.
    rect: Option<Bounds<Pixels>>,
    fill: u32,
}

impl Button {
    fn new(target: CopyTarget, fill: u32, now: Instant, motion: Motion) -> Self {
        Self {
            target,
            from: 0.,
            fade: motion.start(motion::FADE, now),
            rising: true,
            copied: None,
            rect: None,
            fill,
        }
    }

    fn alpha(&self, now: Instant) -> f32 {
        let to = if self.rising { 1. } else { 0. };
        motion::lerp(self.from, to, motion::progress(self.fade.as_ref(), now))
    }

    /// Turn around from where it is drawn now.
    fn turn(&mut self, rising: bool, now: Instant, motion: Motion) {
        if self.rising == rising {
            return;
        }
        self.from = self.alpha(now);
        self.rising = rising;
        self.fade = motion.start(motion::FADE, now);
    }

    fn running(&self, now: Instant) -> bool {
        self.fade.is_some_and(|fade| fade.running(now))
            || self.copied.flatten().is_some_and(|fade| fade.running(now))
    }
}

#[derive(Default)]
pub(super) struct CopyButtons {
    regions: Vec<CopyRegion>,
    /// The target the pointer is over: its text or its button.
    wanted: Option<CopyTarget>,
    shown: Option<Button>,
    leaving: Option<Button>,
    /// The shown button's hitbox this frame.
    hitbox: Option<Hitbox>,
    hovered: bool,
    pressed: bool,
}

impl CopyButtons {
    pub(super) fn begin_frame(&mut self) {
        self.regions.clear();
        self.hitbox = None;
    }

    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(super) fn register(
        &mut self,
        target: CopyTarget,
        fill: u32,
        bounds: Bounds<Pixels>,
        leaves: Range<usize>,
        window: &mut Window,
    ) {
        // The band past the text reaches the button, so the pointer can
        // cross to it without the button starting to leave.
        let reach = Bounds {
            origin: bounds.origin,
            size: size(bounds.size.width + px(GAP_PX), bounds.size.height),
        };
        let hitbox = window.insert_hitbox(reach, HitboxBehavior::Normal);
        self.regions.push(CopyRegion {
            target,
            bounds,
            leaves,
            hitbox,
            fill,
        });
    }

    /// The target whose text or button is under the pointer, as of the
    /// latest hit test.
    pub(super) fn hovered_target(&self, window: &Window) -> Option<CopyTarget> {
        if let (Some(hitbox), Some(button)) = (&self.hitbox, &self.shown)
            && hitbox.is_hovered(window)
        {
            return Some(button.target.clone());
        }
        self.region_under(window)
    }

    /// The person or subject under the pointer, not counting the button.
    pub(super) fn region_under(&self, window: &Window) -> Option<CopyTarget> {
        self.regions
            .iter()
            .rev()
            .find(|region| region.hitbox.is_hovered(window))
            .map(|region| region.target.clone())
    }

    /// Whether `target` is still drawn under `at`.
    pub(super) fn has_region_at(&self, target: &CopyTarget, at: Point<Pixels>) -> bool {
        self.regions
            .iter()
            .any(|region| &region.target == target && region.hitbox.bounds.contains(&at))
    }

    /// Follow the pointer. Returns whether the frame needs drawing again.
    pub(super) fn track(&mut self, window: &Window, pressing: bool) -> bool {
        let wanted = if pressing && !self.pressed {
            // A drag across the header shows no buttons.
            None
        } else {
            self.hovered_target(window)
        };
        let hovered = self
            .hitbox
            .as_ref()
            .is_some_and(|hitbox| hitbox.is_hovered(window));
        let changed = wanted != self.wanted || hovered != self.hovered;
        self.wanted = wanted;
        self.hovered = hovered;
        changed
    }

    /// After the reader's text prepainted: bring the buttons to what the
    /// pointer wants, place them, and give the shown one its hitbox. Its
    /// hitbox goes in after everything it covers, so it takes the click.
    pub(super) fn settle(
        &mut self,
        leaves: &[Leaf],
        limit: Bounds<Pixels>,
        (now, motion): (Instant, Motion),
        window: &mut Window,
    ) {
        let wanted = self.wanted.clone().and_then(|target| {
            let region = self.regions.iter().find(|region| region.target == target)?;
            Some((target, region.fill))
        });
        let keep = matches!(
            (&self.shown, &wanted),
            (Some(button), Some((target, _))) if &button.target == target
        );
        if !keep {
            if let Some(mut old) = self.shown.take() {
                old.turn(false, now, motion);
                self.leaving = Some(old);
            }
            if let Some((target, fill)) = wanted {
                self.shown = Some(match self.leaving.take() {
                    Some(mut back) if back.target == target => {
                        back.turn(true, now, motion);
                        back.fill = fill;
                        back
                    }
                    leaving => {
                        self.leaving = leaving;
                        Button::new(target, fill, now, motion)
                    }
                });
                self.pressed = false;
            }
        }
        if self
            .leaving
            .as_ref()
            .is_some_and(|button| button.alpha(now) <= 0. || !button.running(now))
        {
            self.leaving = None;
        }
        for button in [&mut self.shown, &mut self.leaving].into_iter().flatten() {
            button.rect = self
                .regions
                .iter()
                .find(|region| region.target == button.target)
                .and_then(|region| place(region, leaves, limit, window));
        }
        // What has no place left on screen goes at once.
        if self
            .leaving
            .as_ref()
            .is_some_and(|button| button.rect.is_none())
        {
            self.leaving = None;
        }
        if self
            .shown
            .as_ref()
            .is_some_and(|button| button.rect.is_none())
        {
            self.shown = None;
        }
        self.hitbox = self
            .shown
            .as_ref()
            .and_then(|button| button.rect)
            .map(|rect| window.insert_hitbox(rect, HitboxBehavior::BlockMouse));
    }

    pub(super) fn animating(&self, now: Instant) -> bool {
        self.leaving.is_some()
            || self
                .shown
                .as_ref()
                .is_some_and(|button| button.running(now))
    }

    /// A press on the shown button. Returns whether it took the press; only
    /// a `left` press can copy.
    pub(super) fn press(&mut self, window: &Window, left: bool) -> bool {
        let over = self
            .hitbox
            .as_ref()
            .is_some_and(|hitbox| hitbox.is_hovered(window));
        if over && left {
            self.pressed = true;
        }
        over
    }

    /// A release: the target to copy when it ends a press on the button.
    pub(super) fn release(
        &mut self,
        window: &Window,
        (now, motion): (Instant, Motion),
    ) -> Option<CopyTarget> {
        let pressed = std::mem::take(&mut self.pressed);
        let over = self
            .hitbox
            .as_ref()
            .is_some_and(|hitbox| hitbox.is_hovered(window));
        let button = self.shown.as_mut().filter(|_| pressed && over)?;
        button.copied = Some(motion.start(motion::QUICK, now));
        Some(button.target.clone())
    }

    /// The shown button and where it is drawn.
    #[cfg(test)]
    pub(super) fn shown(&self) -> Option<(CopyTarget, Bounds<Pixels>)> {
        let button = self.shown.as_ref()?;
        Some((button.target.clone(), button.rect?))
    }

    pub(super) fn pressed(&self) -> bool {
        self.pressed
    }

    pub(super) fn paint(&self, colors: CopyColors, now: Instant, window: &mut Window) {
        if let Some(hitbox) = &self.hitbox {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }
        if let Some(button) = &self.leaving {
            paint_button(button, colors, (false, false), now, window);
        }
        if let Some(button) = &self.shown {
            paint_button(button, colors, (self.hovered, self.pressed), now, window);
        }
    }
}

/// Just past the end of the region's text, on its last line. Clipped text
/// ends at the region's edge, and the button stays inside `limit`.
fn place(
    region: &CopyRegion,
    leaves: &[Leaf],
    limit: Bounds<Pixels>,
    window: &Window,
) -> Option<Bounds<Pixels>> {
    let (end, top, height) = match leaves.get(region.leaves.clone()).and_then(<[Leaf]>::last) {
        Some(leaf) if leaf.keyed() && leaf.line_count() > 0 => {
            let line = leaf.line_count() - 1;
            let (shaped, origin) = leaf.shape(line, window);
            let end = if leaf.rtl() {
                leaf.bounds.right()
            } else {
                origin.x + shaped.layout().width
            };
            (end, origin.y, leaf.line_height)
        }
        _ => (
            region.bounds.right(),
            region.bounds.top(),
            region.bounds.size.height,
        ),
    };
    // A larger line, as the subject's, gets a larger button.
    let side = (height * 0.8).clamp(px(BUTTON_PX), px(22.));
    let end = end.min(region.bounds.right());
    let x = (end + px(GAP_PX)).min(limit.right() - side);
    let y = top + (height - side) / 2.;
    let rect = Bounds {
        origin: point(x, y),
        size: size(side, side),
    };
    // A button whose line has scrolled out of the reader is not drawn.
    (rect.bottom() > limit.top() && rect.top() < limit.bottom()).then_some(rect)
}

fn paint_button(
    button: &Button,
    colors: CopyColors,
    (hovered, pressed): (bool, bool),
    now: Instant,
    window: &mut Window,
) {
    let alpha = button.alpha(now);
    let Some(rect) = button.rect.filter(|_| alpha > 0.) else {
        return;
    };
    let color = |rgb: u32, opacity: f32| Hsla::from(gpui::rgb(rgb)).opacity(opacity * alpha);
    // The button covers what it sits on, so the icon reads cleanly.
    let fill = if hovered {
        let mix = if pressed { 0.7 } else { 0.45 };
        crate::motion::mix(button.fill, colors.hover_fill, mix)
    } else {
        button.fill
    };
    window.paint_quad(quad(
        rect,
        Corners::all(px(4.)),
        color(fill, 1.),
        Edges::default(),
        gpui::transparent_black(),
        BorderStyle::default(),
    ));
    let done = button
        .copied
        .map_or(0., |fade| motion::progress(fade.as_ref(), now));
    let icon = if hovered {
        colors.hover_icon
    } else {
        colors.icon
    };
    if done < 1. {
        paint_sheets(rect, color(icon, 1. - done), color(fill, 1.), window);
    }
    if done > 0. {
        paint_check(rect, color(colors.done, done), window);
    }
}

/// Two overlapping sheets: the usual mark for copy.
fn paint_sheets(rect: Bounds<Pixels>, ink: Hsla, fill: Hsla, window: &mut Window) {
    let scale = f32::from(rect.size.width) / BUTTON_PX;
    let at = |x: f32, y: f32, w: f32, h: f32| Bounds {
        origin: rect.origin + point(px(x * scale), px(y * scale)),
        size: size(px(w * scale), px(h * scale)),
    };
    let sheet = |bounds, background: Hsla| {
        quad(
            bounds,
            Corners::all(px(1.5)),
            background,
            Edges::all(px(1.)),
            ink,
            BorderStyle::default(),
        )
    };
    window.paint_quad(sheet(at(3., 2.5, 7., 8.), gpui::transparent_black()));
    window.paint_quad(sheet(at(6., 5.5, 7., 8.), fill));
}

fn paint_check(rect: Bounds<Pixels>, ink: Hsla, window: &mut Window) {
    let scale = f32::from(rect.size.width) / BUTTON_PX;
    let at = |x: f32, y: f32| rect.origin + point(px(x * scale), px(y * scale));
    let mut path = PathBuilder::stroke(px(1.5));
    path.move_to(at(4., 8.5));
    path.line_to(at(6.5, 11.));
    path.line_to(at(11.5, 5.));
    if let Ok(path) = path.build() {
        window.paint_path(path, ink);
    }
}
