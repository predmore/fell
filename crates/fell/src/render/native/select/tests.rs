use std::{cell::Cell, rc::Rc, time::Instant};

use fell_render::{StyledDocument, html_to_document};
use gpui::{
    Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext, VisualTestContext, div,
    prelude::*,
};

use super::*;
use crate::render::{ImageGallery, ListMarkerFont, ThemeKind, document_column};

fn piece<'a>(text: &'a str, range: Range<usize>, ctx: TextCtx) -> Piece<'a> {
    Piece {
        text,
        range,
        ctx,
        skip: &[],
    }
}

#[test]
fn one_paragraph_copies_its_characters_without_soft_hyphens() {
    // A soft wrap is not in the text: the line copies as one.
    let text = "Your order ships to 12 Harbour Road to\u{ad}morrow.";
    let ctx = TextCtx {
        quote: 1,
        ..TextCtx::default()
    };
    assert_eq!(
        plain_text(&[piece(text, 11..text.len(), ctx)]),
        "ships to 12 Harbour Road tomorrow."
    );
    // Inside one quoted paragraph the copy is just the words.
    assert_eq!(plain_text(&[piece(text, 0..10, ctx)]), "Your order");
}

#[test]
fn paragraphs_lists_quotes_and_cells_keep_their_structure() {
    let bullet = |list: u8| TextCtx {
        list,
        marker: Some(Marker::Bullet(usize::from(list) - 1)),
        lead: Lead::Line,
        ..TextCtx::default()
    };
    let quote = TextCtx {
        quote: 1,
        ..TextCtx::default()
    };
    let cell = |row, column| TextCtx {
        cell: Some((1, row, column)),
        ..TextCtx::default()
    };
    let numbered = TextCtx {
        list: 1,
        marker: Some(Marker::Ordinal(ListLabelStyle::Decimal, 3)),
        lead: Lead::Block,
        ..TextCtx::default()
    };
    let pieces = [
        piece("Hello there,\nline two", 6..21, TextCtx::default()),
        piece(
            "First",
            0..5,
            TextCtx {
                lead: Lead::Block,
                ..bullet(1)
            },
        ),
        piece("Nested", 0..6, bullet(2)),
        piece("Third", 0..5, numbered),
        piece(
            "Quoted one",
            0..10,
            TextCtx {
                lead: Lead::Block,
                ..quote
            },
        ),
        piece("Quoted two", 0..6, quote),
        piece("Name", 0..4, cell(0, 0)),
        piece("Qty", 0..3, cell(0, 1)),
        piece("Rope", 0..4, cell(1, 0)),
    ];
    assert_eq!(
        plain_text(&pieces),
        "there,\nline two\n\n• First\n  ◦ Nested\n\n3. Third\n\n> Quoted one\n>\n> Quoted\n\nName\tQty\nRope"
    );
}

#[test]
fn a_selection_starting_mid_item_drops_the_marker_and_code_padding() {
    let item = TextCtx {
        list: 1,
        marker: Some(Marker::Bullet(0)),
        ..TextCtx::default()
    };
    // "\u{202f}" pads inline code; the copy leaves it out.
    let code = "Run \u{202f}make\u{202f} now";
    let skip = [4..7, 11..14];
    let pieces = [
        Piece {
            text: code,
            range: 2..code.len(),
            ctx: item,
            skip: &skip,
        },
        piece(
            "Next",
            0..4,
            TextCtx {
                lead: Lead::Line,
                ..item
            },
        ),
    ];
    assert_eq!(plain_text(&pieces), "n make now\n• Next");
}

#[test]
fn right_to_left_text_copies_in_reading_order() {
    let text = "שלום עולם";
    let ctx = TextCtx::default();
    let world = text.find('ע').unwrap();
    assert_eq!(plain_text(&[piece(text, world..text.len(), ctx)]), "עולם");
    assert_eq!(&text[word_at(text, world)], "עולם");
}

#[test]
fn a_double_click_word_is_whole_graphemes() {
    let text = "Hi 👩\u{200d}👩\u{200d}👧 cafe\u{301} 🇳🇿!";
    let family = text.find('👩').unwrap();
    // Inside the family emoji, between its people.
    assert_eq!(&text[word_at(text, family + 4)], "👩\u{200d}👩\u{200d}👧");
    let accent = text.find("cafe").unwrap() + 3;
    assert_eq!(&text[word_at(text, accent)], "cafe\u{301}");
    let flag = text.find('🇳').unwrap();
    assert_eq!(&text[word_at(text, flag)], "🇳🇿");
    assert_eq!(grapheme_floor(text, flag + 4), flag);
    assert_eq!(grapheme_floor(text, accent + 2), accent);
}

#[test]
fn a_triple_click_paragraph_stops_at_blank_lines() {
    let text = "Dear Ada,\n\nThe boat leaves at nine.\nBring a coat.\n\nThanks";
    let at = text.find("nine").unwrap();
    assert_eq!(
        &text[paragraph_at(text, at)],
        "The boat leaves at nine.\nBring a coat."
    );
    assert_eq!(&text[paragraph_at(text, 0)], "Dear Ada,");
    assert_eq!(&text[paragraph_at(text, text.len())], "Thanks");
}

#[test]
fn rows_of_a_wrapped_code_block_map_into_its_text() {
    let (text, rows) = super::super::wrap_pre_rows("let a = 1;\tlet b = 2;  \n\nend", 14, 1);
    assert_eq!(text, "let a = 1;\t   let b = 2;\n\nend");
    // The tab copies as a tab: its padding is drawn, not copied.
    let skip = super::super::tab_padding(&text);
    assert_eq!(
        clean(&text, 0..text.len(), &skip),
        "let a = 1;\tlet b = 2;\n\nend"
    );
    let shown: Vec<_> = rows.iter().map(|(row, _)| &text[row.clone()]).collect();
    assert_eq!(shown, ["let a = 1;", "let b = 2;", "", "end"]);
    // A tab-separated row keeps its empty last field.
    let (text, _) = super::super::wrap_pre_rows("Alice\t\nBob\tactive", 40, 1);
    let skip = super::super::tab_padding(&text);
    assert_eq!(clean(&text, 0..text.len(), &skip), "Alice\t\nBob\tactive");
    assert_eq!(strong_direction('\u{066C}'), Some(false));
    assert!(rows[1].1);
}

struct Reader {
    doc: StyledDocument,
    state: ReaderSelection,
    gallery: ImageGallery,
}

impl gpui::Render for Reader {
    fn render(&mut self, window: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        let palette = ThemeKind::Light.palette();
        let markers = ListMarkerFont::new(window, window.text_style(), None);
        let width = f32::from(window.viewport_size().width) - 40.;
        let body = document_column(&self.doc, &palette, false, &self.gallery, width, &markers);
        div().size_full().p(gpui::px(20.)).child(Scope::new(
            self.state.clone(),
            group("message", body.into_any_element()).into_any_element(),
            (Instant::now(), Motion::new(false)),
            0x99bbff,
            None,
        ))
    }
}

fn reader(html: &str) -> (TestAppContext, VisualTestContext, ReaderSelection) {
    let mut app = TestAppContext::single();
    let state = ReaderSelection::default();
    let shared = state.clone();
    let doc = html_to_document(html);
    let window = app.add_window(move |_, _| Reader {
        doc,
        state: shared,
        gallery: ImageGallery::default(),
    });
    let mut window = VisualTestContext::from_window(window.into(), &app);
    window.update(|window, cx| window.draw(cx).clear());
    (app, window, state)
}

fn leaf_bounds(state: &ReaderSelection) -> Vec<Bounds<Pixels>> {
    state
        .0
        .borrow()
        .leaves
        .iter()
        .map(|leaf| leaf.bounds)
        .collect()
}

/// The x of byte `offset` on the first line of leaf `at`.
fn x_of(
    window: &mut VisualTestContext,
    state: &ReaderSelection,
    at: usize,
    offset: usize,
) -> Pixels {
    window.update(|window, _| {
        let state = state.0.borrow();
        let leaf = &state.leaves[at];
        let (shaped, origin) = leaf.shape(0, window);
        origin.x + shaped.layout().x_for_index(offset)
    })
}

fn click(window: &mut VisualTestContext, position: Point<Pixels>, click_count: usize) {
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count,
        first_mouse: false,
    });
    window.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position,
        modifiers: Modifiers::default(),
        click_count,
    });
}

fn drag(window: &mut VisualTestContext, from: Point<Pixels>, to: Point<Pixels>) {
    window.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    let middle = from + (to - from) / 2.;
    window.simulate_mouse_move(middle, Some(MouseButton::Left), Modifiers::default());
    window.simulate_mouse_move(to, Some(MouseButton::Left), Modifiers::default());
    window.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
}

#[test]
fn a_drag_across_two_blocks_copies_them_and_sets_the_primary_selection() {
    let (_app, mut window, state) =
        reader("<p>Ships on Monday.</p><p>Tracking code ZX81-4417 arrives later.</p>");
    let leaves = leaf_bounds(&state);
    assert_eq!(state.leaf_texts().len(), 2);
    let line = leaves[0].size.height / 2.;
    let start = point(x_of(&mut window, &state, 0, 9), leaves[0].top() + line);
    let code = "Tracking code ZX81-4417".len();
    let end = point(
        x_of(&mut window, &state, 1, code),
        leaves[1].top() + leaves[1].size.height.min(px(10.)),
    );
    drag(&mut window, start, end);
    assert_eq!(
        state.text().as_deref(),
        Some("Monday.\n\nTracking code ZX81-4417")
    );
    assert_eq!(
        window
            .update(|_, cx| cx.read_from_primary())
            .and_then(|item| item.text())
            .as_deref(),
        Some("Monday.\n\nTracking code ZX81-4417")
    );
    // A plain click lets go of it.
    click(&mut window, start, 1);
    window.update(|window, cx| window.draw(cx).clear());
    assert_eq!(state.text(), None);
}

#[test]
fn a_selection_follows_its_text_when_the_column_rewraps() {
    let (_app, mut window, state) = reader(
        "<p>Ships on Monday from the harbour office, weather permitting, \
         with the morning tide.</p>",
    );
    let leaf = leaf_bounds(&state)[0];
    let from = point(leaf.left(), leaf.top() + px(2.));
    let to = point(x_of(&mut window, &state, 0, 15), leaf.top() + px(2.));
    drag(&mut window, from, to);
    assert_eq!(state.text().as_deref(), Some("Ships on Monday"));
    window.simulate_resize(gpui::size(px(240.), px(600.)));
    window.update(|window, cx| window.draw(cx).clear());
    assert_eq!(state.text().as_deref(), Some("Ships on Monday"));
}

#[test]
fn a_double_click_selects_whole_graphemes_and_a_triple_click_the_paragraph() {
    // Mail import drops zero-width joiners, so use a flag and a combining
    // accent: each is one grapheme of two characters.
    let text = "Party 🇳🇿 cafe\u{301} tonight";
    let (_app, mut window, state) = reader(&format!("<p>{text}</p>"));
    assert_eq!(state.leaf_texts(), [text]);
    let leaf = leaf_bounds(&state)[0];
    let y = leaf.top() + px(4.);
    // On the second regional indicator, and on the combining accent.
    let flag = text.find('🇳').unwrap() + '🇳'.len_utf8();
    let at = point(x_of(&mut window, &state, 0, flag) + px(2.), y);
    click(&mut window, at, 1);
    click(&mut window, at, 2);
    assert_eq!(state.text().as_deref(), Some("🇳🇿"));
    let accent = text.find('\u{301}').unwrap();
    let on_accent = point(x_of(&mut window, &state, 0, accent) + px(2.), y);
    click(&mut window, on_accent, 2);
    assert_eq!(state.text().as_deref(), Some("cafe\u{301}"));
    click(&mut window, on_accent, 3);
    assert_eq!(state.text().as_deref(), Some(text));
}

#[test]
fn selecting_everything_copies_lists_quotes_and_tables_as_plain_text() {
    let (_app, mut window, state) = reader(
        "<p>Hello there,</p>\
         <ul><li>First item</li><li>Second item</li></ul>\
         <blockquote><p>Quoted line one</p><p>Quoted two</p></blockquote>\
         <pre>fn main() {}\n</pre>\
         <table><tr><th>Name</th><th>Qty</th><th>Note</th></tr>\
         <tr><td>Rope</td><td></td><td>spare</td></tr></table>\
         <p>Bye</p>",
    );
    let leaves = leaf_bounds(&state);
    let first = leaves[0];
    let last = *leaves.last().unwrap();
    drag(
        &mut window,
        point(first.left(), first.top() + px(1.)),
        point(last.right(), last.bottom() + px(6.)),
    );
    assert_eq!(
        state.text().as_deref(),
        Some(
            "Hello there,\n\n• First item\n• Second item\n\n> Quoted line one\n>\n> Quoted two\n\nfn main() {}\n\nName\tQty\tNote\nRope\t\tspare\n\nBye"
        )
    );
}

#[test]
fn a_click_on_a_link_opens_it_and_a_drag_from_it_selects_instead() {
    use super::super::links::tests::OpenedLinks;
    let (_app, mut window, state) =
        reader("<p>See <a href=\"https://example.test/harbour\">the harbour page</a> soon</p>");
    window.update(|_, cx| cx.set_global(OpenedLinks::default()));
    let leaf = leaf_bounds(&state)[0];
    let y = leaf.top() + px(4.);
    let on_link = point(x_of(&mut window, &state, 0, 6), y);
    window.simulate_mouse_move(on_link, None, Modifiers::default());
    window.simulate_click(on_link, Modifiers::default());
    let opened =
        |window: &mut VisualTestContext| window.update(|_, cx| cx.global::<OpenedLinks>().0.len());
    assert_eq!(opened(&mut window), 1);
    assert_eq!(state.text(), None);
    let inside = point(x_of(&mut window, &state, 0, 14), y);
    drag(&mut window, on_link, inside);
    assert_eq!(opened(&mut window), 1, "the drag selected instead");
    assert_eq!(state.text().as_deref(), Some("e harbou"));
}

#[test]
fn empty_table_cells_keep_their_tabs_and_rows() {
    let cell = |text, table, row, column| Piece {
        text,
        range: 0..1,
        ctx: TextCtx {
            cell: Some((table, row, column)),
            ..TextCtx::default()
        },
        skip: &[],
    };
    // A | (empty) | C, then (empty) | B | D.
    let pieces = [
        cell("A", 1, 0, 0),
        cell("C", 1, 0, 2),
        cell("B", 1, 1, 1),
        cell("D", 1, 1, 2),
    ];
    assert_eq!(plain_text(&pieces), "A\t\tC\n\tB\tD");
    // After a paragraph, a table that starts on an empty cell is still its
    // own block, and the next table starts over.
    let pieces = [
        piece("Before", 0..6, TextCtx::default()),
        cell("B", 1, 0, 1),
        cell("A", 1, 1, 0),
        cell("C", 1, 1, 1),
        cell("X", 2, 0, 0),
        cell("Y", 3, 0, 1),
    ];
    // A header-only table and one starting on an empty cell stay apart.
    assert_eq!(plain_text(&pieces), "Before\n\n\tB\nA\tC\n\nX\n\n\tY");
}

#[test]
fn a_right_to_left_run_inside_left_to_right_text_puts_the_caret_on_the_correct_side() {
    // "abc אבג def": the Hebrew run shows reversed, ג ב א, each 10 px.
    let text = "abc אבג def";
    let strong = |index: usize| text[index..].chars().next().and_then(strong_direction);
    let glyph = |left: f32, index| (px(left), px(left + 10.), index);
    let spans = [
        glyph(0., 0),
        glyph(10., 1),
        glyph(20., 2),
        glyph(30., 3),
        glyph(40., 8),
        glyph(50., 6),
        glyph(60., 4),
        glyph(70., 10),
        glyph(80., 11),
    ];
    let caret = |x: f32| caret_at(&spans, px(x), false, text.len(), strong).caret;
    // The left half of א, rightmost in its run, is after it in the text.
    assert_eq!(caret(62.), 6);
    // Its right half is before it.
    assert_eq!(caret(68.), 4);
    // The left half of ג, leftmost in the run, is after it: at the end of the word.
    assert_eq!(caret(42.), 10);
    // Left-to-right text either side is unchanged.
    assert_eq!(caret(12.), 1);
    assert_eq!(caret(88.), text.len());
}

#[test]
fn a_left_to_right_run_inside_right_to_left_text_puts_the_caret_on_the_correct_side() {
    // "אבג abc דהו" set right to left: ו ה ד, then abc, then ג ב א.
    let text = "אבג abc דהו";
    let strong = |index: usize| text[index..].chars().next().and_then(strong_direction);
    let glyph = |left: f32, index| (px(left), px(left + 10.), index);
    let spans = [
        glyph(0., 15),
        glyph(10., 13),
        glyph(20., 11),
        glyph(30., 10),
        glyph(40., 7),
        glyph(50., 8),
        glyph(60., 9),
        glyph(70., 6),
        glyph(80., 4),
        glyph(90., 2),
        glyph(100., 0),
    ];
    let caret = |x: f32| caret_at(&spans, px(x), true, text.len(), strong).caret;
    // The left half of `a`, at the edge of its run, is before it.
    assert_eq!(caret(42.), 7);
    assert_eq!(caret(48.), 8);
    // The right half of `c` is after it.
    assert_eq!(caret(68.), 10);
    // The right half of א, rightmost, is the start of the line.
    assert_eq!(caret(108.), 0);
}

struct TwoMessages {
    docs: [StyledDocument; 2],
    state: ReaderSelection,
    clicks: Rc<Cell<usize>>,
}

impl gpui::Render for TwoMessages {
    fn render(&mut self, window: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        let palette = ThemeKind::Light.palette();
        let markers = ListMarkerFont::new(window, window.text_style(), None);
        let gallery = ImageGallery::default();
        let body = |doc| {
            document_column(doc, &palette, false, &gallery, 360., &markers).into_any_element()
        };
        let clicks = self.clicks.clone();
        let column = div()
            .flex()
            .flex_col()
            .gap(px(20.))
            .child(group("first", body(&self.docs[0])))
            .child(
                div()
                    .id("control")
                    .h(px(24.))
                    .w(px(120.))
                    .on_click(move |_, _, _| clicks.set(clicks.get() + 1)),
            )
            .child(group("second", body(&self.docs[1])));
        div().size_full().p(px(20.)).child(Scope::new(
            self.state.clone(),
            column.into_any_element(),
            (Instant::now(), Motion::new(false)),
            0x99bbff,
            None,
        ))
    }
}

fn two_messages() -> (
    TestAppContext,
    VisualTestContext,
    ReaderSelection,
    Rc<Cell<usize>>,
) {
    let mut app = TestAppContext::single();
    let state = ReaderSelection::default();
    let clicks = Rc::new(Cell::new(0));
    let (shared, counter) = (state.clone(), clicks.clone());
    let window = app.add_window(move |_, _| TwoMessages {
        docs: [
            html_to_document("<p>First message text</p>"),
            html_to_document("<p>Second message text</p>"),
        ],
        state: shared,
        clicks: counter,
    });
    let mut window = VisualTestContext::from_window(window.into(), &app);
    window.update(|window, cx| window.draw(cx).clear());
    (app, window, state, clicks)
}

#[test]
fn shift_click_stays_in_the_selected_message() {
    let (_app, mut window, state, _) = two_messages();
    let leaves = leaf_bounds(&state);
    let first = point(leaves[0].left() + px(1.), leaves[0].top() + px(4.));
    let end = point(x_of(&mut window, &state, 0, 5), leaves[0].top() + px(4.));
    drag(&mut window, first, end);
    assert_eq!(state.text().as_deref(), Some("First"));
    // Shift-click in the other message leaves the selection as it was.
    let other = point(x_of(&mut window, &state, 1, 6), leaves[1].top() + px(4.));
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: other,
        modifiers: Modifiers::shift(),
        click_count: 1,
        first_mouse: false,
    });
    window.simulate_mouse_up(other, MouseButton::Left, Modifiers::shift());
    window.update(|window, cx| window.draw(cx).clear());
    assert_eq!(state.text(), None, "a plain click elsewhere lets go");
    drag(&mut window, first, end);
    // Shift-click in the same message extends it.
    let more = point(x_of(&mut window, &state, 0, 13), leaves[0].top() + px(4.));
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: more,
        modifiers: Modifiers::shift(),
        click_count: 1,
        first_mouse: false,
    });
    window.simulate_mouse_up(more, MouseButton::Left, Modifiers::shift());
    assert_eq!(state.text().as_deref(), Some("First message"));
}

#[test]
fn a_double_click_on_a_control_does_not_select_text_beside_it() {
    let (_app, mut window, state, clicks) = two_messages();
    let leaves = leaf_bounds(&state);
    // The control sits in the gap between the two messages.
    let control = point(leaves[0].left() + px(10.), leaves[0].bottom() + px(30.));
    click(&mut window, control, 1);
    click(&mut window, control, 2);
    assert_eq!(clicks.get(), 2);
    assert_eq!(state.text(), None);
    // A drag from the control selects nothing either.
    drag(
        &mut window,
        control,
        point(leaves[1].right(), leaves[1].top() + px(4.)),
    );
    assert_eq!(state.text(), None);
}

#[test]
fn a_right_click_over_a_selection_opens_the_menu_and_a_click_closes_it() {
    let (_app, mut window, state) = reader("<p>Ships on Monday from the harbour.</p>");
    let leaf = leaf_bounds(&state)[0];
    let y = leaf.top() + px(4.);
    let end = point(x_of(&mut window, &state, 0, 15), y);
    drag(&mut window, point(leaf.left(), y), end);
    assert!(!state.menu_open());
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Right,
        position: end,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    assert!(state.menu_open());
    assert_eq!(state.text().as_deref(), Some("Ships on Monday"));
    click(&mut window, point(leaf.right() - px(2.), y), 1);
    assert!(!state.menu_open());
    assert_eq!(state.text(), None);
}

#[test]
fn an_empty_drag_past_a_line_end_is_not_a_selection() {
    let (_app, mut window, state) = reader("<p>Hi</p>");
    let leaf = leaf_bounds(&state)[0];
    let y = leaf.top() + px(4.);
    let after = x_of(&mut window, &state, 0, 2) + px(40.);
    drag(&mut window, point(after, y), point(after + px(30.), y));
    assert!(!state.is_active());
    assert_eq!(state.text(), None);
}

#[test]
fn a_nested_list_and_inline_code_copy_as_they_read() {
    let (_app, mut window, state) = reader(
        "<ol><li>Keep <code>Compact</code> behind a setting.\
         <ol><li>Only if someone asks.</li></ol></li><li>Drop Roomy.</li></ol>",
    );
    let leaves = leaf_bounds(&state);
    let (first, last) = (leaves[0], *leaves.last().unwrap());
    drag(
        &mut window,
        point(first.left(), first.top() + px(1.)),
        point(last.right(), last.bottom() + px(6.)),
    );
    assert_eq!(
        state.text().as_deref(),
        Some("1. Keep Compact behind a setting.\n  1. Only if someone asks.\n2. Drop Roomy.")
    );
}

#[test]
fn a_drag_from_snapshot_text_or_a_link_selects_without_opening_the_link() {
    for wide in [false, true] {
        check_snapshot_selection(wide);
    }
}

fn check_snapshot_selection(wide: bool) {
    use crate::render::{
        native::links::tests::OpenedLinks,
        web_snapshot,
        webview::{Snapshot, SnapshotText, WebLink},
    };
    use std::sync::Arc;

    const TARGET: &str = "https://example.test/tracking";
    struct WebReader {
        state: ReaderSelection,
        picture: Snapshot,
    }

    impl gpui::Render for WebReader {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let body = web_snapshot(
                &self.picture,
                240.,
                0xffffff,
                0x222222,
                Some(("message", 0x2244cc)),
                None,
                (300., None),
            );
            div().size_full().p(px(20.)).child(Scope::new(
                self.state.clone(),
                group("message", body.into_any_element()).into_any_element(),
                (Instant::now(), Motion::new(false)),
                0x99bbff,
                None,
            ))
        }
    }

    let mut app = TestAppContext::single();
    let state = ReaderSelection::default();
    let shared = state.clone();
    let handle = app.add_window(move |_, cx| {
        cx.set_global(OpenedLinks::default());
        WebReader {
            state: shared,
            picture: Snapshot {
                image: Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                    image::Frame::new(image::RgbaImage::new(2, 2))
                ])),
                width: 800.,
                height: 220.,
                css_width: 800.,
                wide,
                clipped: false,
                document_height: 220.,
                resume_heading: None,
                last_row_color: None,
                links: Arc::new([WebLink {
                    href: TARGET.into(),
                    label: "Café".into(),
                    rects: vec![[400., 20., 56., 24.]],
                }]),
                text: Some(Arc::new(SnapshotText::fixture(
                    r#"[
                    {"quote":0,"list":0,"line":false,"runs":[
                        {"before":"","text":"Café","rects":[[400,20,56,24]],"rtl":false},
                        {"before":" ","text":"tracking","rects":[[462,20,100,24]],"rtl":false}
                    ]},
                    {"quote":1,"list":0,"line":false,"runs":[
                        {"before":"","text":"Arrives","rects":[[400,65,80,24]],"rtl":false},
                        {"before":" ","text":"Monday","rects":[[484,65,90,24]],"rtl":false},
                        {"before":" ","text":"Elsewhere","rects":[[794,65,6,24]],"rtl":false}
                    ]}
                ]"#,
                ))),
                fallback_links: Arc::new([]),
                scroll_anchors: Arc::default(),
            },
        }
    });
    let mut window = VisualTestContext::from_window(handle.into(), &app);
    window.update(|window, cx| window.draw(cx).clear());
    let body = leaf_bounds(&state)[0];
    let scale = f32::from(body.size.width) / 800.;
    let at = |x, y| body.origin + point(px(x) * scale, px(y) * scale);
    let start = at(405., 32.);
    let end = at(568., 77.);
    drag(&mut window, at(474., 32.), at(499., 32.));
    let within = state.text();
    drag(&mut window, at(443., 32.), at(487., 32.));
    let across = state.text();
    assert_eq!(
        [within.as_deref(), across.as_deref()],
        [Some("ra"), Some("é tr")],
    );
    drag(&mut window, at(487., 32.), at(443., 32.));
    assert_eq!(state.text().as_deref(), Some("é tr"));
    {
        let state = state.0.borrow();
        let Lines::Snapshot(layout) = &state.leaves[0].lines else {
            panic!("snapshot selection leaf");
        };
        let part = layout
            .map
            .between(20., 44.)
            .iter()
            .find(|part| &layout.map.text[part.range.clone()] == "tracking")
            .unwrap();
        let selected = part.range.start + 1..part.range.start + 3;
        assert_eq!(
            layout.selection_rects(part, &[(selected, 1.)]).as_slice(),
            &[([474.5, 20., 25., 24.], 1.)],
        );
    }

    drag(&mut window, at(466., 32.), end);
    assert_eq!(
        state.text().as_deref(),
        Some("tracking\n\n> Arrives Monday")
    );

    drag(&mut window, start, end);
    let expected = "Café tracking\n\n> Arrives Monday";
    assert_eq!(state.text().as_deref(), Some(expected));
    assert_eq!(
        window
            .update(|_, cx| cx.read_from_primary())
            .and_then(|item| item.text())
            .as_deref(),
        Some(expected)
    );
    window.update(|_, cx| assert!(cx.global::<OpenedLinks>().0.is_empty()));

    if wide {
        drag(&mut window, at(499., 32.), at(474., -3.));
        assert_eq!(state.text().as_deref(), Some("ra"));
        drag(&mut window, at(503., 77.), at(543., 221.));
        assert_eq!(state.text().as_deref(), Some("ond"));
        for y in [77., 221.] {
            drag(&mut window, start, at(820., y));
            assert_eq!(
                state.text().as_deref(),
                Some(expected),
                "offscreen text is not a drag endpoint at y={y}"
            );
        }
    }

    click(&mut window, at(480., 32.), 2);
    assert_eq!(state.text().as_deref(), Some("tracking"));
    click(&mut window, at(480., 32.), 3);
    assert_eq!(state.text().as_deref(), Some("Café tracking"));
    click(&mut window, at(315., 32.), 2);
    assert_eq!(state.text(), None, "blank paper does not start a selection");

    click(&mut window, start, 1);
    window.update(|_, cx| assert_eq!(cx.global::<OpenedLinks>().0[0].as_ref(), TARGET));
}
