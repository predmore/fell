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
const GAP_PX: f32 = 1.;

/// The room a list of people keeps after each person for their button, so
/// it never covers the next one.
/// The button sits close to its own person, and the next person keeps the
/// gap people had before.
pub(crate) const COPY_SLOT_PX: f32 = GAP_PX + BUTTON_PX + 8.;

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
            Self::Person { email, .. } => crate::present::copyable_address(email),
            Self::Subject(subject) => clipboard_safe(&crate::present::one_line(subject)),
        }
    }

    /// Nothing is left once the text is made safe to copy: no button, no
    /// menu rows.
    pub(crate) fn is_empty(&self) -> bool {
        self.text().trim().is_empty()
    }

    /// What the status bar says when there is nothing to copy.
    pub(crate) fn nothing(&self) -> &'static str {
        match self {
            Self::Person { .. } => "No address to copy",
            Self::Subject(_) => "No subject to copy",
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

/// Text as it may go to the clipboard from received mail: direction
/// overrides and other controls, which could reorder what the paste shows,
/// are dropped. Joiners stay, so emoji sequences and scripts that need them
/// copy whole.
fn clipboard_safe(text: &str) -> String {
    text.chars()
        .filter(|&ch| {
            !ch.is_control()
                && !matches!(
                    ch,
                    '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
                )
        })
        .collect()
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
    /// Which header row this is: the same person can appear in more than
    /// one message.
    key: SharedString,
    target: CopyTarget,
    /// The region's visible bounds.
    bounds: Bounds<Pixels>,
    leaves: Range<usize>,
    hitbox: Hitbox,
    /// What the button paints over: the card or the reader.
    fill: u32,
    /// The region's content mask: a row scrolled under the pinned title
    /// keeps its button under it too.
    clip: Bounds<Pixels>,
}

struct Button {
    key: SharedString,
    target: CopyTarget,
    /// The alpha the current fade started from.
    from: f32,
    fade: Option<Transition>,
    /// Fading in (or shown), as opposed to leaving.
    rising: bool,
    /// When the check replaced the icon.
    copied: Option<Option<Transition>>,
    /// Where this frame draws it, and what of it shows.
    rect: Option<Bounds<Pixels>>,
    clip: Bounds<Pixels>,
    fill: u32,
    /// How far the button leans to its hover look (0 at rest, `HOVER` under
    /// the pointer, `PRESS` pressed), easing between them. A leaving button
    /// keeps the look it had and fades with it.
    look: (f32, f32, Option<Transition>),
}

/// The hover fill's share of the button under the pointer, and pressed.
const HOVER: f32 = 0.45;
const PRESS: f32 = 0.7;

impl Button {
    fn new(region: &CopyRegion, now: Instant, motion: Motion) -> Self {
        Self {
            key: region.key.clone(),
            target: region.target.clone(),
            from: 0.,
            fade: motion.start(motion::FADE, now),
            rising: true,
            copied: None,
            rect: None,
            clip: region.clip,
            fill: region.fill,
            look: (0., 0., None),
        }
    }

    fn look(&self, now: Instant) -> f32 {
        let (from, to, fade) = self.look;
        motion::lerp(from, to, motion::progress(fade.as_ref(), now))
    }

    /// Ease toward `to`: quickly in, and over `FADE` out, from where it is
    /// drawn now.
    fn lean(&mut self, to: f32, now: Instant, motion: Motion) {
        if self.look.1 == to {
            return;
        }
        let duration = if to > self.look(now) {
            motion::QUICK
        } else {
            motion::FADE
        };
        self.look = (self.look(now), to, motion.start(duration, now));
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
            || self.look.2.is_some_and(|fade| fade.running(now))
    }
}

#[derive(Default)]
pub(super) struct CopyButtons {
    regions: Vec<CopyRegion>,
    /// The row the pointer is over: its text or its button.
    wanted: Option<SharedString>,
    shown: Option<Button>,
    leaving: Option<Button>,
    /// The shown button's hitbox this frame.
    hitbox: Option<Hitbox>,
    hovered: bool,
    pressed: bool,
    /// The pointer left the window. The last hit test still names where it
    /// was, so buttons wait for its first move back in: GPUI learns a
    /// window is hovered again (Wayland's enter) without learning where.
    outside: bool,
    /// A wanted row with no place for its button (gone, or its line under
    /// the pinned title): nothing is pending for it.
    parked: Option<SharedString>,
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
        (key, target, fill): (SharedString, CopyTarget, u32),
        bounds: Bounds<Pixels>,
        leaves: Range<usize>,
        window: &mut Window,
    ) {
        let clip = window.content_mask().bounds;
        // The band past the text reaches the button, so the pointer can
        // cross to it without the button starting to leave.
        let reach = Bounds {
            origin: bounds.origin,
            size: size(bounds.size.width + px(GAP_PX), bounds.size.height),
        };
        let hitbox = window.insert_hitbox(reach, HitboxBehavior::Normal);
        self.regions.push(CopyRegion {
            key,
            target,
            bounds,
            leaves,
            hitbox,
            fill,
            clip,
        });
    }

    /// The row whose text or button is under the pointer, as of the
    /// latest hit test.
    fn hovered_key(&self, window: &Window) -> Option<SharedString> {
        if let (Some(hitbox), Some(button)) = (&self.hitbox, &self.shown)
            && hitbox.is_hovered(window)
        {
            return Some(button.key.clone());
        }
        self.hovered_region(window).map(|region| region.key.clone())
    }

    fn hovered_region(&self, window: &Window) -> Option<&CopyRegion> {
        self.regions
            .iter()
            .rev()
            .find(|region| region.hitbox.is_hovered(window))
    }

    /// The person or subject under the pointer, or whose button it is on.
    pub(super) fn target_under(&self, window: &Window) -> Option<CopyTarget> {
        match &self.shown {
            Some(button) if self.over_button(window) => Some(button.target.clone()),
            _ => self
                .hovered_region(window)
                .map(|region| region.target.clone()),
        }
    }

    pub(super) fn over_button(&self, window: &Window) -> bool {
        self.hitbox
            .as_ref()
            .is_some_and(|hitbox| hitbox.is_hovered(window))
    }

    /// The pointer left the window: what it showed fades out. Returns
    /// whether anything changed.
    pub(super) fn leave_window(&mut self, left_held: bool) -> bool {
        let changed = self.wanted.is_some() || self.hovered;
        self.wanted = None;
        self.hovered = false;
        self.outside = true;
        if !left_held {
            self.pressed = false;
        }
        changed
    }

    /// Whether `target` is still drawn under `at`, or beside it where its
    /// button sits.
    pub(super) fn has_region_at(&self, target: &CopyTarget, at: Point<Pixels>) -> bool {
        self.regions.iter().any(|region| {
            let bounds = region.hitbox.bounds;
            let reach = Bounds {
                origin: bounds.origin,
                size: size(bounds.size.width + px(COPY_SLOT_PX), bounds.size.height),
            };
            &region.target == target && reach.contains(&at)
        })
    }

    /// Follow the pointer. Returns whether the frame needs drawing again.
    /// `pressing` is a text press in progress; `left_held` whether the left
    /// button is down at all.
    /// `moved` is a pointer move in the window, rather than a frame.
    pub(super) fn track(
        &mut self,
        window: &Window,
        (pressing, left_held, moved): (bool, bool, bool),
    ) -> bool {
        // A release the window never saw ends a press on the button.
        if !left_held {
            self.pressed = false;
        }
        if moved {
            self.outside = false;
        }
        let wanted = if self.outside || pressing && !self.pressed {
            // Outside the window, or a drag across the header: no buttons.
            None
        } else {
            self.hovered_key(window)
        };
        let hovered = !self.outside && self.over_button(window);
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
        let wanted = self
            .wanted
            .as_ref()
            .and_then(|key| self.regions.iter().find(|region| &region.key == key));
        let keep = matches!(
            (&self.shown, wanted),
            (Some(button), Some(region)) if button.key == region.key
        );
        if keep && let (Some(button), Some(region)) = (self.shown.as_mut(), wanted) {
            // The card's fill follows its focus.
            button.fill = region.fill;
            if button.target != region.target {
                // The row now names someone else (a draft's preview
                // refreshed): copy what it shows, show no check for the one
                // before, and let go of a press made on them.
                button.target = region.target.clone();
                button.copied = None;
                self.pressed = false;
            }
        }
        if !keep {
            if let Some(mut old) = self.shown.take() {
                old.turn(false, now, motion);
                self.leaving = Some(old);
            }
            if let Some(region) = wanted {
                self.shown = Some(match self.leaving.take() {
                    Some(mut back) if back.key == region.key => {
                        // Back under the pointer: a new hover, so the copy
                        // mark rather than an earlier check.
                        back.turn(true, now, motion);
                        back.target = region.target.clone();
                        back.fill = region.fill;
                        back.copied = None;
                        back
                    }
                    leaving => {
                        self.leaving = leaving;
                        Button::new(region, now, motion)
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
            let region = self.regions.iter().find(|region| region.key == button.key);
            if let Some(region) = region {
                // The button may reach past the region sideways, into the
                // room kept for it, but never past the region's top or
                // bottom edge: the pinned title covers a scrolled row.
                button.clip = Bounds::from_corners(
                    point(limit.left(), region.clip.top().max(limit.top())),
                    point(limit.right(), region.clip.bottom().min(limit.bottom())),
                );
            }
            button.rect = region
                .and_then(|region| place(region, leaves, limit, window))
                .filter(|rect| !rect.intersect(&button.clip).is_empty());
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
        self.parked = match (&self.wanted, &self.shown) {
            (Some(key), None) => Some(key.clone()),
            _ => None,
        };
        let look = match (self.hovered, self.pressed) {
            (true, true) => PRESS,
            (true, false) => HOVER,
            (false, _) => 0.,
        };
        if let Some(button) = self.shown.as_mut() {
            button.lean(look, now, motion);
        }
        // The wheel still scrolls the reader under the button.
        self.hitbox = self.shown.as_ref().and_then(|button| {
            let rect = button.rect?.intersect(&button.clip);
            Some(window.insert_hitbox(rect, HitboxBehavior::BlockMouseExceptScroll))
        });
    }

    /// A button is fading, or the pointer wants one the next frame starts:
    /// the inbox keeps drawing frames and its motion clock running.
    pub(super) fn animating(&self, now: Instant) -> bool {
        self.leaving.is_some()
            || self
                .shown
                .as_ref()
                .is_some_and(|button| button.running(now))
            || match (&self.wanted, &self.shown) {
                (Some(key), Some(button)) => {
                    &button.key != key && self.parked.as_ref() != Some(key)
                }
                (Some(key), None) => self.parked.as_ref() != Some(key),
                (None, Some(_)) => true,
                (None, None) => false,
            }
    }

    /// A press on the shown button. Returns whether it took the press; only
    /// a `left` press can copy.
    pub(super) fn press(&mut self, window: &Window, left: bool) -> bool {
        let over = self
            .hitbox
            .as_ref()
            .is_some_and(|hitbox| hitbox.is_hovered(window));
        // Every left press starts over: one the window never saw end
        // leaves nothing behind.
        if left {
            self.pressed = over;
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
        for button in [&self.leaving, &self.shown].into_iter().flatten() {
            paint_button(button, colors, now, window);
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
        Some(leaf) if leaf.keyed() && !leaf.is_object() && leaf.line_count() > 0 => {
            let line = leaf.line_count() - 1;
            let (shaped, origin) = leaf.shape(line, window);
            let end = if leaf.rtl() {
                leaf.bounds.right()
            } else {
                origin.x + shaped.layout().width
            };
            (end, origin.y, leaf.line_boxes().height(line))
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

fn paint_button(button: &Button, colors: CopyColors, now: Instant, window: &mut Window) {
    let alpha = button.alpha(now);
    let Some(rect) = button.rect.filter(|_| alpha > 0.) else {
        return;
    };
    window.with_content_mask(
        Some(gpui::ContentMask {
            bounds: button.clip,
        }),
        |window| {
            paint_button_at(rect, button, colors, (alpha, now), window);
        },
    );
}

fn paint_button_at(
    rect: Bounds<Pixels>,
    button: &Button,
    colors: CopyColors,
    (alpha, now): (f32, Instant),
    window: &mut Window,
) {
    let color = |rgb: u32, opacity: f32| Hsla::from(gpui::rgb(rgb)).opacity(opacity * alpha);
    // The button covers what it sits on, so the icon reads cleanly.
    let look = button.look(now);
    let fill = motion::mix(button.fill, colors.hover_fill, look);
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
    let icon = motion::mix(colors.icon, colors.hover_icon, (look / HOVER).min(1.));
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
    // A larger button, as beside the subject, draws a heavier line.
    let stroke = px(scale.max(1.));
    let sheet = |bounds, background: Hsla| {
        quad(
            bounds,
            Corners::all(px(1.5 * scale)),
            background,
            Edges::all(stroke),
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
    let mut path = PathBuilder::stroke(px(1.5 * scale.max(1.)));
    path.move_to(at(4., 8.5));
    path.line_to(at(6.5, 11.));
    path.line_to(at(11.5, 5.));
    if let Ok(path) = path.build() {
        window.paint_path(path, ink);
    }
}

#[cfg(test)]
mod tests {
    use super::CopyTarget;

    #[test]
    fn a_subject_copies_without_direction_overrides_but_keeps_joiners() {
        let subject = CopyTarget::subject(
            "Invoice \u{202e}fdp.exe\u{202c} for \u{1f469}\u{200d}\u{1f4bb}\n team",
        );
        assert_eq!(
            subject.text(),
            "Invoice fdp.exe for \u{1f469}\u{200d}\u{1f4bb} team"
        );
    }
}
