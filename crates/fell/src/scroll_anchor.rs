//! Hold a message at a given viewport Y using this frame's layout.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
    sync::{Arc, Weak},
    time::Instant,
};

use gpui::{AnyElement, App, Bounds, IntoElement, LayoutId, Pixels, ScrollHandle, Window, px};

use crate::{frame_log::SharedFrameLog, model::Session, motion, present};

/// A message's index and its top relative to the scroll viewport.
#[derive(Clone, Copy)]
pub(super) struct ScrollAnchor {
    pub index: usize,
    pub y: Pixels,
    /// For an automatic or pending preview, align to a complete header
    /// when the selected message is too close to the end to align itself.
    pub snap_headers: bool,
    /// Starting window Y and easing progress for a body-growth landing.
    pub body_scroll: Option<(Pixels, f32)>,
}

/// An explicit message jump owns its landing even if it starts with a
/// glide. Once the glide ends or a key settles it, use fresh layout bounds.
#[derive(Default)]
pub(super) struct ReaderLanding {
    id: Option<String>,
    position: Option<Rc<Cell<Pixels>>>,
}

impl ReaderLanding {
    pub fn hold(&mut self, id: Option<&str>) {
        self.id = id.map(str::to_owned);
        self.position = None;
    }

    pub fn hold_position(&mut self, id: &str, y: Pixels) {
        self.id = Some(id.to_owned());
        self.position = Some(Rc::new(Cell::new(y)));
    }

    pub fn preserves_position(&self) -> bool {
        self.position.is_some()
    }

    pub fn holds_header(&self) -> bool {
        self.id.is_some()
    }

    pub fn position(&self) -> Option<Rc<Cell<Pixels>>> {
        self.position.clone()
    }

    pub fn anchor(
        &mut self,
        id: Option<&str>,
        mut anchor: ScrollAnchor,
        gliding: bool,
    ) -> Option<ScrollAnchor> {
        if self.id.as_deref() != id {
            self.hold(None);
        }
        if let Some(y) = &self.position {
            anchor.y = y.get();
            anchor.snap_headers = false;
        }
        (!gliding && self.id.is_some()).then_some(anchor)
    }
}

impl ScrollAnchor {
    pub fn landing(session: &Session, reveal: Reveal) -> Self {
        Self {
            index: session.message_cursor,
            y: px(0.),
            snap_headers: reveal == Reveal::Waiting && session.cursor_awaits_body(),
            body_scroll: None,
        }
    }

    /// Capture the first message with a visible part, including a clipped top.
    pub fn capture(scroll: &ScrollHandle, first_message: usize) -> Option<Self> {
        Self::capture_at(scroll, first_message, scroll.offset().y)
    }

    /// As `capture`, using the offset a pending scroll will settle at.
    pub fn capture_at(scroll: &ScrollHandle, first_message: usize, offset: Pixels) -> Option<Self> {
        Self::capture_where(scroll, first_message, offset, |_, _| true)
    }

    /// As `capture_at`, passing over a message the top edge cuts too far to
    /// read (see [`present::readable_at_top`]): a sliver of a folded row
    /// under the subject is not what keys act on.
    pub fn capture_readable_at(
        scroll: &ScrollHandle,
        first_message: usize,
        offset: Pixels,
    ) -> Option<Self> {
        Self::capture_where(scroll, first_message, offset, |y, height| {
            let y = f32::from(y);
            present::readable_at_top(y, y + f32::from(height), 0.)
        })
        .or_else(|| Self::capture_at(scroll, first_message, offset))
    }

    /// Capture the first message whose header starts inside the viewport.
    pub fn capture_header(scroll: &ScrollHandle, first_message: usize) -> Option<Self> {
        Self::capture_where(scroll, first_message, scroll.offset().y, |y, _| y >= px(0.))
    }

    fn capture_where(
        scroll: &ScrollHandle,
        first_message: usize,
        raw_offset: Pixels,
        visible: impl Fn(Pixels, Pixels) -> bool,
    ) -> Option<Self> {
        let view = scroll.bounds();
        // GPUI clamps wheel deltas during prepaint. Capture the position
        // the wheel would have drawn with the old content.
        let offset = clamp_offset(scroll, raw_offset);
        // top_item uses the scroll handle's current offset, which can be
        // past the last visible message or short of a pending destination.
        let start = if raw_offset != scroll.offset().y || raw_offset < offset {
            0
        } else {
            scroll.top_item()
        };
        (start.max(first_message)..scroll.children_count()).find_map(|index| {
            let item = scroll.bounds_for_item(index)?;
            visible_top(view, offset, item)
                .filter(|y| visible(*y, item.size.height))
                .map(|y| Self {
                    index: index - first_message,
                    y,
                    snap_headers: false,
                    body_scroll: None,
                })
        })
    }

    /// Capture a selected message, which can be below the first visible one.
    pub fn capture_message(
        scroll: &ScrollHandle,
        index: usize,
        first_message: usize,
    ) -> Option<Self> {
        Self::capture_message_at(scroll, index, first_message, scroll.offset().y)
    }

    /// As `capture_message`, using the offset a pending scroll will settle at.
    pub fn capture_message_at(
        scroll: &ScrollHandle,
        index: usize,
        first_message: usize,
        offset: Pixels,
    ) -> Option<Self> {
        let item = scroll.bounds_for_item(first_message + index)?;
        visible_top(scroll.bounds(), clamp_offset(scroll, offset), item).map(|y| Self {
            index,
            y,
            snap_headers: false,
            body_scroll: None,
        })
    }
}

pub(super) fn clamped_offset(scroll: &ScrollHandle) -> Pixels {
    clamp_offset(scroll, scroll.offset().y)
}

fn clamp_offset(scroll: &ScrollHandle, offset: Pixels) -> Pixels {
    offset.clamp(-scroll.max_offset().y, px(0.))
}

/// A short, untouched conversation may reveal its newest message after a
/// body download. Reader input takes over until another thread opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reveal {
    Waiting,
    /// First-run preview follows the newest header as its thread fills in.
    Preview,
    Following(RevealPhase),
    /// Hold a selected message after message navigation, or the first visible
    /// message after scrolling.
    Reading {
        selected: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RevealPhase {
    Idle,
    /// The next frame lays out the bodies.
    Laying,
    /// The new message bounds can now be read.
    Ready,
}

impl Reveal {
    pub fn pending(self) -> bool {
        matches!(
            self,
            Self::Following(RevealPhase::Laying | RevealPhase::Ready)
        )
    }

    pub fn body_changed(&mut self, previously_fit: bool) {
        if matches!(self, Self::Following(_)) || (*self == Self::Waiting && previously_fit) {
            *self = Self::Following(RevealPhase::Laying);
        }
    }

    pub fn cancel_pending(&mut self) {
        if self.pending() {
            *self = Self::Following(RevealPhase::Idle);
        }
    }

    pub fn body_anchor(
        self,
        scroll: &ScrollHandle,
        cursor: usize,
        first_message: usize,
    ) -> Option<ScrollAnchor> {
        if self.pending() {
            return None;
        }
        if let Self::Reading { selected } = self {
            if selected
                && let Some(anchor) = ScrollAnchor::capture_message(scroll, cursor, first_message)
            {
                return Some(anchor);
            }
        } else if present::conversation_fits(f32::from(scroll.max_offset().y)) {
            return None;
        }
        ScrollAnchor::capture(scroll, first_message)
    }
}

fn visible_top(view: Bounds<Pixels>, offset: Pixels, item: Bounds<Pixels>) -> Option<Pixels> {
    let top = item.top() + offset;
    (view.size.height > px(0.)
        && item.size.height > px(0.)
        && item.bottom() + offset > view.top()
        && top < view.bottom())
    .then(|| top - view.top())
}

fn continuation_landing(
    view: Bounds<Pixels>,
    body: Bounds<Pixels>,
    native: Bounds<Pixels>,
    fraction: f32,
    headings: impl Iterator<Item = (Pixels, bool)>,
) -> Pixels {
    let mapped = native.size.height * fraction;
    let fallback = (mapped - px(24.)).max(px(0.));
    let mut exact: Option<Pixels> = None;
    let mut match_count = 0;
    let mut nearby: Option<Pixels> = None;
    for (top, matched) in headings {
        let y = top - native.top();
        if matched {
            match_count += 1;
            if exact.is_none_or(|prior| (y - mapped).abs() < (prior - mapped).abs()) {
                exact = Some(y);
            }
        }
        if y >= fallback && y <= mapped + view.size.height {
            nearby = Some(nearby.map_or(y, |prior| prior.min(y)));
        }
    }
    // Uneven reflow can move a unique title quite far. A repeated title is
    // weaker evidence and needs to be within half a viewport of the estimate.
    let match_window = if match_count == 1 {
        view.size.height.max(native.size.height * 0.1)
    } else {
        view.size.height * 0.5
    };
    let into_body = exact
        .filter(|y| (*y - mapped).abs() <= match_window)
        .or(nearby)
        .unwrap_or(fallback);
    // The scroll area's bounds start after the subject and any pinned header.
    offset_to_hold(view, body, px(8.) - into_body)
}

fn offset_to_hold(view: Bounds<Pixels>, item: Bounds<Pixels>, y: Pixels) -> Pixels {
    (y - (item.top() - view.top())).min(px(0.))
}

fn offset_for_body_growth(
    view: Bounds<Pixels>,
    item: Bounds<Pixels>,
    target: Pixels,
    from_y: Pixels,
    progress: f32,
) -> Pixels {
    // Ease the header in window coordinates, so its origin stays fixed as
    // the note band moves the viewport. Cancel the full height change of
    // the cards above it, whose heights are already eased.
    let target_y = item.top() + target;
    let y = from_y + (target_y - from_y) * progress;
    offset_to_hold(view, item, y - view.top())
}

fn offset_to_header(
    view: Bounds<Pixels>,
    item: Bounds<Pixels>,
    y: Pixels,
    headers: &[Bounds<Pixels>],
    bottom_padding: Pixels,
) -> Pixels {
    let target = offset_to_hold(view, item, y);
    let Some(last) = headers.last() else {
        return target;
    };
    let limit = (view.bottom() - last.bottom() - bottom_padding).min(px(0.));
    if target >= limit || limit == px(0.) {
        return target.max(limit);
    }

    // Start on the closest earlier header that still shows the whole
    // selected message, or its start when it cannot fit in the pane.
    let fits = item.size.height <= view.size.height;
    headers
        .iter()
        .rev()
        .map(|header| offset_to_hold(view, *header, y))
        .find(|offset| {
            *offset >= limit
                && *offset < px(0.)
                && if fits {
                    item.bottom() + *offset <= view.bottom()
                } else {
                    item.top() + *offset < view.bottom()
                }
        })
        .unwrap_or(limit)
}

fn offset_to_reveal(view: Bounds<Pixels>, item: Bounds<Pixels>, offset: Pixels) -> Pixels {
    let top = view.top() + px(8.);
    let bottom = view.bottom() - px(8.);
    if item.top() + offset < top {
        (top - item.top()).min(px(0.))
    } else if item.bottom() + offset > bottom {
        bottom - item.bottom()
    } else {
        offset
    }
}

pub(super) type LayoutSlot = Rc<Cell<Option<LayoutId>>>;

#[derive(Clone)]
pub(super) struct Continuation {
    fraction: f32,
    hint: Option<Arc<str>>,
    pub body: LayoutSlot,
    pub native_body: LayoutSlot,
    headings: Rc<RefCell<Vec<HeadingProbe>>>,
}

struct HeadingProbe {
    slot: LayoutSlot,
    matched: bool,
}

impl Continuation {
    pub fn new(fraction: f32, hint: Option<Arc<str>>) -> Self {
        Self {
            fraction,
            hint,
            body: LayoutSlot::default(),
            native_body: LayoutSlot::default(),
            headings: Rc::default(),
        }
    }

    pub fn heading(&self, block: &fell_render::Block, inner: AnyElement) -> LayoutProbe {
        let slot = LayoutSlot::default();
        let matched = self.hint.as_ref().is_some_and(|hint| {
            fell_render::StyledDocument::blocks_text(std::slice::from_ref(block))
                .split_whitespace()
                .eq(hint.split_whitespace())
        });
        self.headings.borrow_mut().push(HeadingProbe {
            slot: slot.clone(),
            matched,
        });
        LayoutProbe { inner, slot }
    }
}

/// Probes for the live conversation. A snapped landing uses the same cards
/// that determine the scroll div's max offset, including its last card.
pub(super) struct MessageProbes {
    anchor: ScrollAnchor,
    glide: Option<LandingGlide>,
    selected: LayoutSlot,
    headers: Vec<LayoutSlot>,
}

/// Previous native layout for a message whose remote images can still resize.
#[derive(Clone, Default)]
pub(super) struct NativeReadingColumn(Rc<RefCell<Option<NativeElementPath>>>);

#[derive(Clone, Default)]
pub(super) struct NativeBodyPosition {
    previous: Rc<RefCell<Option<NativeBodyLayout>>>,
    column: NativeReadingColumn,
}

type ImageLayout = (Option<Weak<crate::render::RemotePictures>>, f32);
type NativeElementPath = smallvec::SmallVec<[usize; 4]>;
type ParagraphSlots = Rc<RefCell<Vec<(u64, LayoutSlot)>>>;
type NativeSlots = Rc<RefCell<NativeProbeSlots>>;
type ElementSlot = (NativeElementPath, LayoutSlot);

#[derive(Default)]
struct NativeProbeSlots {
    elements: Vec<ElementSlot>,
    table_cells: Vec<ElementSlot>,
    tables: Vec<(usize, NativeTableProbes)>,
}

#[derive(Default)]
pub(super) struct NativeTableGeometry {
    elements: Vec<NativeElementBounds>,
    table_cells: Vec<NativeElementBounds>,
}

/// A table contributes either fresh layout slots or its saved geometry
/// relative to the first painted row.
#[derive(Clone)]
pub(super) struct NativeTableProbes {
    slots: NativeSlots,
    projected: Rc<RefCell<Option<ProjectedTable>>>,
    pub path: NativeTablePath,
}

struct ProjectedTable {
    origin: LayoutId,
    geometry: Rc<NativeTableGeometry>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct NativeTablePath {
    parent: NativeElementPath,
    first: usize,
}

impl NativeTableProbes {
    pub fn section(&self) -> NativeElementProbes<'_> {
        NativeElementProbes {
            slots: &self.slots,
            revoke_paragraphs: None,
            parent: self.path.parent.clone(),
            first: self.path.first,
        }
    }

    pub fn capture(&self, top: Pixels, window: &mut Window) -> Rc<NativeTableGeometry> {
        let mut geometry = NativeTableGeometry::default();
        self.slots.borrow().collect(-top, window, &mut geometry);
        Rc::new(geometry)
    }

    pub fn project(&self, origin: LayoutId, geometry: Rc<NativeTableGeometry>) {
        *self.projected.borrow_mut() = Some(ProjectedTable { origin, geometry });
    }

    fn collect(&self, offset: Pixels, window: &mut Window, out: &mut NativeTableGeometry) {
        if let Some(ProjectedTable { origin, geometry }) = self.projected.borrow().as_ref() {
            let top = offset + window.layout_bounds(*origin).top();
            let shifted =
                |(path, start, end): &NativeElementBounds| (path.clone(), top + *start, top + *end);
            out.elements.extend(geometry.elements.iter().map(shifted));
            out.table_cells
                .extend(geometry.table_cells.iter().map(shifted));
        } else {
            self.slots.borrow().collect(offset, window, out);
        }
    }

    fn has_cells(&self) -> bool {
        self.projected.borrow().as_ref().map_or_else(
            || self.slots.borrow().has_cells(),
            |table| !table.geometry.table_cells.is_empty(),
        )
    }
}

impl NativeProbeSlots {
    fn collect(&self, offset: Pixels, window: &mut Window, out: &mut NativeTableGeometry) {
        fn measure(
            entries: &[ElementSlot],
            offset: Pixels,
            window: &mut Window,
            out: &mut Vec<NativeElementBounds>,
        ) {
            out.extend(entries.iter().filter_map(|(path, slot)| {
                let bounds = window.layout_bounds(slot.get()?);
                Some((
                    path.clone(),
                    offset + bounds.top(),
                    offset + bounds.bottom(),
                ))
            }));
        }

        let mut next = 0;
        for (at, table) in &self.tables {
            // Descendants must precede their parent when learning a column.
            measure(&self.elements[next..*at], offset, window, &mut out.elements);
            table.collect(offset, window, out);
            next = *at;
        }
        measure(&self.elements[next..], offset, window, &mut out.elements);
        measure(&self.table_cells, offset, window, &mut out.table_cells);
    }

    fn has_cells(&self) -> bool {
        self.table_cells
            .iter()
            .any(|(_, slot)| slot.get().is_some())
            || self.tables.iter().any(|(_, table)| table.has_cells())
    }
}

/// A path to the native elements in this part of the document.
pub(super) struct NativeElementProbes<'a> {
    slots: &'a NativeSlots,
    revoke_paragraphs: Option<&'a ParagraphSlots>,
    parent: NativeElementPath,
    first: usize,
}

impl NativeElementProbes<'_> {
    fn key(&self, index: usize) -> NativeElementPath {
        let mut key = self.parent.clone();
        key.push(self.first + index);
        key
    }

    pub fn offset(&self, count: usize) -> Self {
        Self {
            slots: self.slots,
            revoke_paragraphs: self.revoke_paragraphs,
            parent: self.parent.clone(),
            first: self.first + count,
        }
    }

    pub fn child(&self, index: usize) -> Self {
        Self {
            slots: self.slots,
            revoke_paragraphs: self.revoke_paragraphs,
            parent: self.key(index),
            first: 0,
        }
    }

    pub fn element(
        &self,
        index: usize,
        block: Option<&fell_render::Block>,
        inner: AnyElement,
    ) -> AnyElement {
        let slot = LayoutSlot::default();
        if let Some(text) = self.revoke_paragraphs
            && let Some(
                block @ (fell_render::Block::Paragraph { .. } | fell_render::Block::Heading { .. }),
            ) = block
            && let Some(key) = paragraph_key(&fell_render::StyledDocument::blocks_text(
                std::slice::from_ref(block),
            ))
        {
            text.borrow_mut().push((key, slot.clone()));
        }
        self.slots
            .borrow_mut()
            .elements
            .push((self.key(index), slot.clone()));
        LayoutProbe { inner, slot }.into_any_element()
    }

    pub fn table_cell_slot(&self) -> LayoutSlot {
        let slot = LayoutSlot::default();
        self.slots
            .borrow_mut()
            .table_cells
            .push((self.parent.clone(), slot.clone()));
        slot
    }

    pub fn cached_table(&self) -> Option<NativeTableProbes> {
        // Paragraph matching needs the freshly laid out revoke snapshot.
        if self.revoke_paragraphs.is_some() {
            return None;
        }
        let table = NativeTableProbes {
            slots: Rc::default(),
            projected: Rc::default(),
            path: NativeTablePath {
                parent: self.parent.clone(),
                first: self.first,
            },
        };
        let mut slots = self.slots.borrow_mut();
        let at = slots.elements.len();
        slots.tables.push((at, table.clone()));
        Some(table)
    }
}

type NativeElementBounds = (NativeElementPath, Pixels, Pixels);
type NativeAnchor<'a> = (&'a NativeElementPath, Pixels, bool);

struct NativeBodyLayout {
    images: ImageLayout,
    width: Pixels,
    body: (Pixels, Pixels),
    elements: Vec<NativeElementBounds>,
    table_cells: Vec<NativeElementBounds>,
}

impl NativeBodyLayout {
    fn anchor(
        &self,
        top: Pixels,
        reading_column: Option<&NativeElementPath>,
        learn_column: bool,
    ) -> (Option<NativeAnchor<'_>>, Option<&NativeElementPath>) {
        if top <= self.body.0 || top >= self.body.1 {
            return (None, None);
        }
        let cells_at_top = || {
            self.table_cells
                .iter()
                .filter(|(_, start, end)| *start <= top && top < *end)
                .map(|(path, _, _)| path)
        };
        // A cell's content bounds include the gaps between its blocks.
        // Keep reading that column while its content spans the viewport top.
        let column = cells_at_top()
            .filter(|cell| reading_column.is_some_and(|path| path.starts_with(cell)))
            .max_by_key(|path| path.len());
        let in_column = |path: &NativeElementPath| column.is_none_or(|cell| path.starts_with(cell));
        let mut common_leaf_path: Option<&[usize]> = None;
        let leaf = self
            .elements
            .iter()
            .enumerate()
            .filter(|(index, (path, start, end))| {
                in_column(path)
                    && *start <= top
                    && top < *end
                    // Each container's descendants are recorded before it.
                    && (*index == 0 || !self.elements[*index - 1].0.starts_with(path))
            })
            .inspect(|(_, (path, _, _))| {
                if learn_column {
                    common_leaf_path = Some(match common_leaf_path {
                        Some(common) => {
                            let length =
                                common.iter().zip(path).take_while(|(a, b)| a == b).count();
                            &common[..length]
                        }
                        None => path,
                    });
                }
            })
            .min_by(|(_, (_, a_start, a_end)), (_, (_, b_start, b_end))| {
                f32::from(*a_end - *a_start).total_cmp(&f32::from(*b_end - *b_start))
            })
            .map(|(_, (path, start, _))| (path, *start, false));
        // Learn only from a resting viewport with leaves in a single column.
        // The previous column can still hold its position through a gap.
        let reading_column = common_leaf_path
            .and_then(|path| {
                cells_at_top()
                    .filter(|cell| path.starts_with(cell))
                    .max_by_key(|cell| cell.len())
            })
            .or(column);
        let edge = leaf.or_else(|| {
            // With only gaps at the top, use table reading order if there
            // is no prior column. Elsewhere use the nearest preceding edge.
            let column = column.or_else(|| cells_at_top().min());
            self.elements
                .iter()
                .filter(|(path, _, _)| column.is_none_or(|cell| path.starts_with(cell)))
                .flat_map(|(path, start, end)| [(path, *start, false), (path, *end, true)])
                .filter(|(_, y, _)| *y <= top)
                .max_by(|(_, a, a_end), (_, b, b_end)| {
                    f32::from(*a)
                        .total_cmp(&f32::from(*b))
                        .then_with(|| a_end.cmp(b_end))
                })
        });
        (edge, reading_column)
    }
}

enum BodyShift {
    Above(Pixels),
    Within(Pixels),
}

#[derive(Clone)]
pub(super) struct NativeBodyProbes {
    previous: NativeBodyPosition,
    pub body: LayoutSlot,
    pub root: LayoutSlot,
    slots: NativeSlots,
    images: ImageLayout,
    keep: bool,
    revoked: Option<RevokeScroll>,
    revoke_paragraphs: Option<ParagraphSlots>,
}

impl NativeBodyPosition {
    pub fn with_column(column: NativeReadingColumn) -> Self {
        Self {
            previous: Rc::default(),
            column,
        }
    }

    #[cfg(test)]
    pub(super) fn element_bounds(&self, path: &[usize]) -> (Pixels, Pixels) {
        let previous = self.previous.borrow();
        let (_, start, end) = previous
            .as_ref()
            .unwrap()
            .elements
            .iter()
            .find(|(candidate, _, _)| candidate.as_slice() == path)
            .unwrap();
        (*start, *end)
    }

    pub fn frame(&self, images: ImageLayout, keep: bool) -> Option<NativeBodyProbes> {
        (keep || self.previous.borrow().is_some()).then(|| NativeBodyProbes {
            previous: self.clone(),
            body: LayoutSlot::default(),
            root: LayoutSlot::default(),
            slots: Rc::default(),
            images,
            keep,
            revoked: None,
            revoke_paragraphs: None,
        })
    }

    pub fn clear(&self) {
        self.previous.borrow_mut().take();
    }
}

impl NativeBodyProbes {
    #[cfg(test)]
    pub(super) fn projected_table(&self) -> bool {
        self.slots
            .borrow()
            .tables
            .iter()
            .any(|(_, table)| table.projected.borrow().is_some())
    }

    pub fn with_revocation(mut self, revoked: Option<RevokeScroll>) -> Self {
        self.revoke_paragraphs = revoked.as_ref().map(|_| Rc::default());
        self.revoked = revoked;
        self
    }

    pub fn section(&self, first: usize) -> NativeElementProbes<'_> {
        NativeElementProbes {
            slots: &self.slots,
            revoke_paragraphs: self.revoke_paragraphs.as_ref(),
            parent: NativeElementPath::new(),
            first,
        }
    }

    fn update(
        &self,
        view: Bounds<Pixels>,
        offset: Pixels,
        keep_position: bool,
        learn_column: bool,
        window: &mut Window,
    ) -> Option<BodyShift> {
        let mut previous = self.previous.previous.borrow_mut();
        let old = previous.take();
        let body = window.layout_bounds(self.body.get()?);
        let root = window.layout_bounds(self.root.get()?);
        let body_top = body.top() - view.top();
        // An arriving native renderer is laid out as a separate root. Its
        // blocks are mounted at the body slot's origin when it paints.
        let origin = body_top - root.top();
        let mut geometry = NativeTableGeometry::default();
        self.slots.borrow().collect(origin, window, &mut geometry);
        let layout = NativeBodyLayout {
            images: self.images.clone(),
            width: view.size.width,
            body: (body_top, body.bottom() - view.top()),
            elements: geometry.elements,
            table_cells: geometry.table_cells,
        };
        let revoked = self
            .revoked
            .as_ref()
            .zip(self.revoke_paragraphs.as_ref())
            .and_then(|(revoked, paragraphs)| {
                let paragraphs = paragraphs
                    .borrow()
                    .iter()
                    .filter_map(|(key, slot)| {
                        let block = window.layout_bounds(slot.get()?);
                        Some(ReadingParagraph {
                            key: *key,
                            top: block.top() - root.top(),
                            bottom: block.bottom() - root.top(),
                        })
                    })
                    .collect();
                revoked.native(
                    view.size.width,
                    layout.body,
                    paragraphs,
                    offset,
                    keep_position,
                )
            });
        let mut reading_column = self.previous.column.0.borrow_mut();
        if keep_position
            && reading_column
                .as_ref()
                .is_some_and(|column| !layout.table_cells.iter().any(|(path, _, _)| path == column))
        {
            *reading_column = None;
        }
        let top = -offset;
        let old = old.filter(|old| old.width == layout.width);
        let image_changed = old.as_ref().is_some_and(|old| {
            old.images.1 != self.images.1
                || match (&old.images.0, &self.images.0) {
                    (Some(before), Some(after)) => !Weak::ptr_eq(before, after),
                    (None, None) => false,
                    _ => true,
                }
        });
        let anchor_layout = old.as_ref().unwrap_or(&layout);
        let (anchor, learned_column) = if image_changed || !anchor_layout.table_cells.is_empty() {
            anchor_layout.anchor(top, reading_column.as_ref(), learn_column)
        } else {
            (None, None)
        };
        let adjustment = old.as_ref().and_then(|old| {
            if !image_changed || top <= old.body.0 {
                return None;
            }
            if top >= old.body.1 {
                // Only count this body's growth. Earlier changes may also
                // have moved its top, and each body contributes once.
                return Some(BodyShift::Above(old.body.1 - old.body.0 - body.size.height));
            }
            let Some((path, y, at_end)) = anchor else {
                return Some(BodyShift::Within(old.body.0 - body_top));
            };
            let (_, start, end) = layout.elements.iter().find(|(key, _, _)| key == path)?;
            let next = if at_end { *end } else { *start };
            Some(BodyShift::Within(y - next))
        });
        if self.keep {
            if let Some(column) = learned_column {
                *reading_column = Some(column.clone());
            }
            *previous = Some(layout);
        }
        revoked.or(adjustment)
    }
}

/// Previous Web layout and the correction already applied during a raster fade.
#[derive(Clone, Default)]
pub(super) struct WebBodyPosition(Rc<RefCell<Option<WebBodyLayout>>>);

struct WebBodyLayout {
    width: Pixels,
    bounds: (Pixels, Pixels),
    raster: Rc<WebRasterGeometry>,
    active: Option<WebBodyShift>,
}

struct WebRasterGeometry {
    image: Weak<gpui::RenderImage>,
    anchors: Arc<[crate::render::webview::WebAnchor]>,
    text: Option<Arc<crate::render::webview::SnapshotText>>,
    reader_line: Option<Pixels>,
    scale: f32,
    height: Pixels,
}

struct WebBodyShift {
    from: Rc<WebRasterGeometry>,
    top: Option<Pixels>,
    distance: Pixels,
    applied: Pixels,
}

impl WebBodyShift {
    fn follow(&mut self, top: Option<Pixels>, raster: &WebRasterGeometry) {
        let Some(top) = top else {
            // The body can still be visible when the viewport starts
            // outside it. Keep its layers aligned through the fade.
            return;
        };
        if self.top.is_none_or(|before| (before - top).abs() > px(1.)) {
            self.top = Some(top);
            self.distance = self.from.distance(raster, top);
        }
    }
}

#[derive(Clone)]
pub(super) struct WebBodyProbes {
    previous: WebBodyPosition,
    pub body: LayoutSlot,
    raster: Rc<WebRasterGeometry>,
    outgoing: Option<Rc<WebRasterGeometry>>,
    replacement: bool,
    progress: f32,
    revoked: Option<RevokeScroll>,
    pub layer_offsets: Rc<Cell<[Pixels; 2]>>,
}

impl WebBodyPosition {
    pub fn frame(
        &self,
        picture: &crate::render::webview::Snapshot,
        outgoing: Option<&crate::render::webview::Snapshot>,
        card: f32,
        replacement: bool,
        progress: f32,
    ) -> WebBodyProbes {
        WebBodyProbes {
            previous: self.clone(),
            body: LayoutSlot::default(),
            raster: Rc::new(WebRasterGeometry::new(picture, card)),
            outgoing: outgoing.map(|picture| Rc::new(WebRasterGeometry::new(picture, card))),
            replacement,
            progress,
            revoked: None,
            layer_offsets: Rc::default(),
        }
    }

    pub fn clear(&self) {
        self.0.borrow_mut().take();
    }

    pub fn revoke(&self) -> Option<RevokeScroll> {
        let layout = self.0.borrow_mut().take()?;
        Some(RevokeScroll(Rc::new(RefCell::new(RevokeLayout::Web(
            layout,
        )))))
    }
}

impl WebBodyProbes {
    pub fn with_revocation(mut self, revoked: Option<RevokeScroll>) -> Self {
        self.revoked = revoked;
        self
    }

    pub fn with_reader_line(mut self, height: Option<Pixels>) -> Self {
        Rc::get_mut(&mut self.raster)
            .expect("new raster geometry")
            .reader_line = height;
        self
    }

    fn update(
        &self,
        view: Bounds<Pixels>,
        offset: Pixels,
        keep: bool,
        window: &mut Window,
    ) -> Option<BodyShift> {
        self.update_layout(
            view,
            offset,
            keep,
            self.body.get().map(|id| window.layout_bounds(id)),
        )
    }

    fn update_layout(
        &self,
        view: Bounds<Pixels>,
        offset: Pixels,
        keep: bool,
        body: Option<Bounds<Pixels>>,
    ) -> Option<BodyShift> {
        let mut previous = self.previous.0.borrow_mut();
        let old = previous.take();
        let body = body?;
        let bounds = (body.top() - view.top(), body.bottom() - view.top());
        let top = -offset;
        let mut active = None;
        let adjustment = if let Some(revoked) = &self.revoked {
            revoked.web(view.size.width, bounds, offset, keep, self)
        } else {
            old.and_then(|old| {
                let same_raster = Weak::ptr_eq(&old.raster.image, &self.raster.image);
                let resized = old.width != view.size.width
                    || (same_raster && old.raster.scale != self.raster.scale);
                let local = (top > old.bounds.0 && top < old.bounds.1).then(|| top - old.bounds.0);
                let interrupted = old
                    .active
                    .as_ref()
                    .filter(|_| (same_raster && resized) || self.replacement);
                let mut shift = if let Some(before) = interrupted {
                    let from = self.outgoing.as_ref().unwrap_or(&self.raster).clone();
                    let (painted, layer_offset) = if Weak::ptr_eq(&from.image, &before.from.image) {
                        (&before.from, before.applied)
                    } else {
                        (&old.raster, before.applied - before.distance)
                    };
                    // Rebase from the layer that actually survives the
                    // interruption, including the translation it was painted at.
                    let anchor = local
                        .filter(|_| keep)
                        .map(|y| y - layer_offset)
                        .or_else(|| before.top.map(|y| y + before.applied - layer_offset))
                        .unwrap_or_default();
                    let translation = painted.distance(&from, anchor);
                    let anchor = anchor + translation;
                    WebBodyShift {
                        distance: from.distance(&self.raster, anchor),
                        from,
                        top: Some(anchor),
                        applied: layer_offset - translation,
                    }
                } else if resized {
                    return None;
                } else if same_raster {
                    old.active?
                } else if keep && self.replacement {
                    WebBodyShift {
                        from: old.raster,
                        top: None,
                        distance: px(0.),
                        applied: px(0.),
                    }
                } else {
                    return None;
                };
                if keep {
                    // Track where the viewport is in the outgoing raster so a
                    // scroll during the fade can choose the newly visible text.
                    shift.follow(local.map(|y| y - shift.applied), &self.raster);
                }
                let applied = shift.distance * self.progress;
                // As the scroll moves, move each raster by its share of the
                // same distance. The text stays aligned during the crossfade.
                self.layer_offsets.set([applied, applied - shift.distance]);
                let delta = old.bounds.0 - bounds.0 + shift.applied - applied;
                if self.progress < 1. {
                    active = Some(WebBodyShift { applied, ..shift });
                }
                if !keep || top <= old.bounds.0 {
                    return None;
                }
                if top >= old.bounds.1 {
                    let delta = old.bounds.1 - old.bounds.0 - body.size.height;
                    return (delta != px(0.)).then_some(BodyShift::Above(delta));
                }
                (delta != px(0.)).then_some(BodyShift::Within(delta))
            })
        };
        *previous = Some(WebBodyLayout {
            width: view.size.width,
            bounds,
            raster: self.raster.clone(),
            active,
        });
        adjustment
    }
}

impl WebRasterGeometry {
    fn new(picture: &crate::render::webview::Snapshot, card: f32) -> Self {
        Self {
            image: Arc::downgrade(&picture.image),
            anchors: picture.scroll_anchors.clone(),
            text: picture.text.clone(),
            reader_line: None,
            scale: picture.display_width(card) / picture.width,
            height: px(picture.display_height(card)),
        }
    }

    fn distance(&self, next: &Self, top: Pixels) -> Pixels {
        self.raster_distance(next, top, false)
    }

    fn revocation_distance(&self, next: &Self, top: Pixels) -> Pixels {
        self.raster_distance(next, top, true)
    }

    fn raster_distance(&self, next: &Self, top: Pixels, revoking: bool) -> Pixels {
        if top >= self.height {
            // Continuation controls and fallback links sit after the raster.
            // Their position follows the raster's size, including clipping.
            return next.height - self.height;
        }
        let top = f32::from(top);
        let mut crossing = None;
        let mut edge = None;
        for (before, after) in self.anchors.iter().zip(next.anchors.iter()) {
            if before.text != after.text {
                continue;
            }
            for (line, &[start, end]) in before.lines.iter().enumerate() {
                // A line ordinal identifies the same line at this measure.
                // If the image changes wrapping, hold the source node's start.
                let same_lines = before.lines.len() == after.lines.len();
                let Some(&[next_start, next_end]) =
                    after.lines.get(if same_lines { line } else { 0 })
                else {
                    continue;
                };
                let [start, end] = [start, end].map(|y| y * self.scale);
                let [next_start, next_end] = [next_start, next_end].map(|y| y * next.scale);
                let start_delta = if same_lines {
                    next_start - start
                } else {
                    next_start - before.lines[0][0] * self.scale
                };
                if start <= top && top < end {
                    let rank = (!before.text, end - start);
                    if crossing.is_none_or(|(best, _)| rank < best) {
                        crossing = Some((rank, start_delta));
                    }
                }
                for (y, delta) in [
                    (start, start_delta),
                    (
                        end,
                        if same_lines {
                            next_end - end
                        } else {
                            start_delta
                        },
                    ),
                ] {
                    if y <= top && edge.is_none_or(|(best, _)| y >= best) {
                        edge = Some((y, delta));
                    }
                }
            }
        }
        // A cached blocked raster can arrive without a native layout.
        // Keep a text line when one crosses the top, and match shared
        // paragraph edges when the viewport is inside an image gap.
        if revoking
            && top >= 0.
            && crossing.is_none_or(|((layout_only, _), _)| layout_only)
            && let Some(distance) = paragraph_distance(
                self.paragraphs(),
                next.paragraphs(),
                px(top),
                self.height,
                next.height,
            )
        {
            return distance;
        }
        px(crossing
            .map(|(_, delta)| delta)
            .or_else(|| edge.map(|(_, delta)| delta))
            .unwrap_or_default())
    }
}

/// Carries text geometry across revocation. Web layouts keep only a weak
/// reference to the retired raster, so the image pixels can go immediately.
#[derive(Clone)]
pub(super) struct RevokeScroll(Rc<RefCell<RevokeLayout>>);

enum RevokeLayout {
    Web(WebBodyLayout),
    Native {
        width: Pixels,
        bounds: (Pixels, Pixels),
        paragraphs: Vec<ReadingParagraph>,
    },
    Shifting {
        bounds: (Pixels, Pixels),
        distance: Pixels,
        applied: Pixels,
        landed: bool,
    },
}

#[derive(Clone, Copy)]
struct ReadingParagraph {
    key: u64,
    top: Pixels,
    bottom: Pixels,
}

fn paragraph_key(text: &str) -> Option<u64> {
    let mut hash = DefaultHasher::new();
    let mut any = false;
    for character in text.chars().filter(|character| !character.is_whitespace()) {
        character.hash(&mut hash);
        any = true;
    }
    any.then(|| hash.finish())
}

fn paragraph_distance(
    before: impl Iterator<Item = ReadingParagraph>,
    after: impl IntoIterator<Item = ReadingParagraph>,
    top: Pixels,
    old_height: Pixels,
    new_height: Pixels,
) -> Option<Pixels> {
    let mut after_by_key = HashMap::<_, smallvec::SmallVec<[ReadingParagraph; 1]>>::new();
    for paragraph in after {
        after_by_key
            .entry(paragraph.key)
            .or_default()
            .push(paragraph);
    }
    let before: Vec<_> = before.collect();
    let shared = || {
        before
            .iter()
            .enumerate()
            .filter(|(_, paragraph)| after_by_key.contains_key(&paragraph.key))
    };
    let matched = |(selected, paragraph): (usize, &ReadingParagraph)| {
        let (occurrence, count) = before
            .iter()
            .enumerate()
            .filter(|(_, candidate)| candidate.key == paragraph.key)
            .fold((0, 0), |(occurrence, count), (index, _)| {
                (occurrence + usize::from(index < selected), count + 1)
            });
        let matches = after_by_key.get(&paragraph.key)?;
        if matches.len() == count {
            matches.get(occurrence)
        } else {
            // One renderer may omit an occurrence. Match the closest
            // paragraph to its estimated position in the new layout.
            let approximate =
                paragraph.top * (f32::from(new_height) / f32::from(old_height).max(1.));
            matches.iter().min_by(|a, b| {
                f32::from((a.top - approximate).abs())
                    .total_cmp(&f32::from((b.top - approximate).abs()))
            })
        }
    };
    if let Some(anchor) = shared()
        .filter(|(_, paragraph)| paragraph.top <= top && top < paragraph.bottom)
        .min_by(|(_, a), (_, b)| f32::from(b.top).total_cmp(&f32::from(a.top)))
    {
        return Some(matched(anchor)?.top - anchor.1.top);
    }

    let above = shared()
        .filter(|(_, paragraph)| paragraph.bottom <= top)
        .max_by(|(_, a), (_, b)| f32::from(a.bottom).total_cmp(&f32::from(b.bottom)))
        .and_then(|anchor| Some((anchor.1.bottom, matched(anchor)?.bottom)));
    let below = shared()
        .filter(|(_, paragraph)| paragraph.top > top)
        .min_by(|(_, a), (_, b)| f32::from(a.top).total_cmp(&f32::from(b.top)))
        .and_then(|anchor| Some((anchor.1.top, matched(anchor)?.top)));
    let destination = match (above, below) {
        (Some((start, new_start)), Some((end, new_end))) => {
            // A tall gap can shrink to nothing. Keep the same fraction
            // between its shared edges so the reader cannot overshoot them.
            let fraction = f32::from(top - start) / f32::from(end - start);
            new_start + (new_end - new_start).max(px(0.)) * fraction
        }
        (Some((old, new)), None) => top + new - old,
        // The first paragraph can move toward the body start while a layer
        // fades in. Preserve its alignment through that boundary.
        (None, Some((old, new))) => return Some(new - old),
        (None, None) => return None,
    };
    if px(0.) <= top && top < old_height {
        Some(destination.clamp(px(0.), (new_height - px(1.)).max(px(0.))) - top)
    } else {
        Some(destination - top)
    }
}

impl WebRasterGeometry {
    fn paragraphs(&self) -> impl Iterator<Item = ReadingParagraph> + '_ {
        self.text.iter().flat_map(|text| {
            text.blocks.iter().filter_map(|block| {
                let key = paragraph_key(&text.text[block.range.clone()])?;
                let [mut top, bottom] = block.vertical.map(|y| px(y * self.scale));
                if let Some(line) = self.reader_line {
                    // WebKit measures the font box. The native probe starts
                    // at the line box, which includes half the leading.
                    let font_box = px(block.first_line_height * self.scale);
                    top -= ((line - font_box) * 0.5).max(px(0.));
                }
                Some(ReadingParagraph { key, top, bottom })
            })
        })
    }
}

impl RevokeScroll {
    pub fn needs_native_layout(&self) -> bool {
        matches!(*self.0.borrow(), RevokeLayout::Web(_))
    }

    fn native(
        &self,
        width: Pixels,
        bounds: (Pixels, Pixels),
        paragraphs: Vec<ReadingParagraph>,
        offset: Pixels,
        keep: bool,
    ) -> Option<BodyShift> {
        let mut position = self.0.borrow_mut();
        // Match text across widths as well as renderers. Consume the last
        // consented layout once, so a failed snapshot cannot replay it after
        // a later resize back to its width.
        let before = std::mem::replace(
            &mut *position,
            RevokeLayout::Native {
                width,
                bounds,
                paragraphs,
            },
        );
        let RevokeLayout::Web(web) = before else {
            return None;
        };
        if !keep || -offset <= web.bounds.0 {
            return None;
        }
        let old_height = web.bounds.1 - web.bounds.0;
        let height = bounds.1 - bounds.0;
        if -offset >= web.bounds.1 {
            // A header hold uses the new positions of all the content
            // above the viewport after a resize.
            return (width == web.width).then_some(BodyShift::Above(old_height - height));
        }
        let RevokeLayout::Native { paragraphs, .. } = &*position else {
            unreachable!()
        };
        let translation = web
            .active
            .as_ref()
            .map_or(px(0.), |shift| shift.applied - shift.distance);
        let local = -offset - web.bounds.0 - translation;
        let distance = paragraph_distance(
            web.raster.paragraphs(),
            paragraphs.iter().copied(),
            local,
            old_height,
            height,
        )?;
        Some(BodyShift::Within(
            web.bounds.0 + translation - bounds.0 - distance,
        ))
    }

    fn web(
        &self,
        width: Pixels,
        bounds: (Pixels, Pixels),
        offset: Pixels,
        keep: bool,
        frame: &WebBodyProbes,
    ) -> Option<BodyShift> {
        let mut position = self.0.borrow_mut();
        let top = -offset;
        let resized = match &*position {
            RevokeLayout::Web(old) => old.width != width,
            RevokeLayout::Native { width: old, .. } => *old != width,
            RevokeLayout::Shifting { .. } => false,
        };
        let (old, distance, applied, landed) = match &*position {
            RevokeLayout::Web(old) => {
                let translation = old
                    .active
                    .as_ref()
                    .map_or(px(0.), |shift| shift.applied - shift.distance);
                let local = top - old.bounds.0 - translation;
                (
                    old.bounds,
                    old.raster.revocation_distance(&frame.raster, local) - translation,
                    px(0.),
                    None,
                )
            }
            RevokeLayout::Native {
                bounds: old,
                paragraphs,
                ..
            } => (
                *old,
                paragraph_distance(
                    paragraphs.iter().copied(),
                    frame.raster.paragraphs(),
                    top - old.0,
                    old.1 - old.0,
                    frame.raster.height,
                )
                .unwrap_or_default(),
                px(0.),
                None,
            ),
            RevokeLayout::Shifting {
                bounds,
                distance,
                applied,
                landed,
            } => (*bounds, *distance, *applied, Some(*landed)),
        };
        // An in-body anchor can land before the raster first paints, avoiding
        // independent rounding of the scroll and layer offsets. Keep the
        // first frame's choice through the fade, even if the viewport crosses
        // the body edge. An already visible layer must keep easing.
        let landed = landed.unwrap_or(keep && old.0 < top && top < old.1);
        let next = if landed {
            distance
        } else {
            distance * frame.progress
        };
        frame.layer_offsets.set([next, next - distance]);
        *position = RevokeLayout::Shifting {
            bounds,
            distance,
            applied: next,
            landed,
        };
        if !keep || top <= old.0 {
            return None;
        }
        if top >= old.1 {
            let delta = old.1 - old.0 - (bounds.1 - bounds.0);
            return (!resized && delta != px(0.)).then_some(BodyShift::Above(delta));
        }
        let delta = old.0 - bounds.0 + applied - next;
        (delta != px(0.)).then_some(BodyShift::Within(delta))
    }
}

#[derive(Clone)]
pub(super) struct BodyScrollHold {
    pub native: Vec<NativeBodyProbes>,
    pub web: Vec<WebBodyProbes>,
    pub glide_adjustment: Option<Rc<Cell<Option<Pixels>>>>,
    pub held_header: Option<Rc<Cell<Pixels>>>,
    pub keep_position: bool,
    pub column_settle: ColumnSettle,
}

#[derive(Clone, Default)]
pub(super) struct ColumnSettle(Rc<RefCell<ColumnScroll>>);

#[derive(Default)]
struct ColumnScroll {
    deadline: Option<(Pixels, Instant)>,
    wake: Option<gpui::Task<()>>,
}

impl ColumnSettle {
    pub fn settled_at(&self, offset: Pixels, now: Instant) -> bool {
        self.0
            .borrow()
            .deadline
            .is_some_and(|(painted, deadline)| painted == offset && now >= deadline)
    }

    pub fn clear(&self) {
        *self.0.borrow_mut() = ColumnScroll::default();
    }

    fn painted(&self, offset: Pixels, window: &Window, cx: &App) {
        let mut scroll = self.0.borrow_mut();
        if scroll
            .deadline
            .is_some_and(|(painted, _)| painted == offset)
        {
            return;
        }
        let executor = cx.background_executor();
        scroll.deadline = Some((offset, executor.now() + motion::QUICK));
        let timer = executor.timer(motion::QUICK);
        let entity = window.current_view();
        // Start the timer at paint. Its task only wakes the view; column
        // learning uses the deadline even if the wake has not run yet.
        scroll.wake = Some(window.spawn(cx, async move |cx| {
            timer.await;
            let _ = cx.update(|_, cx| cx.notify(entity));
        }));
    }
}

impl MessageProbes {
    pub fn new(anchor: ScrollAnchor, count: usize, glide: Option<LandingGlide>) -> Self {
        let headers: Vec<_> = if anchor.snap_headers {
            (0..count).map(|_| LayoutSlot::default()).collect()
        } else {
            Vec::new()
        };
        let selected = headers.get(anchor.index).cloned().unwrap_or_default();
        Self {
            anchor,
            glide,
            selected,
            headers,
        }
    }

    pub fn wrap(&self, index: usize, inner: AnyElement) -> AnyElement {
        let slot = self
            .headers
            .get(index)
            .or((index == self.anchor.index).then_some(&self.selected));
        match slot {
            Some(slot) => LayoutProbe {
                inner,
                slot: slot.clone(),
            }
            .into_any_element(),
            None => inner,
        }
    }

    pub fn hold(
        self,
        inner: AnyElement,
        scroll: ScrollHandle,
        bottom_padding: Pixels,
        frames: Option<SharedFrameLog>,
    ) -> LandingHold {
        LandingHold {
            inner,
            probe: self.selected,
            headers: self.headers,
            bottom_padding,
            scroll,
            y: Some(self.anchor.y),
            glide: self.glide,
            body_scroll: self.anchor.body_scroll,
            continuation: None,
            bodies: None,
            frames,
        }
    }
}

/// Apply the offset before the scroll div prepaints its children. GPUI's
/// `scroll_to_top_of_item` uses the previous frame's viewport bounds, which
/// can put the message in the wrong place for a frame if the header moves.
pub(super) struct LandingHold {
    pub inner: AnyElement,
    /// The layout of the reader's message, from [`LayoutProbe`].
    pub probe: LayoutSlot,
    headers: Vec<LayoutSlot>,
    bottom_padding: Pixels,
    pub scroll: ScrollHandle,
    /// Relative viewport position to hold. None reveals a focused chip
    /// with the smallest scroll that brings its bounds into view.
    pub y: Option<Pixels>,
    pub glide: Option<LandingGlide>,
    body_scroll: Option<(Pixels, f32)>,
    continuation: Option<Continuation>,
    pub bodies: Option<BodyScrollHold>,
    /// `FELL_FRAME_LOG`: each offset set here is a `landing` note.
    pub frames: Option<SharedFrameLog>,
}

/// Interpolate toward a destination measured from each frame's fresh layout.
#[derive(Clone, Copy)]
pub(super) struct LandingGlide {
    pub from: Pixels,
    pub progress: f32,
}

impl LandingHold {
    pub fn continue_body(
        inner: AnyElement,
        scroll: ScrollHandle,
        continuation: Continuation,
        frames: Option<SharedFrameLog>,
    ) -> Self {
        let mut landing = Self::reveal(inner, scroll, continuation.body.clone(), frames);
        landing.continuation = Some(continuation);
        landing
    }

    pub fn reveal(
        inner: AnyElement,
        scroll: ScrollHandle,
        probe: LayoutSlot,
        frames: Option<SharedFrameLog>,
    ) -> Self {
        Self {
            inner,
            probe,
            headers: Vec::new(),
            bottom_padding: px(0.),
            scroll,
            y: None,
            glide: None,
            body_scroll: None,
            continuation: None,
            bodies: None,
            frames,
        }
    }
}

impl gpui::Element for LandingHold {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.inner.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let before = self.scroll.offset();
        let offset = clamped_offset(&self.scroll);
        let mut above = None;
        let mut within = None;
        let mut settle_columns = None;
        if let Some(bodies) = &self.bodies {
            let keep = bodies.keep_position && self.continuation.is_none();
            let has_grid_cells = bodies
                .native
                .iter()
                .any(|body| body.slots.borrow().has_cells());
            if has_grid_cells {
                settle_columns = Some(&bodies.column_settle);
            } else {
                bodies.column_settle.clear();
            }
            let learn_column = keep
                && has_grid_cells
                && bodies
                    .column_settle
                    .settled_at(offset, cx.background_executor().now());
            let mut add = |adjustment| match adjustment {
                Some(BodyShift::Within(delta)) => within = Some(delta),
                Some(BodyShift::Above(delta)) => {
                    above = Some(above.unwrap_or(px(0.)) + delta);
                }
                None => {}
            };
            for body in &bodies.native {
                let adjustment = body.update(bounds, offset, keep, learn_column, window);
                if keep {
                    add(adjustment);
                }
            }
            for body in &bodies.web {
                add(body.update(bounds, offset, keep, window));
            }
        }
        // A block inside the viewport already accounts for everything
        // that moved above it.
        let body_adjustment = within.or(above);
        if let Some(adjustment) = body_adjustment {
            self.scroll
                .set_offset(gpui::point(before.x, offset + adjustment));
        } else if let Some(item) = self.probe.get() {
            // Both bounds come from this frame before the scroll offset.
            // The scroll div clamps the result against its new content height.
            let item = window.layout_bounds(item);
            let mut offset = before;
            offset.y = match (&self.continuation, self.y) {
                (Some(continuation), _) => {
                    let headings = continuation.headings.borrow();
                    // During the fade the native layer is laid out as a
                    // separate root, then painted at the body slot's origin.
                    let native = continuation
                        .native_body
                        .get()
                        .map_or(item, |id| window.layout_bounds(id));
                    continuation_landing(
                        bounds,
                        item,
                        native,
                        continuation.fraction,
                        headings.iter().filter_map(|heading| {
                            Some((
                                window.layout_bounds(heading.slot.get()?).top(),
                                heading.matched,
                            ))
                        }),
                    )
                }
                (_, Some(y)) => {
                    let headers: smallvec::SmallVec<[_; 16]> = self
                        .headers
                        .iter()
                        .filter_map(|probe| Some(window.layout_bounds(probe.get()?)))
                        .collect();
                    let target = offset_to_header(bounds, item, y, &headers, self.bottom_padding);
                    let target = self.body_scroll.map_or(target, |(from, progress)| {
                        offset_for_body_growth(bounds, item, target, from, progress)
                    });
                    self.glide.map_or(target, |glide| {
                        let moving =
                            motion::lerp(f32::from(glide.from), f32::from(target), glide.progress);
                        px(motion::snap(moving, window.scale_factor()))
                    })
                }
                _ => offset_to_reveal(bounds, item, before.y),
            };
            self.scroll.set_offset(offset);
        }
        self.inner.prepaint(window, cx);
        if let Some(settle) = settle_columns {
            settle.painted(self.scroll.offset().y, window, cx);
        }
        if body_adjustment.is_some()
            && let Some(bodies) = &self.bodies
        {
            let applied = self.scroll.offset().y;
            if let Some(adjustment) = &bodies.glide_adjustment {
                adjustment.set(Some(applied - offset));
            }
            if let Some(position) = &bodies.held_header
                && let Some(header) = self.probe.get()
            {
                // Growth above the held header may have moved its layout
                // by the same amount as the scroll offset.
                position.set(window.layout_bounds(header).top() - bounds.top() + applied);
            }
        }
        // What the scroll area drew at, once clamped, if it moved.
        let after = f32::from(self.scroll.offset().y);
        if (after - f32::from(before.y)).abs() > 0.5
            && let Some(log) = &self.frames
        {
            log.borrow_mut().note("landing", after);
        }
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner.paint(window, cx);
    }
}

/// Records the layout of the element it wraps, for [`LandingHold`].
pub(super) struct LayoutProbe {
    pub inner: AnyElement,
    pub slot: LayoutSlot,
}

impl gpui::Element for LayoutProbe {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<gpui::ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let id = self.inner.request_layout(window, cx);
        self.slot.set(Some(id));
        (id, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner.prepaint(window, cx);
    }

    fn paint(
        &mut self,
        _: Option<&gpui::GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.inner.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn a_projected_capture_uses_the_destination_without_moving_the_reader() {
        use gpui::{div, prelude::*};

        struct Cards(ScrollHandle);
        impl gpui::Render for Cards {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                div()
                    .id("cards")
                    .size(px(100.))
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(&self.0)
                    .child(div().h(px(10.)).flex_shrink_0())
                    .children((0..3).map(|_| div().h(px(80.)).flex_shrink_0()))
            }
        }
        let scroll = ScrollHandle::new();
        let mut app = gpui::TestAppContext::single();
        let window: gpui::AnyWindowHandle = app.add_window(|_, _| Cards(scroll.clone())).into();
        window
            .update(&mut app, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        let destination = scroll.bounds().top() - scroll.bounds_for_item(2).unwrap().top() - px(4.);
        assert_eq!(ScrollAnchor::capture(&scroll, 1).unwrap().index, 0);
        assert!(ScrollAnchor::capture_message_at(&scroll, 0, 1, destination).is_none());
        let projected = ScrollAnchor::capture_at(&scroll, 1, destination).unwrap();
        assert_eq!((projected.index, projected.y), (1, px(-4.)));
        assert_eq!(scroll.offset().y, px(0.));
    }

    fn web_raster(line: f32) -> crate::render::webview::Snapshot {
        use crate::render::webview::{Snapshot, WebAnchor};
        Snapshot {
            image: Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                image::Frame::new(image::RgbaImage::new(1, 1))
            ])),
            width: 600.,
            height: 1500.,
            css_width: 600.,
            wide: false,
            clipped: false,
            document_height: 1500.,
            resume_heading: None,
            last_row_color: None,
            links: Arc::default(),
            text: None,
            fallback_links: Arc::default(),
            remote_rasters: Arc::default(),
            scroll_anchors: Arc::new([
                WebAnchor {
                    text: true,
                    lines: vec![[20., 40.]],
                },
                WebAnchor {
                    text: true,
                    lines: vec![[line, line + 20.]],
                },
            ]),
        }
    }

    #[test]
    fn revoking_reanchors_the_paragraph_across_native_and_blocked_web() {
        use crate::render::webview::SnapshotText;

        let make_raster = |y| {
            let mut image = web_raster(y);
            image.text = Some(Arc::new(SnapshotText::fixture(&format!(
                r#"[{{"quote":0,"list":0,"line":false,"cell":null,"marker":null,"runs":[{{"before":"","text":"Waypoint 023.","rects":[[20,{y},200,20]],"rtl":false}}]}}]"#,
            ))));
            image
        };
        let view = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(600.)));
        let body = Bounds::new(point(px(0.), px(200.)), size(px(600.), px(1500.)));
        let position = WebBodyPosition::default();
        let before = make_raster(495.);
        let blocked = make_raster(305.);
        let offset = px(-700.);
        position
            .frame(&before, None, 600., false, 1.)
            .update_layout(view, offset, true, Some(body));
        let revoked = position.revoke().unwrap();
        let adjustment = revoked.native(
            px(600.),
            (px(200.), px(1450.)),
            vec![ReadingParagraph {
                key: paragraph_key("Waypoint 023.").unwrap(),
                top: px(310.),
                bottom: px(330.),
            }],
            offset,
            true,
        );
        assert!(matches!(adjustment, Some(BodyShift::Within(delta)) if delta == px(185.)));
        let offset = offset + px(185.);
        let outgoing = body;
        let half = position
            .frame(&blocked, None, 600., false, 0.5)
            .with_revocation(Some(revoked.clone()));
        let adjustment = half.update_layout(view, offset, true, Some(outgoing));
        assert!(matches!(adjustment, Some(BodyShift::Within(delta)) if delta == px(5.)));
        assert_eq!(half.layer_offsets.get(), [px(-5.), px(0.)]);
        let final_frame = position
            .frame(&blocked, None, 600., false, 1.)
            .with_revocation(Some(revoked));
        assert!(
            final_frame
                .update_layout(view, offset + px(5.), true, Some(outgoing))
                .is_none()
        );

        position
            .frame(&before, None, 600., false, 1.)
            .update_layout(view, px(-700.), true, Some(body));
        let revoked = position.revoke().unwrap();
        assert!(
            revoked
                .native(
                    px(600.),
                    (px(200.), px(1450.)),
                    vec![ReadingParagraph {
                        key: paragraph_key("Waypoint 023.").unwrap(),
                        top: px(310.),
                        bottom: px(330.),
                    }],
                    px(0.),
                    true,
                )
                .is_none()
        );
        let near_top = position
            .frame(&blocked, None, 600., false, 0.5)
            .with_revocation(Some(revoked.clone()));
        assert!(
            near_top
                .update_layout(view, px(0.), true, Some(body))
                .is_none()
        );
        assert_eq!(near_top.layer_offsets.get(), [px(-2.5), px(2.5)]);

        position
            .frame(&before, None, 600., false, 1.)
            .update_layout(view, px(-700.), true, Some(body));
        let revoked = position.revoke().unwrap();
        let cached = position
            .frame(&blocked, None, 600., false, 1.)
            .with_revocation(Some(revoked));
        let resized = Bounds::new(view.origin, size(px(620.), view.size.height));
        assert!(matches!(
            cached.update_layout(resized, px(-700.), true, Some(body)),
            Some(BodyShift::Within(delta)) if delta == px(190.)
        ));
    }

    #[test]
    fn revoke_fade_keeps_its_motion_when_the_viewport_crosses_the_body_top() {
        let view = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(600.)));
        let body = Bounds::new(point(px(0.), px(400.)), size(px(600.), px(1500.)));
        let before = web_raster(495.);
        let blocked = web_raster(305.);

        for starts_inside in [false, true] {
            let position = WebBodyPosition::default();
            let mut offset = if starts_inside { px(-405.) } else { px(-395.) };
            position
                .frame(&before, None, 600., false, 1.)
                .update_layout(view, offset, true, Some(body));
            let revoked = position.revoke().unwrap();
            let key = paragraph_key("First paragraph").unwrap();
            // Leave the two layouts with a substantial difference above the
            // first text, as with a blocked header image.
            let mut blocked = blocked.clone();
            blocked.text = Some(Arc::new(crate::render::webview::SnapshotText::fixture(
                r#"[{"quote":0,"list":0,"line":false,"cell":null,"marker":null,"runs":[{"before":"","text":"First paragraph","rects":[[20,10,200,20]],"rtl":false}]}]"#,
            )));
            revoked.native(
                px(600.),
                (px(400.), px(1900.)),
                vec![ReadingParagraph {
                    key,
                    top: px(310.),
                    bottom: px(330.),
                }],
                offset,
                true,
            );
            let mut paint = |progress: f32, scroll: Pixels| {
                offset += scroll;
                let frame = position
                    .frame(&blocked, None, 600., false, progress)
                    .with_revocation(Some(revoked.clone()));
                if let Some(BodyShift::Within(delta)) =
                    frame.update_layout(view, offset, true, Some(body))
                {
                    offset += delta;
                }
                (offset, frame.layer_offsets.get())
            };
            if starts_inside {
                // The correction itself puts the viewport above the body.
                let first = paint(0.2, px(0.));
                assert_eq!(first, (px(-105.), [px(-300.), px(0.)]));
                assert_eq!(paint(0.25, px(0.)), first);
                assert_eq!(paint(1., px(0.)), first);
            } else {
                assert_eq!(paint(0.2, px(0.)), (px(-395.), [px(-60.), px(240.)]));
                assert_eq!(paint(0.25, px(-20.)), (px(-400.), [px(-75.), px(225.)]));
                assert_eq!(paint(1., px(0.)), (px(-400.), [px(-300.), px(0.)]));
            }
        }
    }

    #[test]
    fn revoke_paragraph_matching_keeps_the_second_repeated_paragraph() {
        let key = paragraph_key("Thanks").unwrap();
        let paragraph = |top| ReadingParagraph {
            key,
            top: px(top),
            bottom: px(top + 20.),
        };
        let before = [paragraph(500.), paragraph(3000.)];
        let after = [paragraph(500.), paragraph(3000.)];
        assert_eq!(
            paragraph_distance(
                before.into_iter(),
                after.into_iter(),
                px(3005.),
                px(6000.),
                px(3020.)
            ),
            Some(px(0.))
        );
        assert_eq!(
            paragraph_distance(
                before.into_iter(),
                after.into_iter().take(1),
                px(3005.),
                px(6000.),
                px(3020.)
            ),
            Some(px(-2500.))
        );
    }

    #[test]
    fn revocation_maps_a_shrinking_gap_between_shared_text_edges() {
        let paragraph = |text, top, bottom| ReadingParagraph {
            key: paragraph_key(text).unwrap(),
            top: px(top),
            bottom: px(bottom),
        };
        let before = [
            paragraph("Above", 30., 80.),
            paragraph("Web only", 470., 520.),
            paragraph("Below", 900., 950.),
        ];
        let after = [
            paragraph("Above", 40., 110.),
            paragraph("Below", 420., 470.),
        ];
        let destination = |top| {
            let top = px(top);
            paragraph_distance(before.into_iter(), after, top, px(1000.), px(500.))
                .map(|distance| top + distance)
        };
        // Unmatched text can cross the old viewport. The position still
        // follows the shared edges before and after the disappearing gap.
        assert_eq!(destination(285.), Some(px(187.5)));
        assert_eq!(destination(490.), Some(px(265.)));
        assert_eq!(destination(695.), Some(px(342.5)));
        assert_eq!(
            paragraph_distance(
                before.into_iter(),
                [after[0]],
                px(900.),
                px(1000.),
                px(500.)
            ),
            Some(px(-401.))
        );
    }

    #[test]
    fn a_cached_blocked_raster_also_maps_the_image_gap_between_shared_edges() {
        use crate::render::webview::SnapshotText;

        let raster = |above, below| {
            let mut raster = web_raster(below);
            raster.text = Some(Arc::new(SnapshotText::fixture(&format!(
                r#"[{{"quote":0,"list":0,"line":false,"cell":null,"marker":null,"runs":[{{"before":"","text":"Above","rects":[[20,{above},200,20]],"rtl":false}}]}},
                    {{"quote":0,"list":0,"line":false,"cell":null,"marker":null,"runs":[{{"before":"","text":"Below","rects":[[20,{below},200,20]],"rtl":false}}]}}]"#
            ))));
            raster
        };
        let before = raster(80., 900.);
        let blocked = raster(100., 400.);
        let view = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(600.)));
        let body = Bounds::new(point(px(0.), px(200.)), size(px(600.), px(1500.)));
        let position = WebBodyPosition::default();
        let offset = px(-700.);
        position
            .frame(&before, None, 600., false, 1.)
            .update_layout(view, offset, true, Some(body));
        let cached = position
            .frame(&blocked, None, 600., false, 1.)
            .with_revocation(position.revoke());
        assert!(matches!(
            cached.update_layout(view, offset, true, Some(body)),
            Some(BodyShift::Within(delta)) if delta == px(240.)
        ));
    }

    #[test]
    fn revoke_uses_the_consented_layout_once_even_after_a_resize() {
        let view = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(600.)));
        let body = Bounds::new(point(px(0.), px(200.)), size(px(600.), px(1500.)));
        let mut before = web_raster(495.);
        before.text = Some(Arc::new(crate::render::webview::SnapshotText::fixture(
            r#"[{"quote":0,"list":0,"line":false,"cell":null,"marker":null,"runs":[{"before":"","text":"Waypoint","rects":[[20,495,200,20]],"rtl":false}]}]"#,
        )));
        let position = WebBodyPosition::default();
        let offset = px(-700.);
        position
            .frame(&before, None, 600., false, 1.)
            .update_layout(view, offset, true, Some(body));
        let revoked = position.revoke().unwrap();
        let native = |width, offset| {
            revoked.native(
                px(width),
                (px(200.), px(1450.)),
                vec![ReadingParagraph {
                    key: paragraph_key("Waypoint").unwrap(),
                    top: px(310.),
                    bottom: px(330.),
                }],
                offset,
                true,
            )
        };
        assert!(revoked.needs_native_layout());
        assert!(matches!(
            native(580., offset),
            Some(BodyShift::Within(delta)) if delta == px(185.)
        ));
        assert!(!revoked.needs_native_layout());
        assert!(native(600., offset + px(185.)).is_none());
    }

    #[test]
    fn a_second_web_raster_keeps_the_held_line_through_the_fade() {
        check_interrupted_web_fade(false, false);
        check_interrupted_web_fade(false, true);
    }

    #[test]
    fn a_web_fade_keeps_the_held_line_through_a_width_change() {
        check_interrupted_web_fade(true, false);
    }

    #[test]
    fn an_image_replacement_at_a_different_raster_scale_holds_the_line() {
        let blocked = web_raster(310.);
        let mut allowed = web_raster(495.);
        // Fitting a tall, consented snapshot can shrink its pixel width
        // even though the card still uses the same display width.
        allowed.width = 540.;
        let position = WebBodyPosition::default();
        let view = Bounds::new(point(px(0.), px(0.)), size(px(600.), px(600.)));
        let body = Bounds::new(point(px(0.), px(200.)), size(px(600.), px(1500.)));
        let offset = px(-515.);
        position
            .frame(&blocked, None, 600., false, 1.)
            .update_layout(view, offset, true, Some(body));
        let probes = position.frame(&allowed, Some(&blocked), 600., true, 0.5);
        let adjustment = probes.update_layout(view, offset, true, Some(body));
        let delta = match adjustment {
            Some(BodyShift::Within(delta)) => delta,
            _ => px(0.),
        };
        let y = body.top() + offset + delta + px(550.) + probes.layer_offsets.get()[1];
        assert!((y - px(-5.)).abs() <= px(1.), "incoming line y={y:?}");
    }

    fn check_interrupted_web_fade(resize: bool, retain_original: bool) {
        use crate::render::webview::Snapshot;

        let original = web_raster(310.);
        let first = web_raster(550.);
        let second = web_raster(700.);
        let position = WebBodyPosition::default();
        let mut offset = px(-515.);
        let mut check = |frame,
                         picture: &Snapshot,
                         outgoing: Option<&Snapshot>,
                         card,
                         replacement,
                         progress| {
            let view = Bounds::new(point(px(0.), px(0.)), size(px(card), px(600.)));
            let body = Bounds::new(point(px(0.), px(200.)), size(px(card), px(1500.)));
            let probes = position.frame(picture, outgoing, card, replacement, progress);
            if let Some(BodyShift::Within(delta)) =
                probes.update_layout(view, offset, true, Some(body))
            {
                offset += delta;
            }
            let [outgoing_offset, incoming_offset] = probes.layer_offsets.get();
            let see_line = |line, shift| body.top() + offset + px(line) + shift;
            let line = |raster: &Snapshot| raster.scroll_anchors[1].lines[0][0];
            let y = see_line(line(picture), incoming_offset);
            assert!(
                (y - px(-5.)).abs() <= px(1.),
                "frame {frame} incoming line y={y:?}"
            );
            if let Some(outgoing) = outgoing {
                let y = see_line(line(outgoing), outgoing_offset);
                assert!(
                    (y - px(-5.)).abs() <= px(1.),
                    "frame {frame} outgoing line y={y:?}"
                );
            }
        };
        check(0, &original, None, 600., false, 1.);
        check(1, &first, Some(&original), 600., true, 0.5);
        if resize {
            check(2, &first, Some(&original), 480., false, 0.75);
            check(3, &first, None, 480., false, 1.);
        } else {
            let outgoing = if retain_original { &original } else { &first };
            check(2, &second, Some(outgoing), 600., true, 0.25);
            check(3, &second, Some(outgoing), 600., false, 0.75);
            check(4, &second, None, 600., false, 1.);
        }
    }

    #[test]
    fn web_paragraph_origin_accounts_for_reader_line_leading() {
        for (font_height, expected) in [(18, 28.), (24, 30.)] {
            let text = crate::render::webview::SnapshotText::fixture(&format!(
                r#"[{{"quote":0,"list":0,"line":false,"runs":[{{"before":"","text":"Waypoint","rects":[[5,30,60,{font_height}]],"rtl":false}}]}}]"#
            ));
            let raster = WebRasterGeometry {
                image: Weak::new(),
                anchors: Arc::new([]),
                text: Some(Arc::new(text)),
                reader_line: Some(px(22.)),
                scale: 1.,
                height: px(300.),
            };
            assert_eq!(raster.paragraphs().next().unwrap().top, px(expected));
        }
    }

    #[test]
    fn content_after_a_clipped_raster_follows_its_height() {
        let raster = |height, line| WebRasterGeometry {
            image: Weak::new(),
            anchors: Arc::new([crate::render::webview::WebAnchor {
                text: true,
                lines: vec![[line, line + 20.]],
            }]),
            text: None,
            reader_line: None,
            scale: 1.,
            height: px(height),
        };
        let before = raster(600., 310.);
        let after = raster(600., 550.);
        assert_eq!(before.distance(&after, px(320.)), px(240.));
        assert_eq!(before.distance(&after, px(610.)), px(0.));
    }

    #[test]
    fn a_scroll_during_a_web_fade_uses_the_new_line() {
        let raster = |height, line| WebRasterGeometry {
            image: Weak::new(),
            anchors: Arc::new([crate::render::webview::WebAnchor {
                text: true,
                lines: vec![[20., 40.], [line, line + 20.]],
            }]),
            text: None,
            reader_line: None,
            scale: 1.,
            height: px(height),
        };
        let mut shift = WebBodyShift {
            from: Rc::new(raster(600., 310.)),
            top: None,
            distance: px(0.),
            applied: px(0.),
        };
        let fresh = raster(840., 550.);
        for (top, distance) in [
            (Some(px(315.)), px(240.)),
            (None, px(240.)),
            (Some(px(25.)), px(0.)),
            (None, px(0.)),
            (Some(px(315.)), px(240.)),
        ] {
            shift.follow(top, &fresh);
            assert_eq!(shift.distance, distance);
        }
    }
    fn vertical_bounds(y: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(y)), size(px(100.), px(height)))
    }

    #[test]
    fn continuation_chooses_the_first_nearby_section() {
        let view = vertical_bounds(100., 600.);
        let body = vertical_bounds(250., 12_000.);
        for native in [body, vertical_bounds(0., 12_000.)] {
            let headings = [5_850., 6_450., 6_080.]
                .into_iter()
                .map(|y| (native.top() + px(y), false));
            let offset = continuation_landing(view, body, native, 0.5, headings);
            assert_eq!(body.top() + px(6_080.) + offset, view.top() + px(8.));
        }
    }

    #[test]
    fn continuation_reuses_the_heading_from_the_web_clip() {
        let view = vertical_bounds(100., 600.);
        let body = vertical_bounds(250., 12_000.);
        let headings = [(5_750., true), (6_050., false), (8_000., true)]
            .into_iter()
            .map(|(y, exact)| (body.top() + px(y), exact));
        let landing = continuation_landing(view, body, body, 0.5, headings);
        assert_eq!(body.top() + px(5_750.) + landing, view.top() + px(8.));
    }

    #[test]
    fn continuation_uses_the_mapped_position_when_headings_are_far_away() {
        let view = vertical_bounds(100., 600.);
        let body = vertical_bounds(250., 12_000.);
        for headings in [vec![px(0.)], vec![px(0.), px(6_601.)]] {
            let offset = continuation_landing(
                view,
                body,
                body,
                0.5,
                headings.into_iter().map(|y| (body.top() + y, false)),
            );
            assert_eq!(body.top() + px(5_976.) + offset, view.top() + px(8.));
        }
    }

    #[test]
    fn continuation_ignores_distant_copies_of_a_repeated_heading() {
        let view = vertical_bounds(100., 600.);
        let body = vertical_bounds(250., 12_000.);
        let headings = [(5_450., true), (6_072., false), (8_000., true)];
        for (headings, expected) in [
            (&headings[..], 6_072.),
            (&[headings[0], headings[2]][..], 5_976.),
        ] {
            let offset = continuation_landing(
                view,
                body,
                body,
                0.5,
                headings
                    .iter()
                    .map(|&(y, matched)| (body.top() + px(y), matched)),
            );
            assert_eq!(body.top() + px(expected) + offset, view.top() + px(8.));
        }
    }

    #[test]
    fn continuation_gives_a_unique_heading_room_for_uneven_reflow() {
        let view = vertical_bounds(100., 400.);
        let body = vertical_bounds(250., 12_000.);
        let headings = [(5_300., true), (6_072., false)];
        let offset = continuation_landing(
            view,
            body,
            body,
            0.5,
            headings
                .into_iter()
                .map(|(y, matched)| (body.top() + px(y), matched)),
        );
        assert_eq!(body.top() + px(5_300.) + offset, view.top() + px(8.));
    }

    #[test]
    fn continuation_aligns_below_the_subject_at_its_laid_out_height() {
        let body = vertical_bounds(250., 12_000.);
        for subject in [vertical_bounds(30., 68.), vertical_bounds(30., 104.)] {
            let view = vertical_bounds(f32::from(subject.bottom()), 600.);
            let offset = continuation_landing(
                view,
                body,
                body,
                0.5,
                [(body.top() + px(5_980.), false)].into_iter(),
            );
            assert_eq!(body.top() + px(5_980.) + offset, subject.bottom() + px(8.));
        }
    }

    #[test]
    fn a_short_conversation_follows_later_batches_until_the_reader_takes_over() {
        let mut reveal = Reveal::Waiting;
        reveal.body_changed(false);
        assert!(!reveal.pending());
        reveal.body_changed(true);
        assert_eq!(reveal, Reveal::Following(RevealPhase::Laying));
        reveal = Reveal::Following(RevealPhase::Ready);
        reveal.cancel_pending();
        assert!(!reveal.pending(), "input can cancel the current reveal");

        // The previous batch now overflows. Passive follow resumes when
        // another body comes, even after the previous reveal settled.
        reveal.body_changed(false);
        assert_eq!(reveal, Reveal::Following(RevealPhase::Laying));

        let reading = Reveal::Reading { selected: true };
        reveal = reading;
        reveal.cancel_pending();
        reveal.body_changed(true);
        assert_eq!(reveal, reading, "input persists across body batches");
    }

    #[test]
    fn repeated_body_growth_holds_a_partly_visible_message() {
        let old_view = vertical_bounds(50., 300.);
        let message = vertical_bounds(200., 180.);
        let y = visible_top(old_view, px(-170.), message).unwrap();
        assert_eq!(y, px(-20.));

        // Two batches grow earlier messages. The second frame also moves the
        // viewport down as the subject wraps.
        let view = vertical_bounds(75., 275.);
        let first_batch = vertical_bounds(340., 180.);
        let second_batch = vertical_bounds(575., 180.);
        let offset = offset_to_hold(old_view, first_batch, y);
        assert_eq!(offset, px(-310.));
        let next_y = visible_top(old_view, offset, first_batch).unwrap();
        let offset = offset_to_hold(view, second_batch, next_y);
        assert_eq!(offset, px(-520.));
        assert_eq!(visible_top(view, offset, second_batch), Some(y));
    }

    #[test]
    fn a_header_follows_its_eased_path_as_cards_above_it_grow() {
        let view = vertical_bounds(50., 450.);
        let from_y = px(180.);
        let mut previous_y = from_y;
        for frame in 0..=120 {
            let ease = crate::motion::ease_out_quad(frame as f32 / 120.);
            let item = vertical_bounds(370. + 800. * ease, 100. + 600. * ease);
            let target = offset_to_hold(view, item, px(0.));
            let offset = offset_for_body_growth(view, item, target, view.top() + from_y, ease);
            let y = visible_top(view, offset, item).unwrap();
            assert!(y <= previous_y, "frame {frame}: {y:?} > {previous_y:?}");
            assert!((f32::from(y) - 180. * (1. - ease)).abs() < 0.001);
            previous_y = y;
        }
    }

    #[test]
    fn a_reserving_note_band_and_body_growth_share_the_header_landing() {
        let from_y = px(230.);
        for frame in 0..=120 {
            let ease = motion::ease_out_quad(frame as f32 / 120.);
            let band = 48. * ease;
            let view = vertical_bounds(50. + band, 450. - band);
            let growth = 800. * ease;
            let original = vertical_bounds(370. + band, 100.);
            let grown = vertical_bounds(370. + band + growth, 100.);
            let offset = |item| {
                let target = offset_to_hold(view, item, px(0.));
                offset_for_body_growth(view, item, target, from_y, ease)
            };
            assert!((f32::from(offset(original) - offset(grown)) - growth).abs() < 0.001);

            let header_y = grown.top() + offset(grown);
            let eased_y = from_y + (view.top() - from_y) * ease;
            assert!((f32::from(header_y - eased_y)).abs() < 0.001);
        }
    }

    #[test]
    fn only_messages_with_area_inside_the_view_can_be_anchors() {
        let view = vertical_bounds(50., 300.);
        let offset = px(-80.);
        assert_eq!(visible_top(view, offset, vertical_bounds(50., 80.)), None);
        assert_eq!(
            visible_top(view, offset, vertical_bounds(130., 80.)),
            Some(px(0.))
        );
        assert_eq!(visible_top(view, offset, vertical_bounds(430., 40.)), None);
    }

    #[test]
    fn a_message_at_the_scroll_top_stays_there() {
        let view = vertical_bounds(50., 300.);
        let first = vertical_bounds(50., 200.);
        assert_eq!(offset_to_hold(view, first, px(0.)), px(0.));
        assert_eq!(offset_to_hold(view, first, px(20.)), px(0.));
    }

    #[test]
    fn a_navigation_landing_uses_fresh_bounds_after_the_glide() {
        let mut landing = ReaderLanding::default();
        landing.hold(Some("last"));
        let target = ScrollAnchor {
            index: 2,
            y: px(0.),
            snap_headers: false,
            body_scroll: None,
        };
        assert!(landing.anchor(Some("last"), target, true).is_none());
        let anchor = landing.anchor(Some("last"), target, false).unwrap();
        let view = vertical_bounds(50., 300.);
        let item = vertical_bounds(850., 400.);
        let offset = offset_to_hold(view, item, anchor.y);
        assert_eq!(anchor.index, 2);
        assert_eq!(visible_top(view, offset, item), Some(px(0.)));
        assert!(landing.anchor(Some("other"), target, false).is_none());
    }

    #[test]
    fn header_landing_keeps_the_newest_visible_when_only_a_long_body_precedes_it() {
        let view = vertical_bounds(50., 300.);
        let oldest = vertical_bounds(50., 380.);
        let newest = vertical_bounds(438., 60.);
        assert_eq!(
            offset_to_header(view, newest, px(0.), &[oldest, newest], px(28.)),
            px(-176.),
        );
    }

    #[test]
    fn header_landing_uses_the_limit_when_an_earlier_header_cuts_off_newest_mail() {
        let view = vertical_bounds(0., 300.);
        let cards = [
            vertical_bounds(0., 60.),
            vertical_bounds(68., 280.),
            vertical_bounds(356., 40.),
        ];
        assert_eq!(
            offset_to_header(view, cards[2], px(0.), &cards, px(28.)),
            px(-124.),
        );
    }

    #[test]
    fn revealing_a_chip_scrolls_only_when_it_needs_room() {
        let view = vertical_bounds(50., 300.);
        let visible = vertical_bounds(200., 32.);
        let below = vertical_bounds(420., 32.);
        let above = vertical_bounds(100., 32.);
        assert_eq!(offset_to_reveal(view, visible, px(-60.)), px(-60.));
        assert_eq!(offset_to_reveal(view, below, px(-60.)), px(-110.));
        assert_eq!(offset_to_reveal(view, above, px(-60.)), px(-42.));
    }

    #[test]
    fn native_image_growth_keeps_group_padding_and_gaps_anchored() {
        use gpui::{
            InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, div, point,
        };

        struct Reader {
            scroll: ScrollHandle,
            position: NativeBodyPosition,
            progress: f32,
        }

        impl gpui::Render for Reader {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let probes = self.position.frame((None, self.progress), true).unwrap();
                let blocks = probes.section(0);
                let children = blocks.child(0);
                // The image starts out with no laid-out height. The group
                // has padding before it and a gap between later paragraphs.
                let group = div()
                    .flex()
                    .flex_col()
                    .pt(px(56.))
                    .gap(px(8.))
                    .child(children.element(
                        0,
                        None,
                        div().h(px(160. * self.progress)).into_any_element(),
                    ))
                    .child(
                        children.element(
                            1,
                            None,
                            div()
                                .h(px(40.))
                                .child("Paragraph above the gap")
                                .into_any_element(),
                        ),
                    )
                    .child(
                        children.element(
                            2,
                            None,
                            div()
                                .h(px(300.))
                                .child("Paragraph below the gap")
                                .into_any_element(),
                        ),
                    );
                let native = LayoutProbe {
                    inner: blocks.element(0, None, group.into_any_element()),
                    slot: probes.root.clone(),
                };
                let body = LayoutProbe {
                    inner: native.into_any_element(),
                    slot: probes.body.clone(),
                };
                let content = div()
                    .id("native-image-below-gap")
                    .w(px(300.))
                    .h(px(200.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(body)
                    .into_any_element();
                let mut hold =
                    LandingHold::reveal(content, self.scroll.clone(), LayoutSlot::default(), None);
                hold.bodies = Some(BodyScrollHold {
                    native: vec![probes],
                    web: Vec::new(),
                    glide_adjustment: None,
                    held_header: None,
                    keep_position: true,
                    column_settle: ColumnSettle::default(),
                });
                hold
            }
        }

        for (y, growth_above) in [(-32., false), (-108., true)] {
            let mut app = gpui::TestAppContext::single();
            let scroll = ScrollHandle::new();
            let (reader, cx) = app.add_window_view(|_, _| Reader {
                scroll: scroll.clone(),
                position: NativeBodyPosition::default(),
                progress: 0.,
            });
            cx.run_until_parked();
            let before = scroll.bounds_for_item(0).unwrap().size.height;
            scroll.set_offset(point(px(0.), px(y)));
            for progress in [0.25, 0.5, 0.75, 1.] {
                reader.update(cx, |reader, cx| {
                    reader.progress = progress;
                    cx.notify();
                });
                cx.run_until_parked();
                let growth = scroll.bounds_for_item(0).unwrap().size.height - before;
                assert_eq!(growth, px(160. * progress));
                let expected = if growth_above { px(y) - growth } else { px(y) };
                assert_eq!(scroll.offset().y, expected, "from y={y} at {progress}");
            }
        }
    }

    #[test]
    fn an_earlier_native_image_keeps_the_first_visible_block_at_its_viewport_y() {
        use gpui::{
            InteractiveElement, ParentElement, StatefulInteractiveElement, Styled, div, point,
        };

        struct Reader {
            scroll: ScrollHandle,
            position: NativeBodyPosition,
            pictures: Arc<crate::render::RemotePictures>,
            adjustment: Rc<Cell<Option<Pixels>>>,
            progress: f32,
            pictures_ready: bool,
            layered: bool,
            later_header: bool,
            landing: ReaderLanding,
        }

        impl gpui::Render for Reader {
            fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
                let probes = self
                    .position
                    .frame(
                        (
                            (self.pictures_ready && self.progress > 0.)
                                .then(|| Arc::downgrade(&self.pictures)),
                            self.progress,
                        ),
                        true,
                    )
                    .unwrap();
                let blocks = probes.section(0);
                let native = div()
                    .flex()
                    .flex_col()
                    .child(blocks.element(
                        0,
                        None,
                        div().h(px(20. + 160. * self.progress)).into_any_element(),
                    ))
                    .children((1..5).map(|index| {
                        blocks.element(index, None, div().h(px(100.)).into_any_element())
                    }))
                    .into_any_element();
                let native = LayoutProbe {
                    inner: native,
                    slot: probes.root.clone(),
                }
                .into_any_element();
                let native = if self.layered {
                    crate::view::disclosure::reflow(
                        300.,
                        motion::ReadingReflow::resting(true),
                        [div().h(px(20.)).into_any_element(), native],
                    )
                } else {
                    native
                };
                let body = LayoutProbe {
                    inner: div().child(native).into_any_element(),
                    slot: probes.body.clone(),
                }
                .into_any_element();
                let selected = if self.later_header { 2 } else { 0 };
                let header = self.landing.anchor(
                    Some("reader"),
                    ScrollAnchor {
                        index: selected,
                        y: px(0.),
                        snap_headers: false,
                        body_scroll: None,
                    },
                    false,
                );
                let held = header.map(|anchor| MessageProbes::new(anchor, 3, None));
                let content = div()
                    .id("native-image-scroll")
                    .w(px(300.))
                    .h(px(200.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(
                        [
                            div().h(px(80.)).into_any_element(),
                            body,
                            div().h(px(300.)).into_any_element(),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(index, child)| match &held {
                            Some(hold) => hold.wrap(index, child),
                            None => child,
                        }),
                    )
                    .into_any_element();
                let mut hold = match held {
                    Some(hold) => hold.hold(content, self.scroll.clone(), px(0.), None),
                    None => LandingHold::reveal(
                        content,
                        self.scroll.clone(),
                        LayoutSlot::default(),
                        None,
                    ),
                };
                hold.bodies = Some(BodyScrollHold {
                    native: vec![probes],
                    web: Vec::new(),
                    glide_adjustment: Some(self.adjustment.clone()),
                    held_header: self.landing.position(),
                    keep_position: true,
                    column_settle: ColumnSettle::default(),
                });
                hold
            }
        }

        for (frames, layered, y, pictures_ready) in [
            (&[0.25, 0.5, 1.][..], false, -135., true),
            (&[1.][..], true, -135., true),
            (&[1.][..], false, -525., true),
            // The current loader has a fixed placeholder. Exercise a
            // progress-driven resize even before a bitmap is available.
            (&[0.25, 0.5, 1.][..], false, -135., false),
        ] {
            let mut app = gpui::TestAppContext::single();
            let scroll = ScrollHandle::new();
            let adjustment = Rc::<Cell<Option<Pixels>>>::default();
            let (reader, cx) = app.add_window_view(|_, _| Reader {
                scroll: scroll.clone(),
                position: NativeBodyPosition::default(),
                pictures: Arc::default(),
                adjustment: adjustment.clone(),
                progress: 0.,
                pictures_ready,
                layered,
                later_header: y < -500.,
                landing: ReaderLanding::default(),
            });
            cx.run_until_parked();
            scroll.set_offset(point(px(0.), px(y)));
            let mut last = 0.;
            for &progress in frames {
                reader.update(cx, |reader, cx| {
                    if last == 0. {
                        let header = if reader.later_header { 500. } else { 0. };
                        reader.landing.hold_position("reader", px(header + y));
                    }
                    reader.progress = progress;
                    cx.notify();
                });
                cx.run_until_parked();
                assert_eq!(scroll.offset().y, px(y - 160. * progress));
                assert_eq!(adjustment.take(), Some(px((last - progress) * 160.)));
                last = progress;
            }
            reader.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            // The prompt can repaint after the last image adjustment.
            assert_eq!(scroll.offset().y, px(y - 160.));
        }
    }
}
