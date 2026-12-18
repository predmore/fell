use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

use fell_core::compose::{AddressView, email_of, parse_address_line, recipient_display_char};
use gpui::{
    App, Bounds, ContentMask, FontStyle, MouseButton, Pixels, Point, ScrollHandle,
    StatefulInteractiveElement, TextAlign, TextRun, UnderlineStyle, Window, WrappedLine,
    WrappedLineLayout, canvas, div, fill, point, prelude::*, px, rgb, size,
};
use unicode_segmentation::UnicodeSegmentation;

use super::{FieldLayout, Palette};
use crate::motion::{self, Glide, Motion, Transition};

pub(super) fn line_height(ui_px: f32) -> Pixels {
    // Whole pixels keep the overflow marker and the wrapped lines on the same grid.
    px((26. * (ui_px / 15.)).round())
}

const CARET_WIDTH: Pixels = px(3.);

#[derive(Clone, Copy)]
struct RowMetrics {
    line: Pixels,
    continuation: Pixels,
}

impl RowMetrics {
    fn new(ui_px: f32, narrow: bool) -> Self {
        Self {
            line: line_height(ui_px),
            continuation: px(if narrow { 16. * (ui_px / 15.) } else { 0. }),
        }
    }

    fn inset(self, notes: &[usize], start: usize, y: Pixels) -> Pixels {
        if y >= self.line || notes.binary_search(&start).is_ok() {
            self.continuation
        } else {
            px(0.)
        }
    }
}

fn content_width(viewport: Pixels, ui_px: f32) -> Pixels {
    (FieldLayout::new(viewport, ui_px).value_width(viewport) - CARET_WIDTH).max(px(1.))
}

pub(super) fn matches_saved(line: &str, addresses: &[AddressView]) -> bool {
    parse_address_line(line).is_ok_and(|line| {
        line.iter()
            .map(String::as_str)
            .eq(addresses.iter().map(|address| address.raw.as_str()))
    })
}

pub(super) fn tokens(line: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut quoted = false;
    let mut escaped = false;
    line.split(move |ch| {
        if std::mem::take(&mut escaped) {
            return false;
        }
        match ch {
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ',' if !quoted => return true,
            _ => {}
        }
        false
    })
    .scan(0, |start, raw| {
        let at = *start;
        *start += raw.len() + 1;
        Some((at, raw))
    })
}

/// An address being written is ready for the same recipient note as a saved one.
pub(super) fn complete_mailbox(raw: &str) -> Option<String> {
    let email = email_of(raw)?;
    let (local, domain) = email.split_once('@')?;
    (!local.is_empty() && !domain.is_empty()).then_some(email)
}

pub(super) fn first_invalid(line: &str) -> Option<Range<usize>> {
    tokens(line).find_map(|(at, raw)| {
        let left = raw.len() - raw.trim_start().len();
        parse_address_line(raw).err()?;
        Some(at + left..at + raw.trim_end().len())
    })
}

/// A new field starts at the end unless it is reopening a rejected token.
pub(super) fn edit(
    line: &mut String,
    selection: &mut Option<Range<usize>>,
    key: &str,
    typed: Option<&str>,
) {
    let mut range = selection.clone().unwrap_or(line.len()..line.len());
    let before = || {
        line[..range.start]
            .grapheme_indices(true)
            .next_back()
            .map_or(0, |(at, _)| at)
    };
    let after = || range.end + line[range.end..].graphemes(true).next().map_or(0, str::len);
    let at = match key {
        "left" if !range.is_empty() => range.start,
        "right" if !range.is_empty() => range.end,
        "left" => before(),
        "right" => after(),
        "home" => 0,
        "end" => line.len(),
        "backspace" | "delete" => {
            if range.is_empty() {
                if key == "backspace" {
                    range.start = before();
                } else {
                    range.end = after();
                }
            }
            let at = range.start;
            line.replace_range(range, "");
            at
        }
        _ => {
            let Some(text) = typed else { return };
            let at = range.start + text.len();
            line.replace_range(range, text);
            at
        }
    };
    *selection = (at != line.len()).then_some(at..at);
}

/// Focus and selection only change decoration. The two states use the same
/// text, including the notes and the room at the right for the insertion bar.
struct DisplayLine {
    text: String,
    spans: Vec<Span>,
    caret: Option<usize>,
    invalid: Option<usize>,
    selected: Option<usize>,
    source_offsets: Vec<(usize, usize)>,
    recipients: Vec<Recipient>,
}

struct Recipient {
    group: Range<usize>,
    // The comma belongs to the group when wrapping, then disappears if this
    // recipient is followed by the overflow count.
    end: usize,
    fresh: bool,
}

struct Span {
    bytes: Range<usize>,
    kind: SpanKind,
}

enum SpanKind {
    Invalid,
    SelectedInvalid,
    Note { color: u32, slot: usize },
    Placeholder(f32),
}

pub(super) struct RecipientLine<'a> {
    pub value: &'a str,
    pub saved: &'a [AddressView],
    pub redirects: &'a HashSet<String>,
    pub placeholder_opacity: f32,
    pub selection: Option<Range<usize>>,
    pub show_errors: bool,
}

fn display_line(line: RecipientLine<'_>, colors: Palette, wide: bool) -> DisplayLine {
    let RecipientLine {
        value,
        saved,
        redirects,
        placeholder_opacity,
        selection,
        show_errors,
    } = line;
    let mut shown = DisplayLine {
        text: String::new(),
        spans: Vec::new(),
        caret: None,
        invalid: None,
        selected: None,
        source_offsets: Vec::new(),
        recipients: Vec::new(),
    };
    let saved: HashMap<_, _> = saved
        .iter()
        .map(|address| (address.raw.as_str(), address))
        .collect();
    let mut entries = tokens(value)
        .filter(|(at, raw)| {
            !raw.trim().is_empty()
                || selection
                    .as_ref()
                    .is_some_and(|range| (*at..=*at + raw.len()).contains(&range.start))
        })
        .enumerate()
        .peekable();
    while let Some((slot, (at, raw))) = entries.next() {
        let trimmed = raw.trim();
        let separator = shown.text.len();
        if slot > 0 {
            shown.text.push(if wide { ' ' } else { '\n' });
        }
        let skip = raw.len() - raw.trim_start().len();
        let source_start = at + skip;
        let visible = raw.trim_start();
        let start = shown.text.len();
        for (offset, ch) in visible.char_indices() {
            shown
                .source_offsets
                .push((shown.text.len(), source_start + offset));
            shown.text.push(if recipient_display_char(ch) {
                ch
            } else {
                '�'
            });
        }
        let end = shown.text.len();
        shown.source_offsets.push((end, at + raw.len()));

        let invalid = show_errors && parse_address_line(raw).is_err();
        let mut selected = false;
        if let Some(range) = &selection
            && (at..=at + raw.len()).contains(&range.start)
        {
            let offset_for_source = |source: usize| {
                shown
                    .source_offsets
                    .iter()
                    .rev()
                    .find(|(_, byte)| *byte <= source.max(source_start))
                    .map_or(start, |(display, _)| *display)
            };
            let left = offset_for_source(range.start);
            let right = offset_for_source(range.end);
            if left < right {
                selected = true;
                shown.selected = Some(left);
                shown.spans.push(Span {
                    bytes: left..right,
                    kind: SpanKind::SelectedInvalid,
                });
            } else {
                shown.caret = Some(left);
            }
        }
        if invalid {
            shown.invalid.get_or_insert(start);
            if !selected && start < end {
                shown.spans.push(Span {
                    bytes: start..end,
                    kind: SpanKind::Invalid,
                });
            }
        }
        let address = saved.get(trimmed);
        if let Some(address) = address {
            let note = match (
                !redirects.is_empty() && redirects.contains(&address.email.trim().to_lowercase()),
                address.fresh,
            ) {
                (true, true) => Some(("(Reply-To · first time)", colors.error)),
                (true, false) => Some(("(Reply-To)", colors.dim)),
                (false, true) => Some(("(first time)", colors.dim)),
                _ => None,
            };
            if let Some((note, color)) = note {
                let start = shown.text.len();
                shown.text.push(' ');
                shown.text.push_str(&note.replace(' ', "\u{a0}"));
                shown.spans.push(Span {
                    bytes: start..shown.text.len(),
                    kind: SpanKind::Note { color, slot },
                });
            }
        }
        let end = shown.text.len();
        if wide && entries.peek().is_some() {
            shown.text.push(',');
        }
        if !trimmed.is_empty() {
            shown.recipients.push(Recipient {
                group: separator..shown.text.len(),
                end,
                fresh: address.is_some_and(|address| address.fresh),
            });
        }
    }
    if shown.text.is_empty() {
        if selection.is_some() {
            shown.caret = Some(0);
        }
        if selection.is_some() || placeholder_opacity > 0. {
            shown.text.push_str("  ");
            let start = shown.text.len();
            shown.text.push_str("Add recipients");
            shown.spans.push(Span {
                bytes: start..shown.text.len(),
                kind: SpanKind::Placeholder(placeholder_opacity),
            });
        }
    }
    shown
}

#[derive(Default)]
pub(super) struct RowHeight {
    target: Option<f32>,
    glide: Option<Glide>,
    scroll: ScrollHandle,
    notes: HashMap<usize, Option<Transition>>,
    pub(super) hidden_fresh: usize,
}

impl RowHeight {
    fn height(&mut self, target: f32, motion: Motion, now: Instant) -> f32 {
        if let Some(old) = self.target.replace(target)
            && old != target
        {
            let drawn = self.glide.map_or(old, |glide| glide.value(now));
            self.glide = Glide::start(&motion, drawn, target, 0., motion::SLIDE, now);
        }
        self.glide = self.glide.filter(|glide| glide.running(now));
        self.glide.map_or(target, |glide| glide.value(now))
    }
    /// After a font size change: snap to the new height and drop the old
    /// scroll offset, which sat on the old line pitch. The same frame's
    /// reveal then scrolls to a whole line of the new pitch.
    pub(super) fn reset_height(&mut self) {
        self.target = None;
        self.glide = None;
        self.scroll.set_offset(point(px(0.), px(0.)));
    }

    pub(super) fn remaining_growth(&self, now: Instant) -> Pixels {
        self.glide
            .map_or(px(0.), |glide| px((glide.to - glide.value(now)).max(0.)))
    }
}

/// Leave the text pinned while the row opens below it. At its height cap,
/// scroll a full caret line into view. A caret above view reveals immediately.
fn reveal_offset(
    full: Pixels,
    height: Pixels,
    current: Pixels,
    anchor: Option<Pixels>,
    growing: bool,
    line_height: Pixels,
) -> Pixels {
    let top = match anchor {
        Some(y) if y < current => y,
        Some(y) if !growing => current.max(y + line_height - height),
        _ => current,
    };
    top.clamp(px(0.), (full - height).max(px(0.)))
}

fn cursor_position(
    line: &WrappedLineLayout,
    at: usize,
    width: Pixels,
    line_height: Pixels,
) -> Option<Point<Pixels>> {
    let mut position = line.position_for_index(at, line_height)?;
    if line
        .wrap_boundaries()
        .iter()
        .any(|boundary| line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index == at)
    {
        position.x = px(0.);
        position.y += line_height;
    }
    position.x = position.x.clamp(px(0.), width);
    Some(position)
}

/// End positions include each recipient's note. Reserve room
/// for the hidden count on the last row, keeping the first recipient visible
/// even when it alone wraps past the height limit.
fn visible_recipients(
    ends: &[Point<Pixels>],
    height: Pixels,
    width: Pixels,
    line_height: Pixels,
    indicator_gap: Pixels,
    indicator_width: impl Fn(usize) -> Pixels,
) -> usize {
    let mut visible = ends.partition_point(|end| end.y + line_height <= height);
    if visible == ends.len() {
        return visible;
    }
    while visible > 1 {
        let last = ends[visible - 1];
        if last.y + line_height < height
            || last.x + indicator_gap + indicator_width(ends.len() - visible) <= width
        {
            break;
        }
        visible -= 1;
    }
    visible.max(1)
}

fn recipient_ends(
    lines: &[WrappedLine],
    recipients: &[Recipient],
    metrics: RowMetrics,
    notes: &[usize],
) -> Vec<Point<Pixels>> {
    let mut ends = Vec::with_capacity(recipients.len());
    let mut recipients = recipients.iter().peekable();
    let mut start = 0;
    let mut top = px(0.);
    for line in lines {
        let end = start + line.len();
        while let Some(recipient) = recipients.next_if(|recipient| recipient.end <= end) {
            if let Some(mut position) = line.position_for_index(recipient.end - start, metrics.line)
            {
                position.x += metrics.inset(notes, start, position.y);
                position.y += top;
                ends.push(position);
            }
        }
        top += line.size(metrics.line).height;
        start = end + 1;
    }
    ends
}

fn display_position(
    lines: &[WrappedLine],
    index: usize,
    width: Pixels,
    continuation: bool,
    metrics: RowMetrics,
    notes: &[usize],
) -> Option<Point<Pixels>> {
    let mut start = 0;
    let mut top = px(0.);
    for line in lines {
        let end = start + line.len();
        if (start..=end).contains(&index) {
            let at = index - start;
            let mut position = if continuation {
                cursor_position(line, at, width, metrics.line)?
            } else {
                line.position_for_index(at, metrics.line)?
            };
            position.x += metrics.inset(notes, start, position.y);
            position.y += top;
            return Some(position);
        }
        top += line.size(metrics.line).height;
        start = end + 1;
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(super) fn value_view(
    label: &'static str,
    line: RecipientLine<'_>,
    colors: Palette,
    wide: bool,
    family: &str,
    ui_px: f32,
    row: &mut RowHeight,
    motion: Motion,
    now: Instant,
    window: &mut Window,
    on_cursor: impl Fn(usize, bool, &mut App) + 'static,
) -> gpui::Div {
    let narrow = !wide;
    let metrics = RowMetrics::new(ui_px, narrow);
    let pitch = metrics.line;
    let scale = ui_px / 15.;
    let caret_inset = px(2. * scale);
    let short_mark = px(12. * scale);
    let underline_width = px(2. * scale);
    let underline_inset = px(5. * scale);
    let indicator_gap = px(8. * scale);
    let active = line.selection.is_some();
    let mut shown = display_line(line, colors, wide);
    let mut style = window.text_style();
    style.font_family = family.to_owned().into();
    style.font_weight = gpui::FontWeight(400.);
    style.color = rgb(colors.fg).into();
    let mut runs = Vec::<TextRun>::new();
    let mut notes = HashMap::new();
    let mut notes_animating = false;
    let mut short_underlines = Vec::new();
    let mut note_ranges = Vec::new();
    let mut at = 0;
    for span in shown.spans {
        if at < span.bytes.start {
            runs.push(style.to_run(span.bytes.start - at));
        }
        let mut run = style.clone();
        match span.kind {
            SpanKind::Invalid | SpanKind::SelectedInvalid => {
                let selected = matches!(span.kind, SpanKind::SelectedInvalid);
                let background = selected.then(|| {
                    let tint = motion::mix(colors.panel, colors.error, 0.33);
                    crate::theme::ensure_all(tint, &[colors.panel], 1.7)
                });
                let error = background.map_or(colors.error, |bg| {
                    crate::theme::ensure_all(colors.error, &[bg], crate::theme::TEXT_CONTRAST)
                });
                run.color = rgb(error).into();
                if shown.text[span.bytes.clone()]
                    .trim_end()
                    .graphemes(true)
                    .count()
                    == 1
                {
                    short_underlines.push((span.bytes.clone(), error, background));
                } else {
                    run.background_color = background.map(|bg| rgb(bg).into());
                    run.underline = Some(UnderlineStyle {
                        thickness: underline_width,
                        color: None,
                        wavy: false,
                    });
                }
            }
            SpanKind::Note { color, slot } => {
                note_ranges.push(span.bytes.clone());
                let fade = *notes.entry(slot).or_insert_with(|| {
                    row.notes
                        .get(&slot)
                        .copied()
                        .unwrap_or_else(|| row.target.and_then(|_| motion.start(motion::FADE, now)))
                });
                notes_animating |= fade.is_some_and(|fade| fade.running(now));
                run.color = rgb(motion::mix(
                    colors.panel,
                    color,
                    motion::progress(fade.as_ref(), now),
                ))
                .into();
                run.font_style = FontStyle::Italic;
            }
            SpanKind::Placeholder(opacity) => {
                run.color = rgb(motion::mix(colors.panel, colors.muted, opacity)).into();
            }
        }
        runs.push(run.to_run(span.bytes.len()));
        at = span.bytes.end;
    }
    if at < shown.text.len() {
        runs.push(style.to_run(shown.text.len() - at));
    }
    row.notes = notes;
    let viewport = window.viewport_size();
    let width = content_width(viewport.width, ui_px);
    let shape = |text: &str, runs: &[TextRun], wrap| {
        window
            .text_system()
            .shape_text(text.to_owned().into(), px(ui_px), runs, wrap, None)
            .unwrap_or_default()
    };
    // On wide rows, break between entire addresses and their notes. GPUI
    // still soft-wraps a single group that exceeds the whole row width.
    if wide && shown.recipients.len() > 1 {
        let measured = shape(&shown.text, &runs, None);
        if let Some(line) = measured.first() {
            let mut left = px(0.);
            for group in shown
                .recipients
                .iter()
                .map(|recipient| &recipient.group)
                .filter(|group| group.start > 0)
            {
                if line.unwrapped_layout.x_for_index(group.end) - left > width {
                    shown.text.replace_range(group.start..group.start + 1, "\n");
                    left = line.unwrapped_layout.x_for_index(group.start + 1);
                }
            }
        }
    }
    let mut lines = shape(&shown.text, &runs, Some(width));
    // Oversized recipients may wrap, but keep the note itself legible.
    let mut line_start = 0;
    let mut indented_notes = Vec::new();
    for line in &lines {
        for boundary in line.wrap_boundaries() {
            let at = line_start + line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index;
            let note = note_ranges.partition_point(|note| note.end <= at);
            if let Some(note) = note_ranges.get(note)
                && note.start + 1 < at
                && shown.text.as_bytes()[note.start] == b' '
            {
                shown.text.replace_range(note.start..note.start + 1, "\n");
                indented_notes.push(note.start + 1);
            }
        }
        line_start += line.len() + 1;
    }
    if !indented_notes.is_empty() {
        indented_notes.sort_unstable();
        lines = shape(&shown.text, &runs, Some(width));
    }
    let shape_continuations =
        |text: &str, runs: &[TextRun], lines: &mut smallvec::SmallVec<[WrappedLine; 1]>| {
            if narrow
                && (!indented_notes.is_empty()
                    || lines.iter().any(|line| !line.wrap_boundaries().is_empty()))
            {
                let narrower = shape(text, runs, Some((width - metrics.continuation).max(px(1.))));
                let mut start = 0;
                for (line, narrowed) in lines.iter_mut().zip(narrower) {
                    if !line.wrap_boundaries().is_empty()
                        || indented_notes.binary_search(&start).is_ok()
                    {
                        *line = narrowed;
                    }
                    start += line.len() + 1;
                }
            }
        };
    shape_continuations(&shown.text, &runs, &mut lines);
    let full_height = lines
        .iter()
        .fold(px(0.), |height, line| height + line.size(pitch).height)
        .max(pitch);
    let max_height = pitch
        * (f32::from(viewport.height / 5.) / f32::from(pitch))
            .floor()
            .max(1.);
    let target = full_height.min(max_height);
    let height = px(row.height(f32::from(target), motion, now));
    if notes_animating || row.glide.is_some() {
        window.request_animation_frame();
    }
    let mut overflow = None;
    row.hidden_fresh = 0;
    if !active && full_height > max_height && !shown.recipients.is_empty() {
        let ends = recipient_ends(&lines, &shown.recipients, metrics, &indented_notes);
        let indicator = |hidden| {
            let text = format!("+{hidden} more");
            let mut dim = style.clone();
            dim.color = rgb(colors.dim).into();
            let run = dim.to_run(text.len());
            window
                .text_system()
                .shape_line(text.into(), px(ui_px), &[run], None)
        };
        let visible =
            visible_recipients(&ends, max_height, width, pitch, indicator_gap, |hidden| {
                indicator(hidden).width
            });
        row.hidden_fresh = shown.recipients[visible..]
            .iter()
            .filter(|recipient| recipient.fresh)
            .count();
        if let Some(hidden) = ends.len().checked_sub(visible).filter(|hidden| *hidden > 0) {
            let last = ends[visible - 1];
            let through = shown.recipients[visible - 1].end;
            let text = &shown.text[..through];
            let mut remaining = text.len();
            runs.retain_mut(|run| {
                run.len = run.len.min(remaining);
                remaining -= run.len;
                run.len > 0
            });
            lines = shape(text, &runs, Some(width));
            shape_continuations(text, &runs, &mut lines);
            let marker = indicator(hidden);
            let y = max_height - pitch;
            let inline = if last.y == y {
                last.x + indicator_gap
            } else {
                px(0.)
            };
            let x = if last.y > y {
                width - marker.width
            } else {
                inline
            };
            let x = x.min(width - marker.width).max(px(0.));
            overflow = Some((marker, point(x, y)));
        }
    }
    let position = |index| display_position(&lines, index, width, true, metrics, &indented_notes);
    let caret = shown.caret.and_then(position);
    let selected = shown.selected.and_then(position);
    let growing = row.glide.is_some_and(|glide| glide.from < glide.to);
    let offset = if active {
        reveal_offset(
            full_height,
            height,
            -row.scroll.offset().y,
            caret.or(selected).map(|position| position.y),
            growing,
            pitch,
        )
    } else {
        px(0.)
    };
    row.scroll.set_offset(point(px(0.), -offset));

    let underlines: Vec<_> = short_underlines
        .into_iter()
        .filter_map(|(span, color, background)| {
            let start = position(span.start)?;
            let end = display_position(&lines, span.end, width, false, metrics, &indented_notes)?;
            let x = (start.x + end.x - short_mark) / 2.;
            Some((point(x, start.y), color, background))
        })
        .collect();
    let lines = Rc::new(lines);

    let origin = Rc::new(Cell::new(Point::default()));
    let prepaint_origin = Rc::clone(&origin);
    let paint_lines = Rc::clone(&lines);
    let indented_notes = Rc::new(indented_notes);
    let paint_notes = Rc::clone(&indented_notes);
    let painted = canvas(
        move |bounds, _, _| prepaint_origin.set(bounds.origin),
        move |bounds, (), window, cx| {
            let mut origin = bounds.origin;
            let mut start = 0;
            for line in paint_lines.iter() {
                let height = line.size(pitch).height;
                let indent = metrics.inset(&paint_notes, start, px(0.));
                let paint = |origin, window: &mut Window, cx: &mut App| {
                    let _ = line.paint_background(origin, pitch, TextAlign::Left, None, window, cx);
                    let _ = line.paint(origin, pitch, TextAlign::Left, None, window, cx);
                };
                if narrow && indent == px(0.) && height > pitch {
                    let first = Bounds::new(origin, size(bounds.size.width, pitch));
                    window.with_content_mask(Some(ContentMask { bounds: first }), |window| {
                        paint(origin, window, cx);
                    });
                    let rest = Bounds::new(
                        origin + point(px(0.), pitch),
                        size(bounds.size.width, height - pitch),
                    );
                    window.with_content_mask(Some(ContentMask { bounds: rest }), |window| {
                        paint(origin + point(metrics.continuation, px(0.)), window, cx);
                    });
                } else {
                    paint(origin + point(indent, px(0.)), window, cx);
                }
                origin.y += height;
                start += line.len() + 1;
            }
            if let Some((marker, offset)) = &overflow {
                let origin = bounds.origin + *offset;
                window.paint_quad(fill(
                    Bounds::new(origin, size(marker.width, pitch)),
                    rgb(colors.panel),
                ));
                let _ = marker.paint(origin, pitch, gpui::TextAlign::Left, None, window, cx);
            }
            if let Some(caret) = caret {
                window.paint_quad(fill(
                    Bounds::new(
                        bounds.origin + caret + point(px(0.), caret_inset),
                        size(CARET_WIDTH, pitch - caret_inset * 2.),
                    ),
                    rgb(colors.caret),
                ));
            }
        },
    )
    .w_full()
    .h(full_height);
    // The short selection and underline share a centered width.
    // Paint outside the text's horizontal clip but within the visible rows.
    let underlines = Rc::new(underlines);
    let mark_layer = |background| {
        let origin = Rc::clone(&origin);
        let marks = Rc::clone(&underlines);
        canvas(
            |_, _, _| (),
            move |bounds, (), window, _| {
                for (offset, color, fill_color) in marks.iter() {
                    let (dy, height, color) = if background {
                        let Some(color) = fill_color else { continue };
                        (px(0.), pitch, *color)
                    } else {
                        (pitch - underline_inset, underline_width, *color)
                    };
                    let position = origin.get() + *offset + point(px(0.), dy);
                    let top = position.y.max(bounds.top());
                    let bottom = (position.y + height).min(bounds.bottom());
                    if top < bottom {
                        window.paint_quad(fill(
                            Bounds::new(point(position.x, top), size(short_mark, bottom - top)),
                            rgb(color),
                        ));
                    }
                }
            },
        )
        .absolute()
        .inset_0()
    };
    let selection_layer = underlines
        .iter()
        .any(|(_, _, fill)| fill.is_some())
        .then(|| mark_layer(true));
    let underline_layer = (!underlines.is_empty()).then(|| mark_layer(false));
    let offsets = shown.source_offsets;
    let scroll = row.scroll.clone();
    let click = std::rc::Rc::new(
        move |event: &gpui::MouseDownEvent, middle: bool, cx: &mut App| {
            let mut position = event.position - origin.get();
            let mut start = 0;
            for line in lines.iter() {
                let line_height = line.size(pitch).height;
                if position.y < line_height {
                    position.x -= metrics.inset(&indented_notes, start, position.y);
                    let index = line
                        .closest_index_for_position(position, pitch)
                        .unwrap_or_else(|bound| bound);
                    let at = start + index;
                    let source = offsets.partition_point(|(display, _)| *display <= at);
                    on_cursor(
                        offsets
                            .get(source.saturating_sub(1))
                            .map_or(0, |(_, byte)| *byte),
                        middle,
                        cx,
                    );
                    return;
                }
                position.y -= line_height;
                start += line.len() + 1;
            }
        },
    );
    div()
        .relative()
        .children(selection_layer)
        .child(
            div()
                .id(label)
                .h(height)
                .when(active, |row_view| {
                    row_view.overflow_y_scroll().track_scroll(&row.scroll)
                })
                .when(!active, |row_view| row_view.overflow_hidden())
                .cursor_text()
                .on_mouse_down(MouseButton::Left, {
                    let click = click.clone();
                    move |event, _, cx| click(event, false, cx)
                })
                // Middle-click pastes the primary selection at the pointer.
                .on_mouse_down(MouseButton::Middle, move |event, _, cx| {
                    cx.stop_propagation();
                    click(event, true, cx)
                })
                .child(painted),
        )
        .children(underline_layer)
        .children(
            (active && full_height > max_height && full_height > height).then(|| {
                canvas(
                    |_, _, _| (),
                    move |bounds, (), window, _| {
                        let ratio = height / full_height;
                        let thumb = (height * ratio).max(px(8.));
                        let travel = height - thumb;
                        let scroll_fraction =
                            (-scroll.offset().y / (full_height - height)).clamp(0., 1.);
                        window.paint_quad(fill(
                            Bounds::new(
                                bounds.origin + point(px(0.), travel * scroll_fraction),
                                size(px(2.), thumb),
                            ),
                            rgb(colors.marker),
                        ));
                    },
                )
                .absolute()
                .right_0()
                .top_0()
                .w(px(2.))
                .h(height)
            }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_recipient_summary_counts_first_time_addresses_hidden_by_overflow() {
        let addresses: Vec<_> = (0..24)
            .map(|index| {
                let email = format!("long-fixture-recipient-{index}@example.test");
                AddressView {
                    raw: email.clone(),
                    email,
                    fresh: index == 23,
                }
            })
            .collect();
        let value = addresses
            .iter()
            .map(|address| address.raw.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let mut app = gpui::TestAppContext::single();
        let window = app.add_empty_window();
        window.draw(
            point(px(0.), px(0.)),
            size(px(430.), px(740.)),
            |window, _| {
                let mut row = RowHeight::default();
                let colors = super::super::palette(super::super::ThemeKind::Dark);
                let _view = value_view(
                    "To",
                    RecipientLine {
                        value: &value,
                        saved: &addresses,
                        redirects: &HashSet::new(),
                        placeholder_opacity: 0.,
                        selection: None,
                        show_errors: false,
                    },
                    colors,
                    false,
                    "DejaVu Sans",
                    15.,
                    &mut row,
                    Motion::new(false),
                    Instant::now(),
                    window,
                    |_, _, _| {},
                );
                assert_eq!(row.hidden_fresh, 1);
                gpui::div()
            },
        );
    }
    use crate::compose_ui::{ThemeKind, palette};

    #[test]
    fn empty_recipient_rows_only_show_the_prompt_during_focus() {
        let colors = palette(ThemeKind::Dark);
        let shown = |selection, opacity| {
            display_line(
                RecipientLine {
                    value: "",
                    saved: &[],
                    redirects: &HashSet::new(),
                    placeholder_opacity: opacity,
                    selection,
                    show_errors: false,
                },
                colors,
                false,
            )
        };
        let resting = shown(None, 0.);
        assert!(resting.text.is_empty() && resting.spans.is_empty());
        let active = shown(Some(0..0), 1.);
        assert_eq!(active.caret, Some(0));
        assert_eq!(active.text.trim(), "Add recipients");
        let leaving = shown(None, 0.5);
        assert_eq!(leaving.text, active.text);
        assert!(leaving.caret.is_none());
        assert!(matches!(leaving.spans[0].kind, SpanKind::Placeholder(alpha) if alpha == 0.5));
    }

    #[test]
    fn focusing_leaves_wrap_points_and_notes_in_place() {
        let raw = r#""Vale, Ari" <ari@example.test>, Avery Park <avery@example.test>, r"#;
        let saved = [AddressView {
            raw: r#""Vale, Ari" <ari@example.test>"#.into(),
            email: "ari@example.test".into(),
            fresh: true,
        }];
        let colors = palette(ThemeKind::Dark);
        let redirects = HashSet::new();
        let error = first_invalid(raw).unwrap();
        assert_eq!(&raw[error.clone()], "r");

        for wide in [false, true] {
            let shown = |selection| {
                display_line(
                    RecipientLine {
                        value: raw,
                        saved: &saved,
                        redirects: &redirects,
                        placeholder_opacity: 0.,
                        selection,
                        show_errors: true,
                    },
                    colors,
                    wide,
                )
            };
            let inactive = shown(None);
            let focused = shown(Some(error.clone()));
            assert_eq!(inactive.text, focused.text);
            assert_eq!(inactive.text.lines().count(), if wide { 1 } else { 3 });
            assert!(inactive.text.contains("(first\u{a0}time)"));
            let first = &inactive.text[inactive.recipients[0].group.clone()];
            assert!(first.ends_with(if wide {
                "(first\u{a0}time),"
            } else {
                "(first\u{a0}time)"
            }));
            assert!(inactive.spans.iter().any(|span| {
                matches!(span.kind, SpanKind::Invalid) && &inactive.text[span.bytes.clone()] == "r"
            }));
            assert!(focused.spans.iter().any(|span| {
                matches!(span.kind, SpanKind::SelectedInvalid)
                    && &focused.text[span.bytes.clone()] == "r"
            }));
            assert_eq!(focused.selected, inactive.invalid);
            assert!(focused.caret.is_none());
        }
    }

    #[test]
    fn overflow_counts_whole_recipients_and_makes_room_for_the_label() {
        let pitch = line_height(15.);
        let gap = px(8.);
        let mut ends = (0..7)
            .map(|row| point(px(185.), pitch * row))
            .collect::<Vec<_>>();
        let label = |_| px(70.);
        let height = pitch * 5;
        assert_eq!(
            ends.len() - visible_recipients(&ends, height, px(320.), pitch, gap, label),
            2
        );
        ends[4].x = px(300.);
        assert_eq!(
            ends.len() - visible_recipients(&ends, height, px(320.), pitch, gap, label),
            3
        );
        assert_eq!(
            visible_recipients(&ends[..5], height, px(320.), pitch, gap, label),
            5
        );
        assert_eq!(
            visible_recipients(&ends[5..], height, px(320.), pitch, gap, label),
            1
        );
        assert_eq!(
            visible_recipients(&[], height, px(320.), pitch, gap, label),
            0
        );
    }

    #[test]
    fn a_trailing_separator_has_room_only_while_the_caret_is_there() {
        let raw = "ari@example.test, ";
        let colors = palette(ThemeKind::Dark);
        let redirects = HashSet::new();
        for wide in [false, true] {
            let shown = |selection| {
                display_line(
                    RecipientLine {
                        value: raw,
                        saved: &[],
                        redirects: &redirects,
                        placeholder_opacity: 0.,
                        selection,
                        show_errors: false,
                    },
                    colors,
                    wide,
                )
            };
            let resting = shown(None);
            assert_eq!(resting.text, "ari@example.test");
            assert_eq!(resting.recipients.len(), 1);
            let typing = shown(Some(raw.len()..raw.len()));
            assert_eq!(
                typing.text,
                if wide {
                    "ari@example.test, "
                } else {
                    "ari@example.test\n"
                }
            );
            assert_eq!(typing.caret, Some(typing.text.len()));
            assert_eq!(typing.recipients.len(), 1);
        }
    }

    #[test]
    fn growth_keeps_previous_text_pinned_and_tall_lists_scroll() {
        let pitch = line_height(15.);
        let motion = Motion::new(true);
        let start = Instant::now();
        let mut row = RowHeight::default();
        assert_eq!(row.height(26., motion, start), 26.);
        assert_eq!(row.height(52., motion, start), 26.);
        let full = pitch * 2;
        for elapsed in [0, 16, 60, 120] {
            let now = start + std::time::Duration::from_millis(elapsed);
            let height = px(row.height(52., motion, now));
            let skip = reveal_offset(full, height, px(0.), Some(pitch), elapsed < 120, pitch);
            assert!(height >= pitch && height <= full);
            assert_eq!(skip, px(0.));
            if elapsed == 60 {
                assert!(
                    height > px(39.) && height < full,
                    "ease-out is past the midpoint"
                );
            }
        }
        assert_eq!(
            reveal_offset(pitch * 10, pitch * 3, px(0.), Some(pitch * 8), false, pitch),
            pitch * 6
        );
        assert_eq!(
            reveal_offset(pitch * 10, pitch * 3, pitch * 6, Some(pitch), true, pitch),
            pitch
        );
        assert_eq!(
            row.height(26., Motion::new(false), start + motion::SLIDE),
            26.
        );
    }

    struct Empty;
    impl Render for Empty {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[test]
    fn a_wide_overflow_uses_the_shaped_end_before_the_separator() {
        let mut app = gpui::TestAppContext::single();
        app.add_window_view(|window, _| {
            let metrics = RowMetrics::new(15., false);
            let pitch = metrics.line;
            let width = content_width(px(900.), 15.);
            let style = window.text_style();
            let measure = |text: &str| {
                let run = style.to_run(text.len());
                window
                    .text_system()
                    .shape_line(text.to_owned().into(), px(15.), &[run], None)
                    .width
            };
            let indicator = |hidden| measure(&format!("+{hidden} more"));
            let height = pitch * 2;
            for comma_wraps in [true, false] {
                let limit = if comma_wraps {
                    width
                } else {
                    width - px(8.) - indicator(1)
                };
                // Without a note, the address is one word and the comma can
                // wrap on its own. With a note, test the space for the marker.
                let tail = if comma_wraps {
                    "@example.test"
                } else {
                    "@example.test (first\u{a0}time)"
                };
                let repeats = (1..100)
                    .take_while(|count| measure(&format!("{}{tail}", "a".repeat(*count))) <= limit)
                    .last()
                    .unwrap();
                let address = format!("{}@example.test", "a".repeat(repeats));
                let raw = format!("lead-recipient@example.test, {address}, next@example.test");
                let colors = palette(ThemeKind::Dark);
                let mut shown = display_line(
                    RecipientLine {
                        value: &raw,
                        saved: &[AddressView {
                            raw: address.clone(),
                            email: address,
                            fresh: !comma_wraps,
                        }],
                        redirects: &HashSet::new(),
                        placeholder_opacity: 0.,
                        selection: None,
                        show_errors: false,
                    },
                    colors,
                    true,
                );
                for recipient in &shown.recipients[1..] {
                    let at = recipient.group.start;
                    shown.text.replace_range(at..at + 1, "\n");
                }
                let run = style.to_run(shown.text.len());
                let lines = window
                    .text_system()
                    .shape_text(shown.text.into(), px(15.), &[run], Some(width), None)
                    .unwrap();
                let ends = recipient_ends(&lines, &shown.recipients, metrics, &[]);
                let trimmed = ends[1];
                let with_comma = display_position(
                    &lines,
                    shown.recipients[1].group.end,
                    width,
                    false,
                    metrics,
                    &[],
                )
                .unwrap();
                assert_eq!(trimmed.y + pitch, height);
                if comma_wraps {
                    assert!(with_comma.y > trimmed.y);
                } else {
                    assert_eq!(with_comma.y, trimmed.y);
                    let mut old_ends = ends.clone();
                    old_ends[1] = with_comma;
                    assert_eq!(
                        visible_recipients(&old_ends, height, width, pitch, px(8.), indicator),
                        1
                    );
                    assert_eq!(
                        visible_recipients(&ends, height, width, pitch, px(8.), indicator),
                        2
                    );
                }
            }
            Empty
        });
    }

    #[test]
    fn a_wrapped_row_scales_its_pitch_and_keeps_the_caret_on_the_continuation() {
        assert_eq!(line_height(15.), px(26.));
        let mut app = gpui::TestAppContext::single();
        app.add_window_view(|window, _| {
            for (ui_px, expected_pitch) in [(12., 21.), (18., 31.)] {
                let pitch = line_height(ui_px);
                assert_eq!(pitch, px(expected_pitch));

                let text = "ann@example.test";
                let width = px(55.);
                let run = window.text_style().to_run(text.len());
                let lines = window
                    .text_system()
                    .shape_text(text.into(), px(ui_px), &[run], Some(width), None)
                    .unwrap();
                let line = &lines[0];
                let boundary = &line.wrap_boundaries()[0];
                let at = line.runs()[boundary.run_ix].glyphs[boundary.glyph_ix].index;
                assert!(at > 0 && at < text.len());
                assert_eq!(line.position_for_index(at, pitch).unwrap().y, px(0.));
                let caret = cursor_position(line, at, width, pitch).unwrap();
                assert_eq!(caret, point(px(0.), pitch));
                assert_eq!(line.closest_index_for_position(caret, pitch), Ok(at));
            }
            Empty
        });
    }

    #[test]
    fn a_narrow_comma_moves_the_caret_and_hidden_formatting_remains_selectable() {
        let colors = palette(ThemeKind::Dark);
        let redirects = HashSet::new();
        let shown = |value, selection| {
            display_line(
                RecipientLine {
                    value,
                    saved: &[],
                    redirects: &redirects,
                    placeholder_opacity: 0.,
                    selection,
                    show_errors: true,
                },
                colors,
                false,
            )
        };
        let complete = "ann@example.test,";
        let next = shown(complete, Some(complete.len()..complete.len()));
        assert_eq!(next.text, "ann@example.test\n");
        assert_eq!(next.caret, Some(next.text.len()));

        let hidden = "ann@ex\u{202e}ample.test";
        let error = first_invalid(hidden).unwrap();
        assert_eq!(&hidden[error.clone()], hidden);
        let invalid = shown(hidden, Some(error));
        assert_eq!(invalid.text, "ann@ex�ample.test");
        assert!(matches!(invalid.spans[0].kind, SpanKind::SelectedInvalid));
        assert_eq!(invalid.spans[0].bytes, 0..invalid.text.len());
    }

    #[test]
    fn replacing_or_deleting_an_invalid_token_keeps_the_suffix() {
        let mut line = r#""Vale, Ari" <ari@example.test>, 🔎bad, avery@example.test"#.to_owned();
        let mut selection = first_invalid(&line);
        assert_eq!(&line[selection.clone().unwrap()], "🔎bad");
        edit(&mut line, &mut selection, "a", Some("ada@example.test"));
        assert!(first_invalid(&line).is_none());
        edit(&mut line, &mut selection, "left", None);
        edit(&mut line, &mut selection, "delete", None);
        assert_eq!(
            line,
            r#""Vale, Ari" <ari@example.test>, ada@example.tes, avery@example.test"#
        );
        let unclosed = r#"ari@example.test, "Avery, Park"#;
        assert_eq!(
            &unclosed[first_invalid(unclosed).unwrap()],
            r#""Avery, Park"#
        );
    }
}
