use std::{cell::Cell, rc::Rc, time::Instant};

use fell_render::{StyledDocument, html_to_document};
use gpui::{
    Modifiers, MouseButton, MouseDownEvent, MouseUpEvent, TestAppContext, VisualTestContext, div,
    prelude::*,
};

use super::super::{RemoteImageFrame, RemotePictures};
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
fn header_copy_keeps_fields_together_and_leaves_space_before_the_body() {
    use HeaderField::{Bcc, Cc, To};
    use HeaderPart::{Recipient, RecipientAddress, RecipientLabel, RecipientSummary};

    let header = |text: &'static str, part: HeaderPart| piece(text, 0..text.len(), part.context());
    let pieces = [
        header("Tide report", HeaderPart::Subject),
        header("Ada Lovelace", HeaderPart::Sender),
        header("ada@example.test", HeaderPart::SenderAddress),
        header("to", RecipientLabel(To)),
        header("Beatrice", Recipient(To)),
        header(" <beatrice@example.test>,", RecipientAddress(To)),
        header("Lin", Recipient(To)),
        header(" <lin@example.test>", RecipientAddress(To)),
        header("cc Sam", RecipientSummary(Cc)),
        header("bcc Riya", RecipientSummary(Bcc)),
        piece(
            "The tide is rising.",
            0.."The tide is rising.".len(),
            TextCtx {
                lead: Lead::Line,
                ..TextCtx::default()
            },
        ),
    ];
    assert_eq!(
        plain_text(&pieces),
        "Tide report\nFrom: Ada Lovelace <ada@example.test>\nTo: Beatrice <beatrice@example.test>, Lin <lin@example.test>\nCc: Sam\nBcc: Riya\n\nThe tide is rising."
    );
    assert_eq!(plain_text(&pieces[2..3]), "ada@example.test");
    assert_eq!(copy_text(&pieces[2..3], true), "From: ada@example.test");
    assert_eq!(copy_text(&pieces[8..9], true), "Cc: Sam");

    let empty = piece("to", 0..0, RecipientLabel(To).context());
    assert_eq!(
        plain_text(&[pieces[1].clone(), pieces[2].clone(), empty]),
        "From: Ada Lovelace <ada@example.test>"
    );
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
    scroll: Option<ScrollHandle>,
    links: bool,
    table_fill: Option<u32>,
    pictures: Option<RemotePictures>,
}

impl gpui::Render for Reader {
    fn render(&mut self, window: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        let palette = ThemeKind::Light.palette();
        let markers = ListMarkerFont::new(window, window.text_style(), None);
        let width = f32::from(window.viewport_size().width) - 40.;
        let body = if let Some(scroll) = &self.scroll {
            let layout = super::super::BlockColumn::reading(
                (width, 0.),
                (width, 0., width),
                0.,
                (width, width),
                self.table_fill.unwrap_or(palette.background),
            );
            let images = self.pictures.as_ref().map(|pictures| RemoteImageFrame {
                pictures: Some(pictures),
                prior: None,
                progress: 1.,
                caption_opacity: u8::MAX,
                loading: false,
                handoff: None,
            });
            div()
                .size_full()
                .id("reader-scroll")
                .overflow_y_scroll()
                .track_scroll(scroll)
                .child(super::super::blocks_column_spaced(
                    &self.doc.blocks,
                    &palette,
                    images.is_some(),
                    &self.gallery,
                    super::super::BlockColumns::from(layout)
                        .with_links(self.links)
                        .with_remote_images(images),
                    fell_render::reader_paragraph_gap(15.),
                    &markers,
                ))
        } else {
            document_column(&self.doc, &palette, false, &self.gallery, width, &markers)
                .id("reader-body")
        };
        div().size_full().p(gpui::px(20.)).child(Scope::new(
            self.state.clone(),
            group("message", body.into_any_element()).into_any_element(),
            (Instant::now(), Motion::new(false)),
            0x99bbff,
            self.scroll.clone(),
        ))
    }
}

fn reader(html: &str) -> (TestAppContext, VisualTestContext, ReaderSelection) {
    reader_with_scroll(html, None)
}

fn reader_with_scroll(
    html: &str,
    scroll: Option<ScrollHandle>,
) -> (TestAppContext, VisualTestContext, ReaderSelection) {
    let mut app = TestAppContext::single();
    let state = ReaderSelection::default();
    let shared = state.clone();
    let doc = html_to_document(html);
    let window = app.add_window(move |_, _| Reader {
        gallery: ImageGallery::from_document(&doc),
        doc,
        state: shared,
        scroll,
        links: true,
        table_fill: None,
        pictures: None,
    });
    let mut window = VisualTestContext::from_window(window.into(), &app);
    window.update(|window, cx| window.draw(cx).clear(cx));
    (app, window, state)
}

fn leaf_bounds(state: &ReaderSelection) -> Vec<Bounds<Pixels>> {
    state
        .0
        .borrow()
        .leaves
        .iter()
        .filter(|leaf| !leaf.is_object())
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
        let leaf = state
            .leaves
            .iter()
            .filter(|leaf| !leaf.is_object())
            .nth(at)
            .unwrap();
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

fn right_click(window: &mut VisualTestContext, position: Point<Pixels>) {
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Right,
        position,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    window.update(|window, cx| window.draw(cx).clear(cx));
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
    window.update(|window, cx| window.draw(cx).clear(cx));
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
    window.update(|window, cx| window.draw(cx).clear(cx));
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
    window.update(|window, cx| window.draw(cx).clear(cx));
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
    window.update(|window, cx| window.draw(cx).clear(cx));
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

fn whole() -> Bounds<Pixels> {
    Bounds {
        origin: point(px(0.), px(0.)),
        size: gpui::size(px(4000.), px(4000.)),
    }
}

fn moved(window: &mut VisualTestContext, state: &ReaderSelection, motion: Move, count: usize) {
    window.update(|window, _| {
        state.visual_move(motion, count, window);
    });
}

#[test]
fn visual_mode_starts_on_a_character_and_moves_by_words() {
    let (_app, mut window, state) = reader("<p>Ships on Monday from the harbour.</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.visual(), Some(VisualKind::Char));
    assert_eq!(state.text().as_deref(), Some("S"));
    moved(&mut window, &state, Move::WordNext, 1);
    assert_eq!(state.text().as_deref(), Some("Ships o"));
    moved(&mut window, &state, Move::WordEnd, 1);
    assert_eq!(state.text().as_deref(), Some("Ships on"));
    moved(&mut window, &state, Move::WordNext, 2);
    assert_eq!(state.text().as_deref(), Some("Ships on Monday f"));
    moved(&mut window, &state, Move::WordBack, 1);
    assert_eq!(state.text().as_deref(), Some("Ships on M"));
    moved(&mut window, &state, Move::LineEnd, 1);
    assert_eq!(
        state.text().as_deref(),
        Some("Ships on Monday from the harbour.")
    );
    moved(&mut window, &state, Move::SwapEnds, 1);
    moved(&mut window, &state, Move::Right, 6);
    assert_eq!(state.text().as_deref(), Some("on Monday from the harbour."));
    state.end_visual();
    assert_eq!(state.visual(), None);
    assert_eq!(state.text(), None);
}

#[test]
fn visual_block_copies_screen_rows_and_trims_trailing_blanks() {
    let (_app, mut window, state) = reader("<pre>ABCDEF\nx\nABCd  q\nUVWXYZ</pre>");
    start_block_at(&mut window, &state, 3);
    moved(&mut window, &state, Move::Down, 3);
    moved(&mut window, &state, Move::Right, 2);
    window.update(|window, cx| window.draw(cx).clear(cx));
    // Vim 9.1 yanks "DEF", three blanks, "d  ", and "XYZ".
    assert_eq!(state.text().as_deref(), Some("DEF\n\nd\nXYZ"));

    let ranges = state.0.borrow().current_block.as_ref().unwrap().ranges[&0].clone();
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert!(Rc::ptr_eq(
        &ranges,
        &state.0.borrow().current_block.as_ref().unwrap().ranges[&0],
    ));
}

#[test]
fn visual_block_dollar_runs_to_each_row_end_and_gv_restores_it() {
    let (_app, mut window, state) = reader("<pre>abcde\nxy\n0123456</pre>");
    start_block_at(&mut window, &state, 1);
    moved(&mut window, &state, Move::LineEnd, 1);
    moved(&mut window, &state, Move::Down, 2);
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text().as_deref(), Some("bcde\ny\n123456"));
    state.end_visual();
    assert!(state.start_visual_as("message", whole(), VisualStart::Reselect));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.visual(), Some(VisualKind::Block));
    assert_eq!(state.text().as_deref(), Some("bcde\ny\n123456"));
}

#[test]
fn swapping_block_ends_after_dollar_restores_the_head_column() {
    let (_app, mut window, state) = reader("<pre>abcdef\nabcdef\nabcdef</pre>");
    place(&mut window, &state, 0, "abcdef\n".len() + 1);
    state.end_visual();
    assert!(state.start_visual_as("message", whole(), VisualStart::Block));
    moved(&mut window, &state, Move::Down, 1);
    moved(&mut window, &state, Move::LineEnd, 1);
    moved(&mut window, &state, Move::SwapEnds, 1);
    assert!(!state.0.borrow().current.as_ref().unwrap().block_to_end);
    moved(&mut window, &state, Move::Up, 1);
    redraw(&mut window);
    assert_eq!(state.text().as_deref(), Some("bcdef\nbcdef\nbcdef"));
}

#[test]
fn a_missing_bracket_object_keeps_the_visual_block() {
    let (_app, mut window, state) = reader("<pre>abcdef\nabcdef</pre>");
    start_block_at(&mut window, &state, 1);
    moved(&mut window, &state, Move::Down, 1);
    moved(&mut window, &state, Move::Right, 1);
    redraw(&mut window);
    object(&mut window, &state, 'b', false, 1);
    assert_eq!(state.visual(), Some(VisualKind::Block));
    assert_eq!(state.text().as_deref(), Some("bc\nbc"));
}

#[test]
fn word_and_quote_objects_keep_the_visual_block() {
    for (key, expected) in [('w', "ed\ned"), ('W', "ed\ned"), ('"', "e\ne")] {
        let (_app, mut window, state) = reader(
            r#"<pre>one "red blue"
two "red blue"</pre>"#,
        );
        start_block_at(&mut window, &state, 6);
        moved(&mut window, &state, Move::Down, 1);
        object(&mut window, &state, key, false, 1);
        redraw(&mut window);
        assert_eq!(state.visual(), Some(VisualKind::Block));
        assert_eq!(state.text().as_deref(), Some(expected));
    }
    let (_app, mut window, state) = reader(r#"<pre>one "red blue"</pre>"#);
    start_block_at(&mut window, &state, 6);
    object(&mut window, &state, '"', false, 1);
    redraw(&mut window);
    assert_eq!(state.visual(), Some(VisualKind::Block));
    assert_eq!(state.text().as_deref(), Some("red blue"));
}

#[test]
fn sentence_and_paragraph_objects_keep_extended_visual_blocks() {
    let (_app, mut window, state) = reader("<pre>one red. Next.\ntwo red. Next.</pre>");
    start_block_at(&mut window, &state, 5);
    moved(&mut window, &state, Move::Down, 1);
    object(&mut window, &state, 's', false, 1);
    redraw(&mut window);
    assert_eq!(state.visual(), Some(VisualKind::Block));
    assert_eq!(state.text().as_deref(), Some("ed.\ned."));

    for (html, around, expected) in [
        (
            "<pre>abc def\nabc def\nabc def\n\nx</pre>",
            false,
            "abc d\nabc d\nabc d",
        ),
        (
            "<pre>abc def\nabc def\n\nlast line</pre>",
            true,
            "abc d\nabc d\n\nlast",
        ),
    ] {
        let (_app, mut window, state) = reader(html);
        start_block_at(&mut window, &state, 4);
        moved(&mut window, &state, Move::Down, 1);
        object(&mut window, &state, 'p', around, 1);
        redraw(&mut window);
        assert_eq!(state.visual(), Some(VisualKind::Block));
        assert_eq!(state.text().as_deref(), Some(expected));
    }
}

#[test]
fn swapping_block_corners_keeps_the_same_columns_in_proportional_text() {
    let (_app, mut window, state) =
        reader("<p>mmmm</p><p>iiiiiiiiiiiiiiii</p><p>iiiiiiiiiiiiiiii</p>");
    start_block_at(&mut window, &state, 0);
    moved(&mut window, &state, Move::Down, 1);
    moved(&mut window, &state, Move::Right, 5);
    redraw(&mut window);
    let before = state.text().unwrap();
    let head = || state.0.borrow().current.as_ref().unwrap().head.clone();
    let original_head = head();

    moved(&mut window, &state, Move::SwapCorners, 1);
    redraw(&mut window);
    assert_ne!(head(), original_head);
    assert_eq!(state.text().as_deref(), Some(before.as_str()));
    assert!(
        state
            .0
            .borrow()
            .current_block
            .as_ref()
            .is_some_and(|block| !block.head_on_right)
    );

    moved(&mut window, &state, Move::SwapCorners, 1);
    redraw(&mut window);
    assert_eq!(head(), original_head);
    assert_eq!(state.text().as_deref(), Some(before.as_str()));

    moved(&mut window, &state, Move::SwapCorners, 1);
    moved(&mut window, &state, Move::Down, 1);
    redraw(&mut window);
    let last_line = before.lines().last().unwrap();
    assert_eq!(
        state.text().as_deref(),
        Some(format!("{before}\n{last_line}").as_str())
    );
    moved(&mut window, &state, Move::Right, 1);
    redraw(&mut window);
    assert_eq!(state.text().unwrap().lines().last(), Some(&last_line[1..]));
}

#[test]
fn a_proportional_corner_restores_its_edges_after_crossing_a_short_row() {
    let receipt = "<p>mmmm</p><p>iiiiiiiiiiiiiiii</p><p>i</p><p>iiiiiiiiiiiiiiii</p>";
    let copy_after = |steps: &[usize]| {
        let (_app, mut window, state) = reader(receipt);
        start_block_at(&mut window, &state, 0);
        moved(&mut window, &state, Move::Down, 1);
        moved(&mut window, &state, Move::Right, 5);
        moved(&mut window, &state, Move::SwapCorners, 1);
        let head_width = || {
            let state = state.0.borrow();
            let edges = state.current.as_ref().unwrap().block_edges[1]?;
            Some(edges.right - edges.left)
        };
        let original = head_width();
        assert!(original.is_some());
        for &steps in steps {
            moved(&mut window, &state, Move::Down, steps);
        }
        redraw(&mut window);
        assert_eq!(head_width(), original);
        state.text().unwrap()
    };
    assert_eq!(copy_after(&[1, 1]), copy_after(&[2]));
}

#[test]
fn a_short_row_clamps_the_block_after_swapping_corners() {
    let (_app, mut window, state) = reader("<pre>abcdefgh\nab\nabcdefgh</pre>");
    start_block_at(&mut window, &state, 5);
    moved(&mut window, &state, Move::Down, 2);
    moved(&mut window, &state, Move::Left, 5);
    moved(&mut window, &state, Move::SwapCorners, 1);
    redraw(&mut window);
    assert_eq!(state.text().as_deref(), Some("abcdef\nab\nabcdef"));

    moved(&mut window, &state, Move::Up, 1);
    redraw(&mut window);
    assert_eq!(state.text().as_deref(), Some("ab\nab"));

    moved(&mut window, &state, Move::Down, 1);
    redraw(&mut window);
    assert_eq!(state.text().as_deref(), Some("abcdef\nab\nabcdef"));
}

#[test]
fn visual_block_swaps_corners_on_or_across_rows() {
    let (_app, mut window, state) = reader("<pre>abcde\nxy\n0123456</pre>");
    start_block_at(&mut window, &state, 1);
    moved(&mut window, &state, Move::Down, 2);
    moved(&mut window, &state, Move::Right, 2);
    let ends = || {
        let state = state.0.borrow();
        let selection = state.current.as_ref().unwrap();
        (selection.anchor.0.offset, selection.head.offset)
    };
    assert_eq!(ends(), (1, 12));
    moved(&mut window, &state, Move::SwapCorners, 1);
    assert_eq!(ends(), (3, 10));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text().as_deref(), Some("bcd\ny\n123"));
    moved(&mut window, &state, Move::SwapEnds, 1);
    assert_eq!(ends(), (10, 3));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text().as_deref(), Some("bcd\ny\n123"));
}

fn start_block_at(window: &mut VisualTestContext, state: &ReaderSelection, column: usize) {
    assert!(state.start_visual("message", whole()));
    moved(window, state, Move::Right, column);
    state.end_visual();
    assert!(state.start_visual_as("message", whole(), VisualStart::Block));
}

#[test]
fn visual_block_copies_table_cells_with_tabs_and_quotes_rows_as_text() {
    let (_app, mut window, state) = reader(
        "<blockquote><table><tr><td><code>One</code></td><td>XYZ</td></tr>\
         <tr><td>Two</td><td>XYZ</td></tr></table></blockquote>",
    );
    assert!(state.start_visual_as("message", whole(), VisualStart::Block));
    moved(&mut window, &state, Move::MessageEnd, 1);
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text().as_deref(), Some("One\tXYZ\nTwo\tXYZ"));
    let (lines, blocks) = state.reply_excerpt().unwrap();
    assert_eq!(
        lines,
        [
            QuoteLine {
                depth: 1,
                text: "One\tXYZ".into(),
            },
            QuoteLine {
                depth: 1,
                text: "Two\tXYZ".into(),
            },
        ],
    );
    assert!(blocks.is_empty());
}

#[test]
fn visual_block_keeps_blank_middle_table_cells() {
    let (_app, mut window, state) = reader(concat!(
        "<table><tr><td>Skip</td><td>Northfield</td><td></td><td>97.6</td><td></td></tr>",
        "<tr><td>Skip</td><td>Pass</td><td>48</td><td>61.3</td><td></td></tr></table>",
    ));
    place(&mut window, &state, 1, 0);
    state.set_visual_kind(VisualKind::Block);
    moved(&mut window, &state, Move::MessageEnd, 1);
    moved(&mut window, &state, Move::LineEnd, 1);
    redraw(&mut window);
    let expected = "Northfield\t\t97.6\nPass\t48\t61.3";
    assert_eq!(state.text().as_deref(), Some(expected));
    assert_eq!(state.reply_text().as_deref(), Some(expected));
}

#[test]
fn nested_table_blocks_keep_outer_fields_without_an_empty_outer_record() {
    let (_app, mut window, state) = reader(concat!(
        "<table border=1><tr><td>Outside</td><td><table border=1>",
        "<tr><td>North</td><td>10</td></tr><tr><td>South</td><td>22</td></tr>",
        "</table></td></tr><tr><td>Other</td><td>End</td></tr></table>",
    ));
    let texts = state.leaf_texts();
    let leaf = |name| texts.iter().position(|text| text == name).unwrap();
    for (start, expected) in [
        ("North", "North\t10\nSouth\t22"),
        ("Outside", "Outside\nNorth\t10\nSouth\t22"),
    ] {
        place(&mut window, &state, leaf(start), 0);
        state.set_visual_kind(VisualKind::Block);
        {
            let mut inner = state.0.borrow_mut();
            let end = inner.point(leaf("22"), 1);
            inner.current.as_mut().unwrap().head = end;
        }
        redraw(&mut window);
        assert_eq!(state.text().as_deref(), Some(expected));
        assert_eq!(state.reply_text().as_deref(), Some(expected));
    }
}

#[test]
fn visual_block_joins_wrapped_table_cell_lines_with_spaces() {
    let note = "rain snow wind hail fog ".repeat(8);
    let note = note.trim_end();
    let (_app, mut window, state) = reader(&format!(
        "<table><tr><td>{note}</td><td>XYZ</td></tr><tr><td>Clear</td><td>XYZ</td></tr></table>"
    ));
    window.simulate_resize(gpui::size(px(320.), px(700.)));
    redraw(&mut window);
    assert!(state.0.borrow().leaves[0].line_count() > 1);
    assert!(state.start_visual_as("message", whole(), VisualStart::Block));
    moved(&mut window, &state, Move::MessageEnd, 1);
    moved(&mut window, &state, Move::LineEnd, 1);
    redraw(&mut window);
    let expected = format!("{note}\tXYZ\nClear\tXYZ");
    assert_eq!(state.text().as_deref(), Some(expected.as_str()));
    assert_eq!(state.reply_text().as_deref(), Some(expected.as_str()));
}

#[test]
fn visual_block_starts_inside_a_wrapped_cell_and_keeps_the_empty_field() {
    let note = "rain snow wind hail fog ".repeat(8);
    let (_app, mut window, state) = reader(&format!(
        "<table><tr><td>{}</td><td></td><td>Head<br>Tail</td></tr>
         <tr><td>Clear</td><td>48</td><td>XYZ</td></tr></table>",
        note.trim_end()
    ));
    window.simulate_resize(gpui::size(px(360.), px(700.)));
    redraw(&mut window);
    let (start, rest) = {
        let state = state.0.borrow();
        let note = &state.leaves[0];
        assert!(note.line_count() > 1);
        let start = note.line_range(1).start;
        assert!(start > 0);
        (
            start,
            note.text[start..]
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        )
    };
    place(&mut window, &state, 0, start);
    state.set_visual_kind(VisualKind::Block);
    moved(&mut window, &state, Move::MessageEnd, 1);
    moved(&mut window, &state, Move::LineEnd, 1);
    redraw(&mut window);
    let expected = format!("{rest}\t\tTail\nClear\t48\tXYZ");
    assert_eq!(state.text().as_deref(), Some(expected.as_str()));
    assert_eq!(state.reply_text().as_deref(), Some(expected.as_str()));
}

#[test]
fn visual_block_copies_prose_and_table_rows_in_reading_order() {
    let (_app, mut window, state) = reader(concat!(
        "<p>Before the table</p>",
        "<table><tr><td>One</td><td>23</td></tr><tr><td>Two</td><td>42</td></tr></table>",
        "<p>After the table</p>"
    ));
    assert!(state.start_visual_as("message", whole(), VisualStart::Block));
    moved(&mut window, &state, Move::MessageEnd, 1);
    moved(&mut window, &state, Move::LineEnd, 1);
    redraw(&mut window);
    let expected = "Before the table\nOne\t23\nTwo\t42\nAfter the table";
    assert_eq!(state.text().as_deref(), Some(expected));
    assert_eq!(state.reply_text().as_deref(), Some(expected));
}

#[test]
fn visual_block_copies_a_wrapped_table_header_as_one_row() {
    let (_app, mut window, state) = reader(concat!(
        "<table><tr><th>Elevation (m)</th><th>Rain (mm)</th></tr>",
        "<tr><td>560</td><td>97.6</td></tr></table>",
    ));
    let grid_wraps = (150..250).step_by(2).any(|width| {
        window.simulate_resize(gpui::size(px(width as f32), px(700.)));
        redraw(&mut window);
        let state = state.0.borrow();
        let leaves = &state.leaves;
        leaves.len() == 4
            && leaves[0].bounds.top() == leaves[1].bounds.top()
            && leaves[0].line_count() == 2
            && leaves[0].text[leaves[0].line_range(1)].trim() == "(m)"
    });
    assert!(grid_wraps, "the units should wrap in a grid");
    assert!(state.start_visual_as("message", whole(), VisualStart::Block));
    moved(&mut window, &state, Move::MessageEnd, 1);
    moved(&mut window, &state, Move::LineEnd, 1);
    redraw(&mut window);
    let expected = "Elevation (m)\tRain (mm)\n560\t97.6";
    assert_eq!(state.text().as_deref(), Some(expected));
    assert_eq!(state.reply_text().as_deref(), Some(expected));
}

#[test]
fn visual_block_keeps_ranges_on_character_boundaries_in_mixed_text() {
    let (_app, mut window, state) = reader("<p dir=\"rtl\">אבג abc דהו</p>");
    assert!(state.start_visual_as("message", whole(), VisualStart::Block));
    moved(&mut window, &state, Move::Right, 5);
    window.update(|window, cx| window.draw(cx).clear(cx));
    let state = state.0.borrow();
    let block = state.current_block.as_ref().unwrap();
    let text = &state.leaves[0].text;
    let ranges = &block.ranges[&0];
    assert!(!ranges.is_empty());
    assert!(ranges.iter().all(|range| text.get(range.clone()).is_some()));
    assert!(ranges.windows(2).all(|pair| pair[0].end < pair[1].start));
}

#[test]
fn alt_drag_starts_visual_block_and_a_plain_drag_replaces_it() {
    let (_app, mut window, state) = reader("<pre>abcde\nfghij\nklmno</pre>");
    let rows: [_; 3] = {
        let leaf = &state.0.borrow().leaves[0];
        std::array::from_fn(|line| leaf.bounds.top() + leaf.line_height * (line as f32 + 0.5))
    };
    let x = |window: &mut VisualTestContext, offset: usize| {
        (x_of(window, &state, 0, offset) + x_of(window, &state, 0, offset + 1)) / 2.
    };
    let from = point(x(&mut window, 1), rows[0]);
    let to = point(x(&mut window, 2), rows[2]);
    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    window.simulate_mouse_down(from, MouseButton::Left, alt);
    window.simulate_mouse_move(to, Some(MouseButton::Left), alt);
    window.simulate_mouse_up(to, MouseButton::Left, alt);
    assert_eq!(state.visual(), Some(VisualKind::Block));
    assert_eq!(state.text().as_deref(), Some("bc\ngh\nlm"));
    assert_eq!(
        window
            .update(|_, cx| cx.read_from_primary())
            .and_then(|item| item.text())
            .as_deref(),
        Some("bc\ngh\nlm"),
    );
    let from = point(x(&mut window, 0), rows[1]);
    let to = point(x(&mut window, 1), rows[2]);
    drag(&mut window, from, to);
    assert_eq!(state.visual(), Some(VisualKind::Block));
    assert_eq!(state.text().as_deref(), Some("fg\nkl"));
    click(&mut window, from, 1);
    assert_eq!(state.visual(), None);
    assert_eq!(state.text(), None);
}

#[test]
fn a_large_word_count_walks_each_element_and_preserves_unicode_stops() {
    let words = "café ".repeat(5_000);
    let (_app, mut window, state) = reader(&format!("<p>{words}</p><p>{words}港口</p>"));
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let head = || {
        let state = state.0.borrow();
        state
            .resolve(&state.current.as_ref().unwrap().head)
            .unwrap()
    };
    moved(&mut window, &state, Move::WordNext, 9_999);
    assert_eq!(head(), (1, 4_999 * "café ".len()));
    moved(&mut window, &state, Move::WordEnd, 2);
    assert_eq!(head(), (1, words.len()));
    moved(&mut window, &state, Move::WordBack, 10_000);
    assert_eq!(head(), (0, 0));
}

#[test]
fn a_line_count_keeps_the_column_across_elements() {
    let (_app, mut window, state) =
        reader("<pre>one\nsecond\nthird</pre><pre>fourth\nfifth\nsixth</pre>");
    assert!(state.start_visual("message", whole()));
    moved(&mut window, &state, Move::Right, 2);
    moved(&mut window, &state, Move::Down, 4);
    assert!(state.text().unwrap().ends_with("fif"));
    moved(&mut window, &state, Move::Up, 4);
    assert_eq!(state.text().as_deref(), Some("one"));
}

fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut png = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        width,
        height,
        image::Rgba([30, 80, 200, 255]),
    ))
    .write_to(&mut png, image::ImageFormat::Png)
    .unwrap();
    png.into_inner()
}

#[test]
fn a_partly_offscreen_cached_table_keeps_document_tab_order() {
    use std::fmt::Write as _;

    use super::super::links::capture_links;

    let mut html = String::from(concat!(
        "<p><a href='https://example.test/before'>Before</a></p>",
        "<table><tr><th>Depot</th><th>Route</th></tr>",
    ));
    for row in 0..140 {
        if [0, 1, 64, 65, 139].contains(&row) {
            write!(
                html,
                "<tr><td><a href='https://example.test/{row}'>Depot {row}</a></td>"
            )
            .unwrap();
        } else {
            write!(html, "<tr><td>Depot {row}</td>").unwrap();
        }
        write!(html, "<td>Route {row}</td></tr>").unwrap();
    }
    html.push_str("</table><p><a href='https://example.test/after'>After</a></p>");

    let order = ["before", "0", "1", "64", "65", "139", "after"];
    for cached in [false, true] {
        let scroll = ScrollHandle::new();
        let (app, mut window, selection) = reader_with_scroll(&html, Some(scroll.clone()));
        window.simulate_resize(gpui::size(px(780.), px(470.)));
        window.update(|window, cx| {
            if !cached {
                let reader = window.root::<Reader>().flatten().unwrap();
                // No prepared sources means render_table uses the full table.
                reader.update(cx, |reader, _| reader.gallery = ImageGallery::default());
            }
            window.draw(cx).clear(cx);
        });
        let middle = selection
            .0
            .borrow()
            .leaves
            .iter()
            .find(|leaf| leaf.text.as_ref() == "Depot 64")
            .unwrap()
            .bounds;
        scroll.set_offset(point(px(0.), px(100.) - middle.top()));
        window.update(|window, cx| {
            let painted = capture_links(|| window.draw(cx).clear(cx));
            assert_eq!(painted.len(), if cached { 4 } else { order.len() });
        });
        {
            let state = selection.0.borrow();
            let mut visible: Vec<_> = state
                .link_hitboxes
                .iter()
                .map(|(_, link)| link.as_ref())
                .collect();
            visible.dedup();
            assert_eq!(
                visible,
                ["https://example.test/64", "https://example.test/65"]
            );
        }

        for backward in [false, true] {
            window.update(|window, cx| window.blur(cx));
            for (index, &forward_target) in order.iter().enumerate() {
                let target = if backward {
                    order[order.len() - 1 - index]
                } else {
                    forward_target
                };
                window.update(|window, cx| {
                    if backward {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    window.draw(cx).clear(cx);
                });
                window.simulate_keystrokes("y");
                assert_eq!(
                    app.read_from_clipboard().and_then(|item| item.text()),
                    Some(format!("https://example.test/{target}")),
                    "cached={cached}, backward={backward}, stop {index}"
                );
            }
        }
    }
}

#[test]
fn a_settled_cached_table_remeasures_after_an_image_insert_and_replacement() {
    const IMAGE: &str = "https://example.test/map.png";
    const LINK: &str = "https://example.test/next-row";
    let mut html = format!(
        "<table><tr><th>Depot</th><th>Route</th></tr>\
         <tr><td><img src='{IMAGE}' alt='Map'></td><td>First route</td></tr>\
         <tr><td><a href='{LINK}'>Next row</a></td><td>Second route</td></tr>"
    );
    html.push_str(&"<tr><td>Other depot</td><td>Other route</td></tr>".repeat(138));
    html.push_str("</table>");

    let scroll = ScrollHandle::new();
    let (_app, mut window, selection) = reader_with_scroll(&html, Some(scroll));
    window.simulate_resize(gpui::size(px(780.), px(600.)));
    window.update(|window, cx| {
        let reader = window.root::<Reader>().flatten().unwrap();
        reader.update(cx, |reader, _| {
            reader.pictures = Some(RemotePictures::default())
        });
        window.draw(cx).clear(cx);
    });
    let next_row = |window: &mut VisualTestContext| {
        window.update(|window, cx| window.draw(cx).clear(cx));
        let state = selection.0.borrow();
        let leaf = state
            .leaves
            .iter()
            .find(|leaf| leaf.text.as_ref() == "Next row")
            .unwrap();
        let hit = state
            .link_hitboxes
            .iter()
            .find(|(_, target)| target.as_ref() == LINK)
            .unwrap()
            .0
            .bounds;
        assert_eq!(leaf.bounds.top(), hit.top());
        hit.top()
    };
    let mut previous = next_row(&mut window);
    for height in [64, 160] {
        window.update(|window, cx| {
            let reader = window.root::<Reader>().flatten().unwrap();
            reader.update(cx, |reader, _| {
                let pictures = reader.pictures.as_mut().unwrap();
                assert_eq!(Arc::strong_count(&pictures.decoded), 1);
                assert!(
                    Arc::weak_count(&pictures.decoded) > 0,
                    "the geometry key is warm"
                );
                pictures.insert(IMAGE, &png_bytes(64, height)).unwrap();
            });
        });
        let updated = next_row(&mut window);
        assert!(
            updated > previous,
            "the next row moves when the image grows"
        );
        assert_eq!(
            next_row(&mut window),
            updated,
            "warm rows use the new geometry"
        );
        previous = updated;
    }
}

#[test]
fn a_cached_linked_table_keeps_offscreen_tab_order_and_live_link_hits() {
    use base64::Engine as _;
    use std::fmt::Write as _;

    use super::super::links::{capture_links, tests::OpenedLinks};

    let data = base64::engine::general_purpose::STANDARD.encode(png_bytes(64, 40));
    let mut html = String::from(concat!(
        "<table><tr><th>NorthwesternServicePoint</th>",
        "<th>SoutheasternDeliveryPoint</th></tr>",
    ));
    for row in 0..2_000 {
        write!(
            html,
            "<tr><td><a href='https://example.test/depot/{row}'>Depot {row}</a>"
        )
        .unwrap();
        if row == 0 {
            write!(
                html,
                "<br><img src='data:image/png;base64,{data}' alt='Map'>"
            )
            .unwrap();
        }
        write!(html, "</td><td>Route {row}</td></tr>").unwrap();
    }
    html.push_str("</table>");

    let scroll = ScrollHandle::new();
    let (app, mut window, selection) = reader_with_scroll(&html, Some(scroll.clone()));
    window.simulate_resize(gpui::size(px(980.), px(700.)));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let cold = leaf_bounds(&selection);
    let cached = window.update(|window, cx| {
        cx.set_global(OpenedLinks::default());
        capture_links(|| window.draw(cx).clear(cx))
    });
    let placements: Vec<_> = cached
        .iter()
        .map(|link| link.placement())
        .filter(|place| place.visible.get())
        .map(|place| (place, place.line.get()))
        .collect();
    assert!(!placements.is_empty());
    let old_link = {
        let state = selection.0.borrow();
        let (hitbox, _) = state
            .link_hitboxes
            .iter()
            .find(|(_, target)| target.as_ref() == "https://example.test/depot/0")
            .unwrap();
        hitbox.bounds.center()
    };
    assert_eq!(leaf_bounds(&selection), cold);
    assert!(
        selection
            .0
            .borrow()
            .leaves
            .iter()
            .filter(|leaf| leaf.hitbox.is_some())
            .count()
            < 150
    );

    let last = window.update(|window, cx| {
        window.focus_prev(cx);
        let last = window
            .focused(cx)
            .expect("last offscreen link is in the tab order");
        window.draw(cx).clear(cx);
        assert_eq!(window.focused(cx).as_ref(), Some(&last));
        last
    });
    window.update(|window, cx| {
        let reader = window.root::<Reader>().flatten().unwrap();
        window.blur(cx);
        reader.update(cx, |reader, _| {
            reader.links = false;
            reader.table_fill = Some(0x991122);
        });
        scroll.set_offset(point(px(0.), px(-100.)));
        window.draw(cx).clear(cx);
        assert!(selection.0.borrow().leaves.is_empty());
        assert!(selection.0.borrow().table_rows.is_empty());
        window.focus_prev(cx);
        assert!(window.focused(cx).is_none());
    });
    window.simulate_mouse_move(old_link, None, Modifiers::default());
    window.simulate_click(old_link, Modifiers::default());
    window.update(|_, cx| assert!(cx.global::<OpenedLinks>().0.is_empty()));
    for (place, (top, bottom)) in placements {
        assert!(!place.visible.get(), "passive frames hide each cached link");
        assert_eq!(place.line.get(), (top - 100., bottom - 100.));
    }

    window.update(|window, cx| {
        let reader = window.root::<Reader>().flatten().unwrap();
        scroll.set_offset(point(px(0.), px(0.)));
        reader.update(cx, |reader, _| reader.links = true);
        window.draw(cx).clear(cx);
        window.focus_prev(cx);
        assert_eq!(window.focused(cx).as_ref(), Some(&last));
        // Deliver the next key before the platform has presented another frame.
        assert!(window.dispatch_keystroke(gpui::Keystroke::parse("y").unwrap(), cx));
    });
    assert_eq!(
        app.read_from_clipboard()
            .and_then(|item| item.text())
            .as_deref(),
        Some("https://example.test/depot/1999"),
    );
    let bottom = *leaf_bounds(&selection).last().unwrap();
    scroll.set_offset(point(px(0.), -bottom.top()));
    window.update(|window, cx| {
        window.draw(cx).clear(cx);
        assert_eq!(window.focused(cx).as_ref(), Some(&last));
    });
    assert!(selection.0.borrow().leaves.last().unwrap().hitbox.is_some());
    for (key, depot) in [("return", 1998), ("o", 1997)] {
        window.update(|window, cx| {
            window.focus_prev(cx);
            assert!(window.dispatch_keystroke(
                gpui::Keystroke::parse_with_os(key, gpui::OperatingSystem::Linux).unwrap(),
                cx
            ));
            assert_eq!(
                cx.global::<OpenedLinks>().0.last().map(AsRef::as_ref),
                Some(format!("https://example.test/depot/{depot}").as_str()),
            );
        });
    }

    scroll.set_offset(point(px(0.), px(0.)));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let first_depot = selection
        .0
        .borrow()
        .leaves
        .iter()
        .find(|leaf| leaf.text.as_ref() == "Depot 1")
        .unwrap()
        .bounds;
    assert!(selection.start_visual("message", first_depot));
    moved(&mut window, &selection, Move::Right, 4);
    let selected = selection.text().unwrap();
    window.simulate_resize(gpui::size(px(255.), px(700.)));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let stacked = leaf_bounds(&selection);
    assert!(stacked[1].top() > stacked[0].top());
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(leaf_bounds(&selection), stacked);
    assert_eq!(selection.text().as_deref(), Some(selected.as_str()));
}

#[test]
fn cached_received_spans_keep_titles_and_interactive_rows_at_both_widths() {
    use base64::Engine as _;

    const TITLE: &str = "https://example.test/receipt";
    const LAST: &str = "https://example.test/total";
    let data = base64::engine::general_purpose::STANDARD.encode(png_bytes(64, 40));
    let mut html = format!(
        "<table><tr><th colspan='3'><a href='{TITLE}'>Receipt title</a></th></tr>
         <tr><th>NorthwesternServicePoint</th><th>Quantity</th><th>Price</th></tr>
         <tr><td rowspan='2'>Harbour</td><td>1</td>
             <td align='right'><img src='data:image/png;base64,{data}' alt='Map'>12.00</td></tr>
         <tr><td>2</td><td align='right'>23.00</td></tr>"
    );
    html.push_str(&"<tr><td>Other depot</td><td>4</td><td>8.00</td></tr>".repeat(136));
    html.push_str(&format!(
        "<tr><td colspan='2'>Total</td><td><a href='{LAST}'>35.00</a></td></tr></table>"
    ));
    let (app, mut window, selection) = reader_with_scroll(&html, Some(ScrollHandle::new()));
    for (width, grid) in [(980., true), (275., false)] {
        window.simulate_resize(gpui::size(px(width), px(600.)));
        window.update(|window, cx| window.draw(cx).clear(cx));
        let geometry = || {
            let state = selection.0.borrow();
            let title = state.leaves.first().expect("title");
            assert_eq!(title.text.as_ref(), "Receipt title");
            assert_eq!(
                state
                    .leaves
                    .iter()
                    .any(|leaf| leaf.text.as_ref() == "NorthwesternServicePoint"),
                grid,
                "grid layout at width {width}",
            );
            let total = state.leaves.last().expect("total price");
            assert_eq!(total.text.as_ref(), "35.00");
            assert_eq!(total.ctx.cell.expect("total cell").2, 2);
            assert!(
                state
                    .link_hitboxes
                    .iter()
                    .any(|(_, link)| link.as_ref() == TITLE)
            );
            let leaves = state
                .leaves
                .iter()
                .map(|leaf| (leaf.text.clone(), leaf.ctx, leaf.bounds))
                .collect::<Vec<_>>();
            let rows = state
                .table_rows
                .iter()
                .map(|row| (row.id, row.bounds.origin + row.offset, row.bounds.size))
                .collect::<Vec<_>>();
            (leaves, rows)
        };
        let cold = geometry();
        window.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(geometry(), cold);
        assert!(
            selection
                .0
                .borrow()
                .leaves
                .iter()
                .filter(|leaf| leaf.hitbox.is_some())
                .count()
                < 100,
            "only visible rows have hitboxes at width {width}",
        );
        window.update(|window, cx| {
            window.focus_prev(cx);
            assert!(window.dispatch_keystroke(gpui::Keystroke::parse("y").unwrap(), cx));
            window.blur(cx);
        });
        assert_eq!(
            app.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some(LAST),
        );
    }
}

#[test]
fn stacked_receipt_hides_an_empty_field_label_without_losing_its_slot() {
    let (_app, mut window, selection) = reader_with_scroll(
        concat!(
            "<table><tr><th>NorthwesternServicePoint</th><th>Quantity</th><th>Price</th></tr>",
            "<tr><td rowspan='2'>Harbour</td><td>2</td><td>12.00</td></tr>",
            "<tr><td></td><td><a href='https://example.test/receipt'>23.00</a></td></tr>",
            "<tr><td></td><td></td><td>35.00</td></tr>",
            "</table>",
        ),
        Some(ScrollHandle::new()),
    );
    for (width, stacked) in [(980., false), (275., true)] {
        window.simulate_resize(gpui::size(px(width), px(600.)));
        window.update(|window, cx| window.draw(cx).clear(cx));
        let state = selection.0.borrow();
        let price = state
            .leaves
            .iter()
            .find(|leaf| leaf.text.as_ref() == "23.00")
            .unwrap();
        let (id, row, column) = price.ctx.cell.unwrap();
        assert_eq!(column, 2);
        let row = state
            .table_rows
            .iter()
            .find(|bounds| bounds.id == (id, row))
            .unwrap();
        assert_eq!(row.cells.len(), 3);
        assert_eq!(row.cells[1].size.height == px(0.), stacked);
        if stacked {
            assert_eq!(row.cells[2].top() - row.cells[0].bottom(), px(4.));
            assert!(
                row.cells[0].size.height > px(0.),
                "the carried value is visible"
            );
            assert!(
                row.cells[2].size.height > px(0.),
                "the linked price is visible"
            );
            let last = state
                .table_rows
                .iter()
                .find(|bounds| bounds.id == (id, row.id.1 + 1))
                .unwrap();
            assert_eq!(last.cells.len(), 3);
            assert_eq!(last.cells[0].top(), last.cells[2].top());
            assert_eq!(last.cells[1].top(), last.cells[2].top());
        }
    }
}

#[test]
fn a_large_visual_line_count_walks_grid_and_stacked_table_cells() {
    use std::fmt::Write as _;

    const ROWS: usize = 2_000;
    const LEFT: &str = "NorthwesternServicePoint";
    const RIGHT: &str = "SoutheasternDeliveryPoint";
    let mut html =
        String::from("<table><thead><tr><th>Depot</th><th>Route</th></tr></thead><tbody>");
    for row in 0..ROWS {
        if row % 2 == 0 {
            write!(html, "<tr><td><p>{LEFT} {row}</p><p>Ready</p></td><td>{RIGHT} {row}<br>First<br>Last</td></tr>").unwrap();
        } else {
            write!(html, "<tr><td>Depot {row}</td><td>Route {row}</td></tr>").unwrap();
        }
    }
    html.push_str("</tbody></table>");
    let scroll = ScrollHandle::new();
    let (_app, mut window, selection) = reader_with_scroll(&html, Some(scroll.clone()));
    let assert_warm = |window: &mut VisualTestContext| {
        let cold = leaf_bounds(&selection);
        window.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(leaf_bounds(&selection), cold);
        let state = selection.0.borrow();
        assert!(
            state
                .leaves
                .iter()
                .filter(|leaf| leaf.hitbox.is_some())
                .count()
                < 300
        );
        assert!(state.leaves.iter().any(|leaf| leaf.hitbox.is_some()));
    };
    let head = || {
        let state = selection.0.borrow();
        let (at, _) = state
            .resolve(&state.current.as_ref().unwrap().head)
            .unwrap();
        let (_, row, column) = state.leaves[at].ctx.cell.unwrap();
        (row, column, state.leaves[at].text.clone())
    };
    let start = |window: &mut VisualTestContext| {
        selection.end_visual();
        let first = {
            let state = selection.0.borrow();
            state
                .leaves
                .iter()
                .find(|leaf| leaf.text.starts_with(LEFT))
                .unwrap()
                .bounds
        };
        assert!(selection.start_visual("message", first));
        moved(window, &selection, Move::LineStart, 1);
    };
    window.simulate_resize(gpui::size(px(980.), px(700.)));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_warm(&mut window);
    assert!(selection.start_visual_as("message", whole(), VisualStart::Block));
    moved(&mut window, &selection, Move::MessageEnd, 1);
    moved(&mut window, &selection, Move::LineEnd, 1);
    redraw(&mut window);
    assert!(selection.text().unwrap().ends_with(&format!(
        "{LEFT} 1998 Ready\t{RIGHT} 1998 First Last\nDepot 1999\tRoute 1999"
    )));
    selection.reset();
    start(&mut window);
    moved(&mut window, &selection, Move::Down, 1);
    assert_eq!(head().1, 0);
    assert_eq!(head().2.as_ref(), "Ready");
    moved(&mut window, &selection, Move::Down, 9_999);
    // The rest of each split first cell and the lower rows take priority;
    // at the bottom, no further left cell can keep the head in its column.
    assert_eq!(head().0 as usize, ROWS);
    let bottom = *leaf_bounds(&selection).last().unwrap();
    scroll.set_offset(point(px(0.), -bottom.top()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert!(selection.0.borrow().leaves.last().unwrap().hitbox.is_some());
    window.update(|window, _| {
        let state = selection.0.borrow();
        let hidden = &state.leaves[0];
        assert!(hidden.hitbox.is_none());
        assert!(!hidden.on_text(hidden.bounds.center(), window));
    });
    assert!(selection.text().unwrap().contains("Depot 1997"));
    moved(&mut window, &selection, Move::Up, 9_999);
    scroll.set_offset(point(px(0.), px(0.)));
    assert_eq!(head().0, 0);

    window.update(|window, cx| window.draw(cx).clear(cx));
    start(&mut window);
    moved(&mut window, &selection, Move::Right, 3);
    let before_resize = selection.text().expect("selected part of the first depot");

    window.simulate_resize(gpui::size(px(255.), px(700.)));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_warm(&mut window);
    assert_eq!(selection.text().as_deref(), Some(before_resize.as_str()));
    start(&mut window);
    moved(&mut window, &selection, Move::Down, 9_999);
    assert_eq!(head().0 as usize, ROWS);
    assert_eq!(head().1, 1);
    moved(&mut window, &selection, Move::Up, 9_999);
    assert_eq!(head().0, 1);
    assert_eq!(head().1, 0);
}

#[test]
fn visual_lines_and_paragraphs_cross_blocks_within_the_message() {
    let (_app, mut window, state) =
        reader("<p>First paragraph here.</p><p>Second one.</p><p>Third and last.</p>");
    let size =
        window.update(|window, _| window.text_style().font_size.to_pixels(window.rem_size()));
    let leaves = leaf_bounds(&state);
    for leaf in &leaves {
        assert!(
            (leaf.size.height - px(fell_render::ReaderText::Body.line_height(size.into()))).abs()
                < px(0.51)
        );
    }
    for pair in leaves.windows(2) {
        assert!(
            (pair[1].top() - pair[0].bottom() - px(fell_render::reader_paragraph_gap(size.into())))
                .abs()
                < px(0.51)
        );
    }
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    moved(&mut window, &state, Move::Down, 1);
    let text = state.text().unwrap();
    assert!(text.starts_with("First paragraph here.\n\nS"), "{text:?}");
    moved(&mut window, &state, Move::ParagraphNext, 1);
    assert!(state.text().unwrap().ends_with("\n\nT"));
    state.set_visual_kind(VisualKind::Line);
    assert_eq!(
        state.text().as_deref(),
        Some("First paragraph here.\n\nSecond one.\n\nThird and last.")
    );
    moved(&mut window, &state, Move::Up, 2);
    assert_eq!(state.text().as_deref(), Some("First paragraph here."));
    // A motion past the message's last character stays on it.
    moved(&mut window, &state, Move::Down, 9);
    assert!(state.text().unwrap().ends_with("Third and last."));
}

#[test]
fn headings_and_list_items_use_their_own_spacing() {
    let (_app, mut window, state) =
        reader("<p>Intro</p><h2>Heading</h2><p>Prose</p><ul><li>First</li><li>Second</li></ul>");
    let size: f32 = window
        .update(|window, _| window.text_style().font_size.to_pixels(window.rem_size()))
        .into();
    let leaves = leaf_bounds(&state);
    for (above, below, expected) in [
        (0, 1, size),
        (1, 2, size * 0.35),
        (3, 4, fell_render::reader_list_gap(size)),
    ] {
        let gap = leaves[below].top() - leaves[above].bottom();
        assert!(
            (gap - px(expected)).abs() < px(0.51),
            "{gap:?}, expected {expected}"
        );
    }
    // The heading's line is its size, which the web view shares, at 1.25.
    let pitch = fell_render::ReaderText::Heading.line_height(fell_render::READER_HEADING_SIZES[1]);
    assert!(
        (leaves[1].size.height - px(pitch)).abs() < px(0.51),
        "{:?}, expected {pitch}",
        leaves[1].size.height
    );
}

#[test]
fn a_mouse_selection_carries_into_visual_mode_and_a_press_ends_it() {
    let (_app, mut window, state) = reader("<p>Ships on Monday from the harbour.</p>");
    let leaf = leaf_bounds(&state)[0];
    let y = leaf.top() + px(4.);
    let to = point(x_of(&mut window, &state, 0, 5), y);
    drag(&mut window, point(leaf.left(), y), to);
    assert_eq!(state.text().as_deref(), Some("Ships"));
    assert!(state.start_visual("message", whole()));
    assert_eq!(state.text().as_deref(), Some("Ships"));
    moved(&mut window, &state, Move::WordNext, 1);
    assert_eq!(state.text().as_deref(), Some("Ships o"));
    click(&mut window, point(leaf.right() - px(2.), y), 1);
    assert_eq!(state.visual(), None);
}

#[test]
fn visual_lines_keep_both_ends_when_they_swap() {
    let (_app, mut window, state) = reader("<p>First line.</p><p>Second line.</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    state.set_visual_kind(VisualKind::Line);
    moved(&mut window, &state, Move::Down, 1);
    assert_eq!(state.text().as_deref(), Some("First line.\n\nSecond line."));
    moved(&mut window, &state, Move::SwapEnds, 1);
    assert_eq!(state.text().as_deref(), Some("First line.\n\nSecond line."));
    // The far end is now the first line: moving it down leaves the second.
    moved(&mut window, &state, Move::Down, 1);
    assert_eq!(state.text().as_deref(), Some("Second line."));
}

/// The visual head's leaf and byte offset.
fn head_of(state: &ReaderSelection) -> (usize, usize) {
    let state = state.0.borrow();
    state
        .resolve(&state.current.as_ref().unwrap().head)
        .unwrap()
}

/// The screen line the visual head is on, in its leaf.
fn head_row(state: &ReaderSelection) -> usize {
    let (at, offset) = head_of(state);
    state.0.borrow().leaves[at].line_of(offset).0
}

fn redraw(window: &mut VisualTestContext) {
    window.update(|window, cx| window.draw(cx).clear(cx));
}

#[test]
fn visual_lines_are_source_lines_whatever_the_width() {
    // #506: `V` takes whole source lines, so what it copies does not
    // depend on where the window wraps.
    let long = "word ".repeat(60);
    let long = long.trim_end();
    let html = format!("<p>{long}<br>Second line.</p><p>Next paragraph.</p>");
    for width in [240., 900.] {
        let (_app, mut window, state) = reader(&html);
        window.simulate_resize(gpui::size(px(width), px(900.)));
        redraw(&mut window);
        assert!(state.start_visual("message", whole()));
        redraw(&mut window);
        moved(&mut window, &state, Move::ScreenDown, 1);
        state.set_visual_kind(VisualKind::Line);
        assert_eq!(state.text().as_deref(), Some(long), "at {width} px");
        moved(&mut window, &state, Move::Down, 1);
        assert_eq!(
            state.text().as_deref(),
            Some(format!("{long}\nSecond line.").as_str())
        );
        moved(&mut window, &state, Move::Down, 1);
        assert_eq!(
            state.text().as_deref(),
            Some(format!("{long}\nSecond line.\n\nNext paragraph.").as_str())
        );
    }
}

#[test]
fn j_and_k_move_by_source_line_and_gj_and_gk_by_screen_line() {
    let long = "word ".repeat(60);
    let (_app, mut window, state) = reader(&format!(
        "<p>{}</p><p>Second paragraph.</p>",
        long.trim_end()
    ));
    window.simulate_resize(gpui::size(px(300.), px(900.)));
    redraw(&mut window);
    assert!(state.0.borrow().leaves[0].line_count() > 3);
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::ScreenDown, 2);
    assert_eq!((head_of(&state).0, head_row(&state)), (0, 2));
    moved(&mut window, &state, Move::ScreenUp, 1);
    assert_eq!((head_of(&state).0, head_row(&state)), (0, 1));
    // The whole wrapped paragraph is one source line, the first.
    let before = head_of(&state);
    moved(&mut window, &state, Move::Up, 1);
    assert_eq!(head_of(&state), before, "nothing above: the head stays");
    moved(&mut window, &state, Move::LineStart, 1);
    moved(&mut window, &state, Move::Down, 1);
    assert_eq!(head_of(&state), (1, 0));
    moved(&mut window, &state, Move::Up, 1);
    assert_eq!(head_of(&state), (0, 0));
}

#[test]
fn j_and_k_keep_the_screen_row_and_column_within_wrapped_source_lines() {
    // Vim keeps a column across a line that wraps: the same screen line
    // within the source line, at the same x. A shorter line takes the head
    // to its end, and the next long line gives the row back.
    let long = "word ".repeat(60);
    let long = long.trim_end();
    let (_app, mut window, state) = reader(&format!("<pre>{long}\nshort\n{long}</pre>",));
    window.simulate_resize(gpui::size(px(320.), px(900.)));
    redraw(&mut window);
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::ScreenDown, 1);
    moved(&mut window, &state, Move::Right, 2);
    let (_, start) = head_of(&state);
    let row = head_row(&state);
    moved(&mut window, &state, Move::Down, 1);
    assert_eq!(head_of(&state).1, long.len() + "\nshor".len());
    moved(&mut window, &state, Move::Down, 1);
    let (_, landed) = head_of(&state);
    let second = long.len() + "\nshort\n".len();
    assert_eq!(landed - second, start, "same row and column: {landed}");
    assert_eq!(
        head_row(&state) - state.0.borrow().leaves[0].line_of(second).0,
        row
    );
    moved(&mut window, &state, Move::Up, 2);
    assert_eq!(head_of(&state).1, start);
}

#[test]
fn j_and_k_keep_the_original_column_after_the_reader_rewraps() {
    // Resize while the head is clamped to a short source line. The next
    // source motion can still reach the original character in the new wrap.
    let long = "word ".repeat(60);
    let long = long.trim_end();
    let (_app, mut window, state) = reader(&format!("<pre>{long}\nshort\n{long}</pre>"));
    window.simulate_resize(gpui::size(px(320.), px(900.)));
    redraw(&mut window);
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::ScreenDown, 2);
    moved(&mut window, &state, Move::ScreenLineEnd, 1);
    let (_, goal) = head_of(&state);
    moved(&mut window, &state, Move::Down, 1);
    assert_eq!(head_of(&state).1, long.len() + "\nshor".len());
    let rows = |state: &ReaderSelection| state.0.borrow().leaves[0].line_count();
    let narrow = rows(&state);
    window.simulate_resize(gpui::size(px(900.), px(900.)));
    redraw(&mut window);
    assert!(
        rows(&state) < narrow,
        "the wider reader wraps into fewer rows"
    );
    moved(&mut window, &state, Move::Down, 1);
    let third = long.len() + "\nshort\n".len();
    assert_eq!(head_of(&state).1 - third, goal);
    moved(&mut window, &state, Move::Up, 2);
    assert_eq!(head_of(&state).1, goal);
}

#[test]
fn a_clamped_screen_motion_is_not_the_origin_of_a_source_goal() {
    let long = "word ".repeat(60);
    let long = long.trim_end();
    let (_app, mut window, state) = reader(&format!("<pre>{long}\nshort\n{long}</pre>"));
    window.simulate_resize(gpui::size(px(320.), px(900.)));
    redraw(&mut window);
    assert!(state.start_visual("message", whole()));
    moved(&mut window, &state, Move::ScreenDown, 2);
    moved(&mut window, &state, Move::ScreenLineEnd, 1);
    let short = long.len() + 1;
    let short_row = state.0.borrow().leaves[0].line_of(short).0;
    let steps = short_row - head_row(&state);
    moved(&mut window, &state, Move::ScreenDown, steps);
    assert_eq!(head_of(&state).1, short + 4);

    moved(&mut window, &state, Move::Down, 1);
    let third = short + "short\n".len();
    let column = head_of(&state).1 - third;
    assert!(column > 4);
    window.simulate_resize(gpui::size(px(900.), px(900.)));
    redraw(&mut window);
    moved(&mut window, &state, Move::Up, 2);
    assert_eq!(head_of(&state).1, column);
}

#[test]
fn line_motions_follow_vim_within_the_source_line() {
    let text = "  indented words here\nsecond";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
    assert_eq!(state.leaf_texts(), [text]);
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::FirstNonBlank, 1);
    assert_eq!(head_of(&state).1, 2);
    moved(&mut window, &state, Move::LastNonBlank, 1);
    assert_eq!(head_of(&state).1, text.find("here").unwrap() + 3);
    moved(&mut window, &state, Move::LineStart, 1);
    moved(&mut window, &state, Move::LineEnd, 1);
    assert_eq!(head_of(&state).1, text.find('\n').unwrap() - 1);
    moved(&mut window, &state, Move::LineStart, 1);
    assert_eq!(head_of(&state).1, 0);
    // `2$`: the end of the next line.
    moved(&mut window, &state, Move::LineEnd, 2);
    assert_eq!(head_of(&state).1, text.len() - 1);
    // After `$`, `k` keeps to line ends.
    moved(&mut window, &state, Move::Up, 1);
    assert_eq!(head_of(&state).1, text.find('\n').unwrap() - 1);
}

#[test]
fn caret_and_g_underscore_skip_blanks_at_the_ends_of_a_line() {
    // The mail pipeline trims trailing blanks, so this is the pure rule.
    let text = " \t two words \u{a0}\nnext";
    let line = source_line(text, 3);
    assert_eq!(line, 0..text.find('\n').unwrap());
    assert_eq!(visual::first_non_blank(text, line.clone()), 3);
    let trimmed = text[line.clone()].trim_end().len();
    assert_eq!(
        visual::line_last(text, line.start..trimmed),
        text.find("ds").unwrap() + 1
    );
    assert_eq!(visual::first_non_blank("   ", 0..3), 2);
    assert_eq!(visual::line_last("", 0..0), 0);
    // A break at the offset ends its line; a blank line is empty.
    assert_eq!(source_line("ab\n\ncd", 2), 0..2);
    assert_eq!(source_line("ab\n\ncd", 3), 3..3);
    assert_eq!(source_line("ab\n\ncd", 4), 4..6);
}

#[test]
fn a_line_number_goes_to_its_first_non_blank_character_across_elements() {
    let (_app, mut window, state) =
        reader("<p>One<br>Two</p><pre>  three\n\n  five</pre><p>Six</p>");
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::ToLine, 2);
    assert_eq!(head_of(&state), (0, "One\n".len()));
    moved(&mut window, &state, Move::ToLine, 3);
    assert_eq!(head_of(&state), (1, 2));
    // A blank line has no other character to stand on.
    moved(&mut window, &state, Move::ToLine, 4);
    assert_eq!(head_of(&state), (1, "  three\n".len()));
    moved(&mut window, &state, Move::ToLine, 5);
    assert_eq!(head_of(&state), (1, "  three\n\n  ".len()));
    moved(&mut window, &state, Move::ToLine, 99);
    assert_eq!(head_of(&state), (2, 0));
    moved(&mut window, &state, Move::ToLine, 1);
    assert_eq!(head_of(&state), (0, 0));
}

#[test]
fn j_and_k_step_through_blank_lines_and_keep_whole_graphemes() {
    // A skin tone and a flag are each one grapheme of two characters.
    let text = "a 👍🏽 🇳🇿\n\ncafe\u{301}";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
    assert_eq!(state.leaf_texts(), [text]);
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::LineEnd, 1);
    assert_eq!(head_of(&state).1, text.find('🇳').unwrap());
    assert_eq!(state.text().as_deref(), Some("a 👍🏽 🇳🇿"));
    moved(&mut window, &state, Move::Left, 2);
    assert_eq!(head_of(&state).1, text.find('👍').unwrap());
    moved(&mut window, &state, Move::LineEnd, 1);
    moved(&mut window, &state, Move::Down, 1);
    assert_eq!(head_of(&state).1, text.find("\n\n").unwrap() + 1);
    moved(&mut window, &state, Move::Down, 1);
    // After `$`, the end of the line: the accented e, whole.
    assert_eq!(head_of(&state).1, text.find("e\u{301}").unwrap());
    assert!(state.text().unwrap().ends_with("cafe\u{301}"));
}

#[test]
fn j_and_k_keep_the_column_in_right_to_left_lines() {
    let (_app, mut window, state) = reader(r#"<p dir="rtl">שלום עולם יפה<br>אבגד הוזח טיכל</p>"#);
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::Right, 2);
    let x = |state: &ReaderSelection, window: &mut VisualTestContext| {
        let (at, offset) = head_of(state);
        window.update(|window, _| {
            let mut state = state.0.borrow_mut();
            state.visual.as_mut().unwrap().goal_x = None;
            state.goal_x(at, offset, window)
        })
    };
    let before = x(&state, &mut window);
    moved(&mut window, &state, Move::Down, 1);
    let after = x(&state, &mut window);
    assert!(head_of(&state).1 > "שלום עולם יפה".len());
    assert!((after - before).abs() < px(12.), "{before:?} {after:?}");
}

#[test]
fn gv_reselects_the_last_selection_and_swaps_with_it_in_visual_mode() {
    let (_app, mut window, state) =
        reader("<p>Ships on Monday from the harbour.</p><p>Second.</p>");
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::WordEnd, 1);
    assert_eq!(state.text().as_deref(), Some("Ships"));
    state.end_visual();
    redraw(&mut window);
    assert_eq!(state.text(), None);
    assert!(state.start_visual_as("message", whole(), VisualStart::Reselect));
    redraw(&mut window);
    assert_eq!(state.visual(), Some(VisualKind::Char));
    assert_eq!(state.text().as_deref(), Some("Ships"));
    // In visual mode, `gv` swaps with the selection visual mode last left.
    state.end_visual();
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    state.set_visual_kind(VisualKind::Line);
    moved(&mut window, &state, Move::Down, 1);
    let lines = "Ships on Monday from the harbour.\n\nSecond.";
    assert_eq!(state.text().as_deref(), Some(lines));
    assert!(state.start_visual_as("message", whole(), VisualStart::Reselect));
    redraw(&mut window);
    assert_eq!(state.visual(), Some(VisualKind::Char));
    assert_eq!(state.text().as_deref(), Some("Ships"));
    assert!(state.start_visual_as("message", whole(), VisualStart::Reselect));
    redraw(&mut window);
    assert_eq!(state.visual(), Some(VisualKind::Line));
    assert_eq!(state.text().as_deref(), Some(lines));
}

#[test]
fn gv_from_normal_mode_keeps_the_selection_for_the_next_swap() {
    // `vll Esc gv l gv`: the second `gv` brings back the shorter one.
    let (_app, mut window, state) = reader("<p>Ships on Monday.</p>");
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::Right, 2);
    state.end_visual();
    assert!(state.start_visual_as("message", whole(), VisualStart::Reselect));
    redraw(&mut window);
    assert_eq!(state.text().as_deref(), Some("Shi"));
    moved(&mut window, &state, Move::Right, 1);
    assert_eq!(state.text().as_deref(), Some("Ship"));
    assert!(state.start_visual_as("message", whole(), VisualStart::Reselect));
    redraw(&mut window);
    assert_eq!(state.text().as_deref(), Some("Shi"));
    assert!(state.start_visual_as("message", whole(), VisualStart::Reselect));
    redraw(&mut window);
    assert_eq!(state.text().as_deref(), Some("Ship"));
}

#[test]
fn a_counted_g_dollar_ends_that_many_screen_lines_on() {
    let long = "word ".repeat(60);
    let (_app, mut window, state) = reader(&format!("<p>{}</p>", long.trim_end()));
    window.simulate_resize(gpui::size(px(300.), px(900.)));
    redraw(&mut window);
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::ScreenLineEnd, 2);
    assert_eq!(head_row(&state), 1);
    let end = state.0.borrow().leaves[0].line_range(1).end;
    assert!(head_of(&state).1 < end && head_of(&state).1 + 2 >= end.min(long.len()) - 1);
}

#[test]
fn v_on_one_blank_line_takes_its_break() {
    let (_app, mut window, state) = reader("<pre>One\n\nThree</pre>");
    assert!(state.start_visual_as("message", whole(), VisualStart::Line));
    redraw(&mut window);
    moved(&mut window, &state, Move::ToLine, 2);
    moved(&mut window, &state, Move::SwapEnds, 1);
    moved(&mut window, &state, Move::ToLine, 2);
    assert_eq!(state.text().as_deref(), Some("\n"));
}

#[test]
fn j_from_a_short_cell_skips_a_wrapped_cell_beside_it() {
    let long = "word ".repeat(30);
    let (_app, mut window, state) = reader(&format!(
        "<table><tr><td>Hi</td><td>{}</td></tr></table><p>After.</p>",
        long.trim_end()
    ));
    window.simulate_resize(gpui::size(px(320.), px(900.)));
    redraw(&mut window);
    let texts = state.leaf_texts();
    let after = texts.iter().position(|text| text == "After.").unwrap();
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    assert_eq!(head_of(&state).0, 0);
    moved(&mut window, &state, Move::Down, 1);
    assert_eq!(head_of(&state).0, after);
    // `k` takes the line above, which is the wrapped cell's.
    moved(&mut window, &state, Move::Up, 1);
    assert_eq!(head_of(&state), (1, 0));
}

#[test]
fn j_from_a_short_cell_takes_the_next_source_line_of_the_cell_beside_it() {
    let long = "word ".repeat(30);
    let (_app, mut window, state) = reader(&format!(
        "<table><tr><td>Hi</td><td>{}<br>Next</td></tr></table><p>After.</p>",
        long.trim_end()
    ));
    window.simulate_resize(gpui::size(px(320.), px(900.)));
    redraw(&mut window);
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::Down, 1);
    let (at, offset) = head_of(&state);
    assert_eq!(&state.leaf_texts()[at][offset..], "Next");
}

#[test]
fn whole_lines_ending_on_a_blank_line_keep_its_break() {
    for (text, lines, copied) in [("a\n\nb", 1, "a\n\n"), ("a\n\n\nb", 2, "a\n\n\n")] {
        let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
        assert_eq!(state.leaf_texts(), [text]);
        assert!(state.start_visual_as("message", whole(), VisualStart::Line));
        redraw(&mut window);
        moved(&mut window, &state, Move::Down, lines);
        assert_eq!(state.text().as_deref(), Some(copied), "{text:?}");
    }
}

#[test]
fn words_and_words_of_anything_but_blanks_cross_elements() {
    let (_app, mut window, state) = reader("<p>Don't stop, e.g. now.</p><p>Next-door line.</p>");
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::WordNext, 2);
    assert_eq!(
        head_of(&state),
        (0, "Don'".len()),
        "Vim stops at the apostrophe"
    );
    moved(&mut window, &state, Move::LineStart, 1);
    moved(&mut window, &state, Move::BigNext, 3);
    assert_eq!(head_of(&state), (0, "Don't stop, e.g. ".len()));
    moved(&mut window, &state, Move::BigNext, 1);
    assert_eq!(head_of(&state), (1, 0));
    moved(&mut window, &state, Move::BigEnd, 1);
    assert_eq!(head_of(&state), (1, "Next-door".len() - 1));
    moved(&mut window, &state, Move::WordEndBack, 1);
    assert_eq!(head_of(&state), (1, "Next".len()), "the end of the hyphen");
    moved(&mut window, &state, Move::BigEndBack, 1);
    assert_eq!(head_of(&state), (0, "Don't stop, e.g. now".len()));
    moved(&mut window, &state, Move::BigBack, 2);
    assert_eq!(head_of(&state), (0, "Don't stop, ".len()));
}

#[test]
fn sentences_step_through_elements_with_counts() {
    let (_app, mut window, state) = reader("<p>One here. Two there! Three?</p><p>Four. Five.</p>");
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::SentenceNext, 1);
    assert_eq!(head_of(&state), (0, "One here. ".len()));
    moved(&mut window, &state, Move::SentenceNext, 2);
    assert_eq!(head_of(&state), (1, 0));
    // Past the last sentence, the message's end, as Vim goes to the end.
    moved(&mut window, &state, Move::SentenceNext, 9);
    assert_eq!(head_of(&state), (1, "Four. Five".len()));
    moved(&mut window, &state, Move::Right, 2);
    // `(` from inside a sentence goes to its start first.
    moved(&mut window, &state, Move::SentenceBack, 1);
    assert_eq!(head_of(&state), (1, "Four. ".len()));
    moved(&mut window, &state, Move::SentenceBack, 2);
    assert_eq!(head_of(&state), (0, "One here. Two there! ".len()));
    moved(&mut window, &state, Move::SentenceBack, 99);
    assert_eq!(head_of(&state), (0, 0));
}

#[test]
fn finds_stay_on_the_source_line_and_repeat_both_ways() {
    let (_app, mut window, state) = reader("<pre>a,b,c,d\nx,y</pre>");
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    let find = |target, forward, till| {
        Move::Find(Find {
            target,
            forward,
            till,
        })
    };
    moved(&mut window, &state, find(',', true, false), 2);
    assert_eq!(head_of(&state), (0, 3));
    moved(&mut window, &state, Move::RepeatFind { reverse: false }, 1);
    assert_eq!(head_of(&state), (0, 5));
    // Nothing more on the line: the head stays, as in Vim.
    moved(&mut window, &state, Move::RepeatFind { reverse: false }, 1);
    assert_eq!(head_of(&state), (0, 5));
    moved(&mut window, &state, Move::RepeatFind { reverse: true }, 1);
    assert_eq!(head_of(&state), (0, 3));
    moved(&mut window, &state, find(',', false, true), 1);
    assert_eq!(head_of(&state), (0, 2));
    // `;` after `T,` looks past the comma right beside the head.
    moved(&mut window, &state, Move::RepeatFind { reverse: false }, 1);
    assert_eq!(head_of(&state), (0, 2));
    assert_eq!(state.text().as_deref(), Some("a,b"));
}

#[test]
fn percent_matches_brackets_and_a_count_goes_that_far_through() {
    let text = "call(a, [b]) {\n  c\n}\nfour\nfive";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::MatchBracket, 1);
    assert_eq!(head_of(&state).1, text.find(')').unwrap());
    moved(&mut window, &state, Move::MatchBracket, 1);
    assert_eq!(head_of(&state).1, text.find('(').unwrap());
    moved(&mut window, &state, Move::Right, 8);
    moved(&mut window, &state, Move::MatchBracket, 1);
    assert_eq!(head_of(&state).1, text.find('}').unwrap());
    // `60%` of five lines is line 3.
    moved(&mut window, &state, Move::Percent, 60);
    assert_eq!(head_of(&state).1, text.find('}').unwrap());
    moved(&mut window, &state, Move::Percent, 100);
    assert_eq!(head_of(&state).1, text.find("five").unwrap());
}

#[test]
fn h_m_and_l_take_lines_on_screen_with_counts() {
    let lines: Vec<String> = (1..=30).map(|n| format!("line {n}")).collect();
    let (_app, mut window, state) = reader(&format!("<pre>{}</pre>", lines.join("\n")));
    redraw(&mut window);
    let leaf = leaf_bounds(&state)[0];
    let line_height = state.0.borrow().leaves[0].line_height;
    // A viewport showing lines 5 to 14 whole, and part of line 4.
    let viewport = Bounds {
        origin: point(px(0.), leaf.top() + line_height * 3.5),
        size: gpui::size(px(4000.), line_height * 10.6),
    };
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    let line_of = |state: &ReaderSelection| {
        let (_, offset) = head_of(state);
        lines.join("\n")[..offset].matches('\n').count() + 1
    };
    state.visual_on_screen(OnScreen::Top, 1, viewport);
    assert_eq!(line_of(&state), 5);
    state.visual_on_screen(OnScreen::Top, 3, viewport);
    assert_eq!(line_of(&state), 7);
    state.visual_on_screen(OnScreen::Bottom, 1, viewport);
    assert_eq!(line_of(&state), 14);
    state.visual_on_screen(OnScreen::Bottom, 99, viewport);
    assert_eq!(line_of(&state), 5);
    state.visual_on_screen(OnScreen::Middle, 1, viewport);
    assert_eq!(line_of(&state), 9);
}

#[test]
fn motions_at_the_message_edges_follow_vim() {
    // `W` past the last word goes to the end.
    let (_app, mut window, state) = reader("<p>Ships</p>");
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::BigNext, 1);
    assert_eq!(state.text().as_deref(), Some("Ships"));
    // `%` carries its count of brackets into the next element.
    let (_app, mut window, state) = reader("<p>(start</p><p>end)</p>");
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::MatchBracket, 1);
    assert_eq!(head_of(&state), (1, 3));
    moved(&mut window, &state, Move::MatchBracket, 1);
    assert_eq!(head_of(&state), (0, 0));
    // Past 100% nothing moves.
    moved(&mut window, &state, Move::Percent, 101);
    assert_eq!(head_of(&state), (0, 0));
}

#[test]
fn a_find_that_fails_keeps_the_column() {
    let text = "1234567890\nabc\n1234567890";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::LineEnd, 1);
    moved(&mut window, &state, Move::Down, 1);
    let find = Find {
        target: 'z',
        forward: true,
        till: false,
    };
    moved(&mut window, &state, Move::Find(find), 1);
    moved(&mut window, &state, Move::Down, 1);
    assert_eq!(
        head_of(&state).1,
        text.len() - 1,
        "still at line ends after `$`"
    );
}

/// Visual mode on one character: leaf `at`'s byte `offset`.
fn place(window: &mut VisualTestContext, state: &ReaderSelection, at: usize, offset: usize) {
    if state.visual().is_some() {
        state.end_visual();
    }
    assert!(state.start_visual("message", whole()));
    redraw(window);
    let mut inner = state.0.borrow_mut();
    let point = inner.point(at, offset);
    let current = inner.current.as_mut().unwrap();
    current.anchor = (point.clone(), point.clone());
    current.head = point;
}

fn object(
    window: &mut VisualTestContext,
    state: &ReaderSelection,
    key: char,
    around: bool,
    count: usize,
) {
    let object = Object::from_key(key).unwrap();
    window.update(|_, _| {
        state.visual_object(object, around, count);
    });
}

#[test]
fn word_objects_select_and_extend() {
    let (_app, mut window, state) = reader("<p>Ships on Monday, from the harbour.</p>");
    place(&mut window, &state, 0, 6);
    object(&mut window, &state, 'w', false, 1);
    assert_eq!(state.text().as_deref(), Some("on"));
    // Again: the blanks after it, then the next word.
    object(&mut window, &state, 'w', false, 2);
    assert_eq!(state.text().as_deref(), Some("on Monday"));
    place(&mut window, &state, 0, 6);
    object(&mut window, &state, 'w', true, 1);
    assert_eq!(state.text().as_deref(), Some("on "));
    place(&mut window, &state, 0, 9);
    object(&mut window, &state, 'W', false, 1);
    assert_eq!(state.text().as_deref(), Some("Monday,"));
    assert_eq!(state.visual(), Some(VisualKind::Char));
}

#[test]
fn sentence_and_paragraph_objects() {
    let (_app, mut window, state) =
        reader("<p>First one. Second one here. Third.</p><p>Next paragraph.</p><p>Last.</p>");
    place(&mut window, &state, 0, "First one. Sec".len());
    object(&mut window, &state, 's', false, 1);
    assert_eq!(state.text().as_deref(), Some("Second one here."));
    place(&mut window, &state, 0, "First one. Sec".len());
    object(&mut window, &state, 's', true, 1);
    assert_eq!(state.text().as_deref(), Some("Second one here. "));
    state.end_visual();
    // `ip` takes whole lines; `2ip` takes the next paragraph too.
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    object(&mut window, &state, 'p', false, 2);
    assert_eq!(state.visual(), Some(VisualKind::Line));
    assert_eq!(
        state.text().as_deref(),
        Some("First one. Second one here. Third.\n\nNext paragraph.")
    );
    // Again: extends by the next paragraph.
    object(&mut window, &state, 'p', false, 1);
    assert!(state.text().unwrap().ends_with("\n\nLast."));
}

#[test]
fn a_paragraph_object_inside_a_code_block_stops_at_blank_lines() {
    let (_app, mut window, state) = reader("<pre>one\ntwo\n\nthree\n\nfour</pre>");
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    object(&mut window, &state, 'p', false, 1);
    assert_eq!(state.text().as_deref(), Some("one\ntwo"));
    state.end_visual();
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    object(&mut window, &state, 'p', true, 1);
    assert_eq!(state.text().as_deref(), Some("one\ntwo\n\n"));
}

#[test]
fn quote_objects_take_straight_and_curly_quotes_on_the_line() {
    let (_app, mut window, state) =
        reader("<p>She said “meet at the pier” and \"bring lanterns\" too.</p>");
    place(&mut window, &state, 0, "She said “me".len());
    object(&mut window, &state, '"', false, 1);
    assert_eq!(state.text().as_deref(), Some("meet at the pier"));
    // Again: with the quotes, and no blanks, as Vim's repeated `i"`.
    object(&mut window, &state, '"', false, 1);
    assert_eq!(state.text().as_deref(), Some("“meet at the pier”"));
    // Before the quotes: the first pair after the head.
    place(&mut window, &state, 0, 0);
    object(&mut window, &state, '"', true, 1);
    assert_eq!(state.text().as_deref(), Some("“meet at the pier” "));
}

#[test]
fn bracket_objects_nest_grow_and_cross_elements() {
    let (_app, mut window, state) = reader("<pre>call(a, [b, (cd)], d) end</pre>");
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    let text = "call(a, [b, (cd)], d) end";
    place(&mut window, &state, 0, text.find("(cd)").unwrap() + 1);
    object(&mut window, &state, '(', false, 1);
    assert_eq!(state.text().as_deref(), Some("cd"));
    // Again: the next pair out.
    object(&mut window, &state, '(', false, 1);
    assert_eq!(state.text().as_deref(), Some("a, [b, (cd)], d"));
    place(&mut window, &state, 0, text.find('b').unwrap());
    object(&mut window, &state, ']', true, 1);
    assert_eq!(state.text().as_deref(), Some("[b, (cd)]"));
    place(&mut window, &state, 0, text.find('b').unwrap());
    object(&mut window, &state, 'b', true, 1);
    assert_eq!(state.text().as_deref(), Some("(a, [b, (cd)], d)"));
    // Outside any pair nothing is selected and the selection stays.
    place(&mut window, &state, 0, 0);
    object(&mut window, &state, '{', false, 1);
    assert_eq!(state.text().as_deref(), Some("c"));
    // Across paragraphs.
    let (_app, mut window, state) = reader("<p>(start here</p><p>end) after</p>");
    place(&mut window, &state, 0, 2);
    object(&mut window, &state, '(', false, 1);
    assert_eq!(state.text().as_deref(), Some("start here\n\nend"));
}

#[test]
fn a_text_ending_in_a_break_has_no_empty_line_after_it() {
    assert_eq!(source_line("a\nb\n", 4), 2..3);
    let text = "one\ntwo\n";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre><p>After.</p>"));
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    let texts = state.leaf_texts();
    let after = texts.iter().position(|text| text == "After.").unwrap();
    // `j` from "two" goes on to the next element, not an empty line.
    moved(&mut window, &state, Move::Down, 1);
    moved(&mut window, &state, Move::Down, 1);
    assert_eq!(head_of(&state).0, after);
    // Line 3 is "After.", not an empty line at the end of the code.
    moved(&mut window, &state, Move::ToLine, 3);
    assert_eq!(head_of(&state), (after, 0));
    // `k` comes back to "two", and `G` goes to "After.".
    moved(&mut window, &state, Move::Up, 1);
    assert_eq!(head_of(&state), (0, "one\n".len()));
    moved(&mut window, &state, Move::MessageEnd, 1);
    assert_eq!(head_of(&state).0, after);
}

#[test]
fn a_motion_naming_a_column_sets_it_even_where_the_head_is() {
    // `$` on "a", then `0` (no move): the next `j` keeps column 0.
    let (_app, mut window, state) = reader("<pre>a\nbc</pre>");
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::LineEnd, 1);
    moved(&mut window, &state, Move::LineStart, 1);
    moved(&mut window, &state, Move::Down, 1);
    assert_eq!(head_of(&state).1, 2);
}

#[test]
fn j_from_a_short_cell_moves_on_past_a_wrapped_cell_beside_it() {
    let long = "word ".repeat(30);
    let (_app, mut window, state) = reader(&format!(
        "<table><tr><td>Hi</td><td>{}<br></td></tr></table><p>After.</p>",
        long.trim_end()
    ));
    window.simulate_resize(gpui::size(px(320.), px(900.)));
    redraw(&mut window);
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::Down, 1);
    let texts = state.leaf_texts();
    assert_eq!(texts[head_of(&state).0], "After.");
}

#[test]
fn a_motion_that_cannot_move_keeps_the_line_end_column() {
    let text = "1234567890\nabc";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::LineEnd, 1);
    moved(&mut window, &state, Move::Down, 1);
    // On the message's last character no word or sentence motion moves.
    moved(&mut window, &state, Move::WordEnd, 1);
    moved(&mut window, &state, Move::SentenceNext, 1);
    // `k` still keeps to the line's end after `$`, not the column of "c".
    moved(&mut window, &state, Move::Up, 1);
    assert_eq!(head_of(&state).1, text.find('\n').unwrap() - 1);
}

#[test]
fn objects_follow_vim_in_direction_units_and_kind() {
    // `$v4h2iw` extends back by a blank and a word.
    let text = "one two three";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
    place(&mut window, &state, 0, text.len() - 1);
    moved(&mut window, &state, Move::Left, 4);
    object(&mut window, &state, 'w', false, 2);
    assert_eq!(state.text().as_deref(), Some("two three"));
    // `Viw` is characterwise.
    place(&mut window, &state, 0, 1);
    state.set_visual_kind(VisualKind::Line);
    object(&mut window, &state, 'w', false, 1);
    assert_eq!(state.visual(), Some(VisualKind::Char));
    assert_eq!(state.text().as_deref(), Some("one"));
    // `isis` steps over the blanks between sentences.
    let text = "One. Two. Three.";
    let (_app, mut window, state) = reader(&format!("<p>{text}</p>"));
    place(&mut window, &state, 0, 0);
    object(&mut window, &state, 's', false, 1);
    object(&mut window, &state, 's', false, 1);
    assert_eq!(state.text().as_deref(), Some("One. "));
    // `ipip` adds the blank line after the paragraph.
    let (_app, mut window, state) = reader("<pre>one\ntwo\n\nthree</pre>");
    place(&mut window, &state, 0, 0);
    object(&mut window, &state, 'p', false, 1);
    object(&mut window, &state, 'p', false, 1);
    assert_eq!(state.text().as_deref(), Some("one\ntwo\n\n"));
    // An empty pair has nothing inside: no object.
    let (_app, mut window, state) = reader("<pre>(())</pre>");
    place(&mut window, &state, 0, 1);
    object(&mut window, &state, '(', false, 1);
    assert_eq!(state.text().as_deref(), Some("("));
    // A contraction before the quotes does not throw off the pair, and a
    // count takes the quotes.
    let text = "it's 'hi' now.";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
    place(&mut window, &state, 0, text.find("hi").unwrap());
    object(&mut window, &state, '\'', false, 1);
    assert_eq!(state.text().as_deref(), Some("hi"));
    place(&mut window, &state, 0, text.find("hi").unwrap());
    object(&mut window, &state, '\'', false, 2);
    assert_eq!(state.text().as_deref(), Some("'hi'"));
}

#[test]
fn objects_at_line_edges_counts_and_anchors_follow_vim() {
    // A quote object from a line's break neither panics nor selects.
    let (_app, mut window, state) = reader("<pre>abc\nxyz</pre>");
    place(&mut window, &state, 0, 3);
    object(&mut window, &state, '"', false, 1);
    assert_eq!(state.text().as_deref(), Some("\n"));
    // `aw` takes no blanks from the next line, and `3aw` none before.
    let (_app, mut window, state) = reader("<pre>one\n  two</pre>");
    place(&mut window, &state, 0, 0);
    object(&mut window, &state, 'w', true, 1);
    assert_eq!(state.text().as_deref(), Some("one"));
    let (_app, mut window, state) = reader("<pre>   one two three</pre>");
    place(&mut window, &state, 0, 3);
    object(&mut window, &state, 'w', true, 3);
    assert_eq!(state.text().as_deref(), Some("one two three"));
    // A count takes an empty pair's outer pair, and quotes around nothing.
    let (_app, mut window, state) = reader("<pre>(()) say \"\" now</pre>");
    place(&mut window, &state, 0, 1);
    object(&mut window, &state, '(', false, 2);
    assert_eq!(state.text().as_deref(), Some("()"));
    place(&mut window, &state, 0, "(()) say ".len());
    object(&mut window, &state, '"', false, 2);
    assert_eq!(state.text().as_deref(), Some("\"\""));
    // From the closing quote back, the anchor on it stays.
    let (_app, mut window, state) = reader("<pre>x \"abc\" y</pre>");
    place(&mut window, &state, 0, "x \"abc".len());
    moved(&mut window, &state, Move::Left, 1);
    object(&mut window, &state, '"', false, 1);
    assert_eq!(state.text().as_deref(), Some("abc\""));
}

#[test]
fn v_starts_where_a_yank_or_a_click_left_the_cursor() {
    let text = "one two three";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
    place(&mut window, &state, 0, 4);
    moved(&mut window, &state, Move::WordEnd, 1);
    assert_eq!(state.text().as_deref(), Some("two"));
    // A yank puts the cursor at the selection's start.
    state.end_visual_yanked();
    redraw(&mut window);
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    assert_eq!(head_of(&state), (0, 4));
    // `Esc` leaves it at the head.
    moved(&mut window, &state, Move::WordEnd, 1);
    state.end_visual();
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    assert_eq!(head_of(&state), (0, 6));
    state.end_visual();
    // A click puts it where it lands.
    let leaf = leaf_bounds(&state)[0];
    let x = x_of(&mut window, &state, 0, 9);
    click(&mut window, point(x + px(1.), leaf.top() + px(4.)), 1);
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    assert_eq!(head_of(&state), (0, 9));
}

#[test]
fn v_starts_on_a_cursor_line_the_view_cuts_into() {
    // The usual clipped line at the bottom (or top) of the reader: `v`
    // starts on the cursor there, not on the first line in view (#595).
    let text = "one\ntwo\nthree\nfour";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
    let third = text.find("three").unwrap();
    place(&mut window, &state, 0, third + 2);
    state.end_visual();
    redraw(&mut window);
    let leaf = leaf_bounds(&state)[0];
    let line = state.0.borrow().leaves[0].line_height;
    let line_top = leaf.top() + line * 2.;
    for (top, bottom) in [
        // Cut off at the bottom: half the line shows.
        (leaf.top(), line_top + line / 2.),
        // Cut off at the top.
        (line_top + line / 2., leaf.bottom() + line),
    ] {
        let viewport = Bounds::from_corners(point(px(0.), top), point(px(4000.), bottom));
        assert!(state.start_visual("message", viewport));
        redraw(&mut window);
        assert_eq!(
            head_of(&state),
            (0, third + 2),
            "view {top:?} to {bottom:?}"
        );
        state.end_visual();
        redraw(&mut window);
    }
    // A cursor line out of view above still starts on the first line shown.
    let viewport = Bounds::from_corners(
        point(px(0.), line_top + line),
        point(px(4000.), leaf.bottom() + line),
    );
    assert!(state.start_visual("message", viewport));
    redraw(&mut window);
    assert_eq!(head_of(&state), (0, text.find("four").unwrap()));
}

#[test]
fn quote_and_bracket_objects_match_vim_9_1() {
    // Each case was checked against Vim 9.1 (`vim -Nu NONE`).
    let text = "say \"one\" and \"two\"";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
    let at = |needle: &str| text.find(needle).unwrap();
    let cases: [(usize, bool, &str); 6] = [
        // Between pairs: the text between the nearest quotes.
        (at("and"), false, " and "),
        (at("and"), true, "\" and \""),
        // On a quote: pairs counted from the line's start.
        (at("\" and"), false, "one"),
        // Before any quote, and inside the last pair.
        (0, false, "one"),
        (at("two"), false, "two"),
        (text.len() - 1, false, "two"),
    ];
    for (offset, around, copied) in cases {
        place(&mut window, &state, 0, offset);
        object(&mut window, &state, '"', around, 1);
        assert_eq!(
            state.text().as_deref(),
            Some(copied),
            "at {offset}, around {around}"
        );
    }
    // After an apostrophe, Vim's count from the line's start pairs it.
    let line = "it's 'hi' now.";
    let quote =
        |offset| text_motion::quote_object(line, 0..line.len(), offset, '\'', (false, false));
    assert_eq!(quote(line.find(" '").unwrap() + 1), Some(3..5));
    assert_eq!(quote(line.find("' ").unwrap()), None);
    assert_eq!(quote(line.find('h').unwrap()), Some(6..8));
    // Curly quotes, which Vim lacks: an opener and the next closer.
    let line = "say “one” and “two”";
    let at = |needle: &str| line.find(needle).unwrap();
    let curly =
        |offset| text_motion::quote_object(line, 0..line.len(), offset, '"', (false, false));
    let two = at("two")..at("two") + 3;
    assert_eq!(curly(at("and")), Some(two.clone()));
    assert_eq!(curly(at("”")), Some(at("one")..at("one") + 3));
    assert_eq!(curly(at("“two")), Some(two.clone()));
    assert_eq!(curly(0), Some(at("one")..at("one") + 3));
    assert_eq!(curly(line.len() - "”".len()), Some(two));
    // A closer between letters is an apostrophe.
    let line = "say ‘it’s fine’ now";
    let inside = text_motion::quote_object(
        line,
        0..line.len(),
        line.find("fine").unwrap(),
        '\'',
        (false, false),
    );
    assert_eq!(inside.map(|range| &line[range]), Some("it’s fine"));
    // Brackets: inside, or else the first pair after the head on its line.
    let text = "x (a) y (b) z";
    let (_app, mut window, state) = reader(&format!("<pre>{text}</pre>"));
    place(&mut window, &state, 0, 0);
    object(&mut window, &state, '(', false, 1);
    assert_eq!(state.text().as_deref(), Some("a"));
    place(&mut window, &state, 0, text.find('y').unwrap());
    object(&mut window, &state, '(', true, 1);
    assert_eq!(state.text().as_deref(), Some("(b)"));
    // After the last pair: no object, and the selection stays.
    place(&mut window, &state, 0, text.len() - 1);
    object(&mut window, &state, '(', false, 1);
    assert_eq!(state.text().as_deref(), Some("z"));
}

#[test]
fn final_round_edges_match_vim_9_1() {
    // A caret past the line's end: no panic.
    let line = "abc";
    assert_eq!(
        text_motion::quote_object(line, 0..3, 4, '"', (false, false)),
        None
    );
    // `vlY` on one line: the cursor goes to the line's start.
    let (_app, mut window, state) = reader("<pre>one two</pre>");
    place(&mut window, &state, 0, 4);
    moved(&mut window, &state, Move::Right, 1);
    state.set_visual_kind(VisualKind::Line);
    state.end_visual_yanked();
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    assert_eq!(head_of(&state), (0, 0));
    // `vhi(` from the closing bracket: just the inside.
    let (_app, mut window, state) = reader("<pre>x (abcd) y</pre>");
    place(&mut window, &state, 0, "x (abcd".len());
    moved(&mut window, &state, Move::Left, 1);
    object(&mut window, &state, '(', false, 1);
    assert_eq!(state.text().as_deref(), Some("abcd"));
    // `vhaw` back from "w": the blanks take the word across the break.
    let (_app, mut window, state) = reader("<pre>one\n  two</pre>");
    place(&mut window, &state, 0, "one\n  t".len());
    moved(&mut window, &state, Move::Left, 1);
    object(&mut window, &state, 'w', true, 1);
    assert_eq!(state.text().as_deref(), Some("one\n  tw"));
}

#[test]
fn counted_sentences_scan_their_element_once() {
    let text = "Word. ".repeat(20_000);
    let (_app, mut window, state) = reader(&format!("<p>{}</p>", text.trim_end()));
    place(&mut window, &state, 0, 0);
    object(&mut window, &state, 's', true, 10_000);
    assert_eq!(
        state.text().map(|text| text.len()),
        Some(10_000 * "Word. ".len())
    );
}

#[test]
fn gv_with_nothing_to_reselect_is_a_miss() {
    let (_app, mut window, state) = reader("<p>Ships on Monday.</p>");
    assert!(!state.start_visual_as("message", whole(), VisualStart::Reselect));
    // A click ends visual mode and `gv` brings the selection back.
    assert!(state.start_visual("message", whole()));
    redraw(&mut window);
    moved(&mut window, &state, Move::WordEnd, 1);
    let leaf = leaf_bounds(&state)[0];
    click(
        &mut window,
        point(leaf.right() - px(2.), leaf.top() + px(4.)),
        1,
    );
    assert_eq!(state.visual(), None);
    assert!(state.start_visual_as("message", whole(), VisualStart::Reselect));
    redraw(&mut window);
    assert_eq!(state.text().as_deref(), Some("Ships"));
}

#[test]
fn v_from_the_start_selects_the_line_at_once() {
    let (_app, mut window, state) = reader("<p>First line<br>second line</p>");
    assert!(state.start_visual_as("message", whole(), VisualStart::Line));
    redraw(&mut window);
    assert_eq!(state.visual(), Some(VisualKind::Line));
    assert_eq!(state.text().as_deref(), Some("First line"));
}

#[test]
fn a_count_past_the_last_line_still_reports_where_the_head_is() {
    let (_app, mut window, state) = reader("<p>One.</p><p>Two.</p><p>Three.</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let last = leaf_bounds(&state)[2];
    let line = window.update(|window, _| state.visual_move(Move::Down, 999, window));
    assert_eq!(line.map(|line| line.top()), Some(last.top()));
    assert!(state.text().unwrap().ends_with("\n\nT"));
}

#[test]
fn a_backward_drag_carries_into_visual_mode_with_both_ends_on_characters() {
    let (_app, mut window, state) = reader("<p>Ships on Monday from the harbour.</p>");
    let leaf = leaf_bounds(&state)[0];
    let y = leaf.top() + px(4.);
    let from = point(x_of(&mut window, &state, 0, 5), y);
    drag(&mut window, from, point(leaf.left(), y));
    assert_eq!(state.text().as_deref(), Some("Ships"));
    assert!(state.start_visual("message", whole()));
    assert_eq!(state.text().as_deref(), Some("Ships"));
    // The head is on "S" and the anchor on the last "s": past it, the
    // selection turns round rather than going empty.
    moved(&mut window, &state, Move::Right, 4);
    assert_eq!(state.text().as_deref(), Some("s"));
    moved(&mut window, &state, Move::Right, 1);
    assert_eq!(state.text().as_deref(), Some("s "));
}

#[test]
fn the_column_for_j_and_k_is_the_glyph_of_the_head_in_mixed_direction_text() {
    // "abc אבג def": the Hebrew run shows reversed, ג ב א, each 10 px.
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
    assert_eq!(visual::glyph_edges(&spans, 4), Some((px(60.), px(70.))));
    assert_eq!(visual::glyph_edges(&spans, 8), Some((px(40.), px(50.))));
    assert_eq!(visual::glyph_edges(&spans, 1), Some((px(10.), px(20.))));
}

struct Collapsible {
    doc: StyledDocument,
    state: ReaderSelection,
    shown: Rc<Cell<bool>>,
}

impl gpui::Render for Collapsible {
    fn render(&mut self, window: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        let palette = ThemeKind::Light.palette();
        let markers = ListMarkerFont::new(window, window.text_style(), None);
        let gallery = ImageGallery::default();
        let body = if self.shown.get() {
            document_column(&self.doc, &palette, false, &gallery, 360., &markers).into_any_element()
        } else {
            div().h(px(24.)).into_any_element()
        };
        div().size_full().p(px(20.)).child(Scope::new(
            self.state.clone(),
            group("message", body).into_any_element(),
            (Instant::now(), Motion::new(false)),
            0x99bbff,
            None,
        ))
    }
}

#[test]
fn visual_mode_ends_when_its_message_collapses() {
    let mut app = TestAppContext::single();
    let state = ReaderSelection::default();
    let shown = Rc::new(Cell::new(true));
    let (shared, toggle) = (state.clone(), shown.clone());
    let window = app.add_window(move |_, _| Collapsible {
        doc: html_to_document("<p>Ships on Monday.</p>"),
        state: shared,
        shown: toggle,
    });
    let mut window = VisualTestContext::from_window(window.into(), &app);
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert!(state.start_visual("message", whole()));
    assert_eq!(state.visual(), Some(VisualKind::Char));
    shown.set(false);
    window.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    assert_eq!(state.visual(), None);
    assert_eq!(state.text(), None);
}

#[test]
fn a_visual_start_before_the_text_is_drawn_waits_and_reports_a_miss() {
    let mut app = TestAppContext::single();
    let state = ReaderSelection::default();
    let shown = Rc::new(Cell::new(false));
    let (shared, toggle) = (state.clone(), shown.clone());
    let window = app.add_window(move |_, _| Collapsible {
        doc: html_to_document("<p>Ships on Monday.</p>"),
        state: shared,
        shown: toggle,
    });
    let mut window = VisualTestContext::from_window(window.into(), &app);
    window.update(|window, cx| window.draw(cx).clear(cx));
    // Nothing drawn yet: the request waits rather than failing.
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    assert_eq!(state.visual(), None);
    assert!(state.take_visual_missed().is_none());
    shown.set(true);
    window.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    assert_eq!(state.visual(), Some(VisualKind::Char));
    assert_eq!(state.text().as_deref(), Some("S"));
    // A message with no text of its own is a miss, once.
    state.end_visual();
    assert!(state.start_visual("elsewhere", whole()));
    let mut misses = 0;
    for _ in 0..6 {
        window.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        misses += usize::from(state.take_visual_missed().is_some());
    }
    assert_eq!(state.visual(), None);
    assert_eq!(misses, 1);
}

#[test]
fn a_drag_in_visual_mode_replaces_the_selection_and_stays_in_it() {
    let (_app, mut window, state) = reader("<p>Ships on Monday from the harbour.</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let leaf = leaf_bounds(&state)[0];
    let y = leaf.top() + px(4.);
    let from = point(x_of(&mut window, &state, 0, 9), y);
    let to = point(x_of(&mut window, &state, 0, 15), y);
    drag(&mut window, from, to);
    assert_eq!(state.visual(), Some(VisualKind::Char));
    assert_eq!(state.text().as_deref(), Some("Monday"));
    // The head sits on the last character: one more takes the space.
    moved(&mut window, &state, Move::Right, 1);
    assert_eq!(state.text().as_deref(), Some("Monday "));
}

#[test]
fn j_and_k_in_a_table_move_down_the_column_not_across_the_row() {
    let (_app, mut window, state) = reader(
        "<table><tr><td>North</td><td>Rafa</td></tr>\
         <tr><td>South</td><td>Dee</td></tr></table>",
    );
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text().as_deref(), Some("N"));
    moved(&mut window, &state, Move::Down, 1);
    // From "North" down to "South", not across to "Rafa". The range runs
    // in reading order, so the copy takes the rest of the first row.
    assert_eq!(state.text().as_deref(), Some("North\tRafa\nS"));
    moved(&mut window, &state, Move::Up, 1);
    assert_eq!(state.text().as_deref(), Some("N"));
}

#[test]
fn paragraph_back_skips_a_run_of_blank_lines() {
    let (_app, mut window, state) = reader("<pre>First\n\n\n\nSecond</pre>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    moved(&mut window, &state, Move::ParagraphNext, 1);
    assert!(state.text().unwrap().ends_with('S'));
    moved(&mut window, &state, Move::ParagraphBack, 1);
    assert_eq!(state.text().as_deref(), Some("F"));
    // Blank lines at the end of the element before count as the gap too.
    let (_app, mut window, state) = reader("<pre>First\n\n\n </pre><p>Second</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    moved(&mut window, &state, Move::ParagraphNext, 1);
    assert!(state.text().unwrap().ends_with('S'));
    moved(&mut window, &state, Move::ParagraphBack, 1);
    assert_eq!(state.text().as_deref(), Some("F"));
}

#[test]
fn a_visual_start_on_a_message_with_no_text_is_a_miss_after_a_few_frames() {
    let mut app = TestAppContext::single();
    let state = ReaderSelection::default();
    let shown = Rc::new(Cell::new(false));
    let (shared, toggle) = (state.clone(), shown.clone());
    let window = app.add_window(move |_, _| Collapsible {
        doc: html_to_document("<p>Never drawn.</p>"),
        state: shared,
        shown: toggle,
    });
    let mut window = VisualTestContext::from_window(window.into(), &app);
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert!(state.start_visual("message", whole()));
    let mut missed = false;
    for _ in 0..6 {
        window.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        missed |= state.take_visual_missed().is_some();
    }
    assert!(missed);
    assert_eq!(state.visual(), None);
}

#[test]
fn after_dollar_j_and_k_keep_to_the_ends_of_lines() {
    let (_app, mut window, state) =
        reader("<p>A longer first line.</p><p>Short.</p><p>The third one here.</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    moved(&mut window, &state, Move::LineEnd, 1);
    moved(&mut window, &state, Move::Down, 2);
    assert!(state.text().unwrap().ends_with("The third one here."));
    // Any other motion lets go of the line ends.
    moved(&mut window, &state, Move::LineStart, 1);
    moved(&mut window, &state, Move::Up, 1);
    assert!(state.text().unwrap().ends_with("\n\nS"));
}

#[test]
fn the_head_mark_sits_on_the_end_that_moves_and_o_swaps_it() {
    let (_app, mut window, state) = reader("<p>Ships on Monday.</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let mark = |state: &ReaderSelection| {
        let state = state.0.borrow();
        state.head_mark(0).map(|(range, after, _)| (range, after))
    };
    assert_eq!(mark(&state), Some((0..1, true)));
    moved(&mut window, &state, Move::WordNext, 1);
    assert_eq!(mark(&state), Some((6..7, true)));
    moved(&mut window, &state, Move::SwapEnds, 1);
    // The head is back on "S", before the anchor: the mark goes before it.
    assert_eq!(mark(&state), Some((0..1, false)));
    state.end_visual();
    assert_eq!(mark(&state), None);
}

#[test]
fn v_starts_on_a_line_the_viewport_cuts_into() {
    let (_app, mut window, state) = reader(&format!("<p>{}</p>", "word ".repeat(80)));
    window.simulate_resize(gpui::size(px(240.), px(600.)));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let leaf = leaf_bounds(&state)[0];
    // The first line shows all but its top pixel.
    let viewport = Bounds {
        origin: point(leaf.left(), leaf.top() + px(1.)),
        size: gpui::size(leaf.size.width, px(300.)),
    };
    assert!(state.start_visual("message", viewport));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text().as_deref(), Some("w"));
    // On the first line, not the one below it.
    assert_eq!(state.head_line().map(|line| line.top()), Some(leaf.top()));
}

#[test]
fn v_on_a_message_scrolled_out_of_view_starts_on_its_nearest_line() {
    let (_app, mut window, state) = reader("<p>First one.</p><p>Second one.</p>");
    let leaves = leaf_bounds(&state);
    let below = Bounds {
        origin: point(px(0.), leaves[1].bottom() + px(200.)),
        size: gpui::size(px(4000.), px(300.)),
    };
    // Scrolled past it: the nearest line is its last.
    assert!(state.start_visual("message", below));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.visual(), Some(VisualKind::Char));
    assert_eq!(state.text().as_deref(), Some("S"));
    let line = state.head_line().unwrap();
    assert_eq!(line.top(), leaves[1].top());
    state.end_visual();
    // Not yet reached: the nearest line is its first.
    let above = Bounds {
        origin: point(px(0.), leaves[0].top() - px(500.)),
        size: gpui::size(px(4000.), px(300.)),
    };
    assert!(state.start_visual("message", above));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text().as_deref(), Some("F"));
    assert!(state.take_visual_missed().is_none());
}

#[test]
fn paragraph_next_skips_lines_of_only_spaces() {
    // A line of just a tab, as a code block keeps it.
    let (_app, mut window, state) = reader("<pre>First\n\n\t\nSecond</pre>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    moved(&mut window, &state, Move::ParagraphNext, 1);
    assert!(state.text().unwrap().ends_with('S'), "{:?}", state.text());
    // A code block that ends in blank lines moves on to the next element.
    let (_app, mut window, state) = reader("<pre>First\n\n\n </pre><p>Second</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    moved(&mut window, &state, Move::ParagraphNext, 1);
    assert!(state.text().unwrap().ends_with('S'), "{:?}", state.text());
}

#[test]
fn v_with_the_viewport_between_paragraphs_starts_on_the_nearer_line() {
    let (_app, mut window, state) = reader("<p>First one.</p><p>Second one.</p><p>Third one.</p>");
    let leaves = leaf_bounds(&state);
    // A sliver just above the third paragraph, touching none of the text.
    let between = Bounds {
        origin: point(px(0.), leaves[2].top() - px(3.)),
        size: gpui::size(px(4000.), px(2.)),
    };
    assert!(between.bottom() <= leaves[2].top() && between.top() >= leaves[1].bottom());
    assert!(state.start_visual("message", between));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        state.head_line().map(|line| line.top()),
        Some(leaves[2].top())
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
                css_width: if wide { 800. } else { 240. },
                wide,
                clipped: false,
                document_height: 220.,
                resume_heading: None,
                last_row_color: None,
                links: Arc::new([
                    WebLink {
                        href: TARGET.into(),
                        label: "Café".into(),
                        rects: vec![[400., 20., 56., 24.]],
                    },
                    WebLink {
                        href: "https://example.test/logo".into(),
                        label: "Logo".into(),
                        rects: vec![[620., 20., 60., 24.]],
                    },
                ]),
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
                remote_rasters: Arc::default(),
                scroll_anchors: Arc::default(),
            },
        }
    });
    let mut window = VisualTestContext::from_window(handle.into(), &app);
    window.update(|window, cx| window.draw(cx).clear(cx));
    let body = leaf_bounds(&state)[0];
    let scale = f32::from(body.size.width) / 800.;
    let at = |x, y| body.origin + point(px(x) * scale, px(y) * scale);
    let start = at(405., 32.);
    let end = at(568., 77.);
    right_click(&mut window, at(644., 32.));
    let (menu, _) = state
        .menu_frame(Instant::now(), Motion::new(false))
        .open
        .unwrap();
    assert_eq!(menu.link.as_deref(), Some("https://example.test/logo"));
    assert!(
        !menu.has_text,
        "a link can have geometry without selectable text"
    );
    let links = handle
        .update(&mut app, |reader, _, cx| {
            cx.notify();
            std::mem::take(&mut reader.picture.links)
        })
        .unwrap();
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        !state.menu_open(),
        "a menu closes when its only link is gone"
    );
    handle
        .update(&mut app, |reader, _, cx| {
            reader.picture.links = links;
            cx.notify();
        })
        .unwrap();
    window.update(|window, cx| window.draw(cx).clear(cx));
    right_click(&mut window, start);
    let (menu, _) = state
        .menu_frame(Instant::now(), Motion::new(false))
        .open
        .unwrap();
    assert_eq!(menu.link.as_deref(), Some(TARGET));
    assert!(menu.has_text);
    assert_eq!(state.text().as_deref(), Some("Café"));
    state.clear();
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
    // Visual mode walks native lines only: web view text keeps to the
    // mouse, and `v` leaves its selection alone rather than failing on it.
    assert!(!state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.visual(), None);
    assert_eq!(state.text().as_deref(), Some("tracking"));
    click(&mut window, at(480., 32.), 3);
    assert_eq!(state.text().as_deref(), Some("Café tracking"));
    click(&mut window, at(315., 32.), 2);
    assert_eq!(state.text(), None, "blank paper does not start a selection");

    click(&mut window, start, 1);
    window.update(|_, cx| assert_eq!(cx.global::<OpenedLinks>().0[0].as_ref(), TARGET));
}

/// One message holding native paragraphs and a web view snapshot with
/// "Web words", as a mixed body could.
fn mixed_reader() -> (TestAppContext, VisualTestContext, ReaderSelection) {
    use crate::render::{
        web_snapshot,
        webview::{Snapshot, SnapshotText},
    };
    use std::sync::Arc;

    // One message holding native text and a web snapshot, as a mixed body
    // could.
    struct Mixed {
        doc: StyledDocument,
        state: ReaderSelection,
        picture: Snapshot,
        gallery: ImageGallery,
    }

    impl gpui::Render for Mixed {
        fn render(&mut self, window: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let palette = ThemeKind::Light.palette();
            let markers = ListMarkerFont::new(window, window.text_style(), None);
            let native = document_column(&self.doc, &palette, false, &self.gallery, 360., &markers);
            let web = web_snapshot(
                &self.picture,
                240.,
                0xffffff,
                0x222222,
                Some(("message", 0x2244cc)),
                None,
                (300., None),
            );
            let body = div().flex().flex_col().child(native).child(web);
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
    let handle = app.add_window(move |_, _| Mixed {
        doc: html_to_document("<p>Native first line.</p><p>Native second line.</p>"),
        state: shared,
        gallery: ImageGallery::default(),
        picture: Snapshot {
            image: Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                image::Frame::new(image::RgbaImage::new(2, 2))
            ])),
            width: 800.,
            height: 220.,
            css_width: 240.,
            wide: false,
            clipped: false,
            document_height: 220.,
            resume_heading: None,
            last_row_color: None,
            links: Arc::new([]),
            text: Some(Arc::new(SnapshotText::fixture(
                r#"[{"quote":0,"list":0,"line":false,"runs":[
                    {"before":"","text":"Web","rects":[[400,20,56,24]],"rtl":false},
                    {"before":" ","text":"words","rects":[[462,20,100,24]],"rtl":false}
                ]}]"#,
            ))),
            fallback_links: Arc::new([]),
            remote_rasters: Arc::default(),
            scroll_anchors: Arc::default(),
        },
    });
    let mut window = VisualTestContext::from_window(handle.into(), &app);
    window.update(|window, cx| window.draw(cx).clear(cx));
    (app, window, state)
}

#[test]
fn shift_click_from_visual_lines_into_web_text_does_not_panic() {
    let (_app, mut window, state) = mixed_reader();
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    state.set_visual_kind(VisualKind::Line);
    assert_eq!(state.text().as_deref(), Some("Native first line."));
    let web = {
        let state = state.0.borrow();
        state
            .leaves
            .iter()
            .find(|leaf| !leaf.keyed())
            .map(|leaf| leaf.bounds)
            .expect("the snapshot registers its text")
    };
    // On "words": its rectangle's middle in the page, scaled to the width
    // the snapshot is drawn at.
    let scale = web.size.width / px(800.);
    let on_web = point(web.left() + px(512.) * scale, web.top() + px(32.) * scale);
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: on_web,
        modifiers: Modifiers::shift(),
        click_count: 1,
        first_mouse: false,
    });
    window.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: on_web,
        modifiers: Modifiers::shift(),
        click_count: 1,
    });
    window.update(|window, cx| window.draw(cx).clear(cx));
    // Visual mode ends, the selection runs from the native text into the
    // web text, and nothing asked a snapshot for lines it does not have.
    assert_eq!(state.visual(), None);
    let text = state.text().unwrap();
    assert!(text.starts_with("Native first line."), "{text:?}");
    assert!(text.contains("Native second line."), "{text:?}");
    assert!(text.contains("Web"), "{text:?}");
}

#[test]
fn shift_click_before_a_visual_anchor_keeps_the_anchor_character() {
    let (_app, mut window, state) = reader("<p>ABCDE</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    // Anchor on "C", head on "A".
    moved(&mut window, &state, Move::Right, 2);
    moved(&mut window, &state, Move::SwapEnds, 1);
    moved(&mut window, &state, Move::Left, 2);
    assert_eq!(state.text().as_deref(), Some("ABC"));
    let leaf = leaf_bounds(&state)[0];
    let y = leaf.top() + px(4.);
    let before_b = point(x_of(&mut window, &state, 0, 1), y);
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: before_b,
        modifiers: Modifiers::shift(),
        click_count: 1,
        first_mouse: false,
    });
    window.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: before_b,
        modifiers: Modifiers::shift(),
        click_count: 1,
    });
    // "C", the anchor's character, stays.
    assert_eq!(state.text().as_deref(), Some("BC"));
}

#[test]
fn a_visual_start_that_waited_for_its_text_asks_to_be_revealed_once() {
    let mut app = TestAppContext::single();
    let state = ReaderSelection::default();
    let shown = Rc::new(Cell::new(false));
    let (shared, toggle) = (state.clone(), shown.clone());
    let window = app.add_window(move |_, _| Collapsible {
        doc: html_to_document("<p>Ships on Monday.</p>"),
        state: shared,
        shown: toggle,
    });
    let mut window = VisualTestContext::from_window(window.into(), &app);
    window.update(|window, cx| window.draw(cx).clear(cx));
    // Nothing drawn yet: the start waits for the text.
    assert!(state.start_visual("message", whole()));
    shown.set(true);
    window.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    assert_eq!(state.visual(), Some(VisualKind::Char));
    assert!(state.take_visual_reveal());
    assert!(!state.take_visual_reveal());
    // A start on text already drawn glides at once and asks for nothing.
    state.end_visual();
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert!(!state.take_visual_reveal());
}

#[test]
fn a_reply_keeps_the_quote_depth_of_a_selection_inside_quoted_history() {
    let (_app, mut window, state) =
        reader("<p>Yes.</p><blockquote><p>Can you send the rota?</p></blockquote>");
    let quoted = leaf_bounds(&state)[1];
    let viewport = Bounds {
        origin: quoted.origin,
        size: gpui::size(quoted.size.width, quoted.size.height),
    };
    assert!(state.start_visual("message", viewport));
    window.update(|window, cx| window.draw(cx).clear(cx));
    moved(&mut window, &state, Move::WordEnd, 1);
    // A copy is just the characters; a reply says whose words they were.
    assert_eq!(state.text().as_deref(), Some("Can"));
    assert_eq!(state.reply_text().as_deref(), Some("> Can"));

    // Across paragraphs the copy already carries the depth.
    moved(&mut window, &state, Move::SwapEnds, 1);
    moved(&mut window, &state, Move::Up, 1);
    assert_eq!(state.reply_text(), state.text());
}

#[test]
fn the_selection_knows_its_message_while_the_next_frame_renders() {
    let (_app, mut window, state) = reader("<p>Ships on Monday.</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    // The menu is built during render, after the frame has started.
    state.frame_started();
    assert_eq!(
        state.group().as_ref().map(|group| group.as_ref()),
        Some("message")
    );
}

#[test]
fn a_blank_selection_inside_quoted_history_gets_no_quote_markers() {
    let (_app, mut window, state) =
        reader("<p>Yes.</p><blockquote><p>Can you send the rota?</p></blockquote>");
    let quoted = leaf_bounds(&state)[1];
    assert!(state.start_visual("message", quoted));
    window.update(|window, cx| window.draw(cx).clear(cx));
    // Just the space after "Can".
    moved(&mut window, &state, Move::Right, 3);
    moved(&mut window, &state, Move::SwapEnds, 1);
    moved(&mut window, &state, Move::Right, 3);
    assert_eq!(state.text().as_deref(), Some(" "));
    // Blank, so the reply quotes the whole message rather than markers.
    assert_eq!(state.reply_text().as_deref(), Some(""));
}

/// Select everything drawn and return what a reply would quote.
fn reply_of_all(html: &str) -> Option<String> {
    let (_app, mut window, state) = reader(html);
    let leaves = leaf_bounds(&state);
    let (first, last) = (leaves[0], *leaves.last().unwrap());
    drag(
        &mut window,
        point(first.left(), first.top() + px(1.)),
        point(last.right(), last.bottom() - px(2.)),
    );
    state.reply_text()
}

#[test]
fn a_reply_keeps_quote_depth_across_two_quoted_paragraphs() {
    let text =
        reply_of_all("<blockquote><p>Can you send it?</p><p>Before Friday.</p></blockquote>");
    assert_eq!(
        text.as_deref(),
        Some("> Can you send it?\n>\n> Before Friday.")
    );
}

#[test]
fn a_reply_keeps_literal_quote_markers_as_text() {
    let (_app, mut window, state) =
        reader("<pre>&gt; threshold\n    next</pre><blockquote><p>Said.</p></blockquote>");
    let leaves = leaf_bounds(&state);
    drag(
        &mut window,
        point(leaves[0].left(), leaves[0].top() + px(1.)),
        point(leaves[1].right(), leaves[1].bottom() - px(2.)),
    );
    let lines = state.reply_lines().unwrap();
    assert_eq!(
        lines[0],
        QuoteLine {
            depth: 0,
            text: "> threshold".into()
        }
    );
    assert_eq!(
        lines[1],
        QuoteLine {
            depth: 0,
            text: "    next".into()
        }
    );
    assert_eq!(
        lines.last().unwrap(),
        &QuoteLine {
            depth: 1,
            text: "Said.".into()
        }
    );
    let (_, blocks) = state.reply_excerpt().unwrap();
    assert!(matches!(
        &blocks[0],
        QuoteBlock::Code { depth: 0, text } if text == "> threshold\n    next"
    ));
}

fn quote_grid_text(grid: &QuoteTable<String>) -> Vec<Vec<&str>> {
    grid.slots()
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|slot| match slot {
                    fell_render::QuoteTableSlot::Cell(cell) => cell.value.as_str(),
                    _ => "",
                })
                .collect()
        })
        .collect()
}

#[test]
fn selected_table_cells_keep_empty_slots_without_copying_unselected_text() {
    let cell = |row, column| TextCtx {
        cell: Some((1, row, column)),
        table_columns: 3,
        ..TextCtx::default()
    };
    let pieces = [
        piece("Name", 0..4, cell(0, 0)),
        piece("Qty", 0..3, cell(0, 2)),
        piece("Rope", 1..4, cell(1, 0)),
        piece("Nails", 0..5, cell(3, 0)),
    ];
    let blocks = selection_blocks(&pieces);
    let [
        QuoteBlock::Table {
            depth: 0,
            header: true,
            grid,
        },
    ] = blocks.as_slice()
    else {
        panic!("expected one selected table");
    };
    assert_eq!(
        quote_grid_text(grid),
        [
            vec!["Name", "", "Qty"],
            vec!["ope", "", ""],
            vec!["", "", ""],
            vec!["Nails", "", ""],
        ]
    );
}

#[test]
fn received_receipt_and_full_width_rows_keep_their_grid_columns() {
    for (html, expected, pairs) in [
        (
            "<table><tr><td colspan='2'>Rope</td><td>$15</td></tr><tr><td colspan='2'>Paper</td><td>$8</td></tr></table>",
            vec!["Rope", "$15", "Paper", "$8"],
            vec![(0, 2), (1, 3)],
        ),
        (
            concat!(
                "<table><tr><th>Item</th><th>Qty</th><th>Price</th><th>Notes</th></tr>",
                "<tr><td colspan='6'>Order summary</td></tr>",
                "<tr><td colspan='4'>Paid</td></tr><tr><td colspan='4'>Collected</td></tr></table>",
            ),
            vec![
                "Item",
                "Qty",
                "Price",
                "Notes",
                "Order summary",
                "Paid",
                "Collected",
            ],
            vec![(0, 4), (0, 5), (0, 6)],
        ),
        (
            concat!(
                "<table><tr><td colspan='6'>Title</td></tr><tr><td>Item</td><td>Qty</td><td>Price</td></tr>",
                "<tr><td>Rope</td><td>2</td><td>$15</td></tr></table>",
            ),
            vec!["Title", "Item", "Qty", "Price", "Rope", "2", "$15"],
            vec![(0, 1), (1, 4), (2, 5), (3, 6)],
        ),
    ] {
        let (_app, _window, reader) = reader(html);
        let state = reader.0.borrow();
        let actual: Vec<_> = state.leaves.iter().map(|leaf| leaf.text.as_ref()).collect();
        assert_eq!(actual, expected);
        for (before, after) in pairs {
            assert_eq!(
                state.leaves[before].bounds.left(),
                state.leaves[after].bounds.left()
            );
        }
    }
}

#[test]
fn received_table_positions_follow_row_and_column_spans() {
    let html = concat!(
        "<table><tr><th colspan='3'>Receipt</th></tr>",
        "<tr><th>WorkshopIdentifier</th><th>QuantityRequested</th><th>PriceIncludingTax</th></tr>",
        "<tr><td rowspan='2'>Workshop</td><td></td><td>$15</td></tr>",
        "<tr><td>2</td><td>$8</td></tr>",
        "<tr><td colspan='2'>Total</td><td>$23</td></tr></table>",
    );
    let (_app, mut window, state) = reader_with_scroll(html, Some(ScrollHandle::new()));
    window.simulate_resize(gpui::size(px(980.), px(700.)));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let verify = |must_align: bool| {
        let state = state.0.borrow();
        let leaf = |text: &str| {
            state
                .leaves
                .iter()
                .find(|leaf| leaf.text.as_ref() == text)
                .unwrap()
        };
        if must_align {
            assert_eq!(
                leaf("2").bounds.left(),
                leaf("QuantityRequested").bounds.left()
            );
            for text in ["$15", "$8", "$23"] {
                assert_eq!(
                    leaf(text).bounds.left(),
                    leaf("PriceIncludingTax").bounds.left()
                );
            }
        }
        for (text, column) in [
            ("Workshop", 0),
            ("2", 1),
            ("$15", 2),
            ("$8", 2),
            ("Total", 0),
            ("$23", 2),
        ] {
            assert_eq!(leaf(text).ctx.cell.unwrap().2, column);
        }
        assert!(
            state
                .leaves
                .iter()
                .any(|leaf| leaf.text.as_ref() == "Receipt")
        );
        assert_eq!(
            state
                .leaves
                .iter()
                .filter(|leaf| leaf.text.as_ref() == "Workshop")
                .count(),
            1
        );
    };
    verify(true);
    window.simulate_resize(gpui::size(px(325.), px(700.)));
    window.update(|window, cx| window.draw(cx).clear(cx));
    verify(false);
}

#[test]
fn a_received_table_fits_spanned_labels_when_the_pane_has_room() {
    let html = concat!(
        "<table><tr><th colspan='3'>Workshop order receipt and payment details</th></tr>",
        "<tr><th>Item</th><th>Qty</th><th>Price</th></tr>",
        "<tr><td>Rope</td><td>2</td><td>$15</td></tr>",
        "<tr><td colspan='2'>Shipping and handling</td><td>$5</td></tr></table>",
    );
    let (_app, mut window, state) = reader_with_scroll(html, Some(ScrollHandle::new()));
    for width in [980., 500.] {
        window.simulate_resize(gpui::size(px(width), px(700.)));
        window.update(|window, cx| window.draw(cx).clear(cx));
        let state = state.0.borrow();
        let leaf = |text: &str| {
            state
                .leaves
                .iter()
                .find(|leaf| leaf.text.as_ref() == text)
                .unwrap()
        };
        assert_eq!(
            leaf("Workshop order receipt and payment details").line_count(),
            1
        );
        assert_eq!(leaf("Shipping and handling").line_count(), 1);
        assert_eq!(leaf("$5").bounds.left(), leaf("Price").bounds.left());
    }
}

#[test]
fn a_reply_to_a_selected_total_row_keeps_the_amount_under_price() {
    let store = fell_core::Store::open_in_memory().unwrap();
    let account = crate::fixtures::fixture_account();
    crate::fixtures::seed_if_empty(&store, &account).unwrap();
    let parent = store
        .message(&account.id, &fell_core::MessageId::new("rows@fell.test"))
        .unwrap()
        .unwrap();
    for (tag, has_header) in [("th", true), ("td", false)] {
        let html = format!(
            "<table><tr><{tag}>Item</{tag}><{tag}>Qty</{tag}><{tag}>Price</{tag}></tr>\
             <tr><td colspan='2'>Total</td><td>$30</td></tr></table>"
        );
        let (_app, mut window, state) = reader(&html);
        let leaves = leaf_bounds(&state);
        let (first, last) = (leaves[0], *leaves.last().unwrap());
        drag(
            &mut window,
            point(first.left(), first.top() + px(1.)),
            point(last.right(), last.bottom() - px(2.)),
        );
        let (lines, blocks) = state.reply_excerpt().unwrap();
        assert!(matches!(
            blocks.as_slice(),
            [QuoteBlock::Table { header, grid, .. }]
                if *header == has_header
                    && quote_grid_text(grid) == [vec!["Item", "Qty", "Price"], vec!["Total", "", "$30"]]
        ));
        let mut reply = fell_core::compose::ReplyParts::default();
        reply.set_quote_excerpt(&parent, 0, &lines, &blocks);
        assert!(
            reply
                .quote_text
                .ends_with("> Item\tQty\tPrice\n> Total\t\t$30\n")
        );
        assert!(
            reply
                .quote_html
                .contains(r#"<tr><td colspan="2">Total</td><td>$30</td></tr>"#)
        );
    }
}

#[test]
fn a_table_excerpt_keeps_independent_empty_columns_and_clips_rowspans() {
    let html = concat!(
        "<table><tr><th>Area</th><td width='8'>&nbsp;</td><th>Item</th><th>Qty</th><th>Price</th><th></th></tr>",
        "<tr><td rowspan='999'>Workshop</td><td width='8'>&nbsp;</td><td>Rope</td><td></td><td>$15</td><td></td></tr>",
        "<tr><td width='8'>&nbsp;</td><td>Paper</td><td></td><td>$20</td><td></td></tr>",
        "<tr><td width='8'>&nbsp;</td><td>Nails</td><td></td><td>$30</td><td></td></tr></table>",
    );
    let (_app, mut window, state) = reader(html);
    let leaves = leaf_bounds(&state);
    let (first, last) = (leaves[4], leaves[9]);
    drag(
        &mut window,
        point(first.left(), first.top() + px(1.)),
        point(last.left(), last.bottom() - px(2.)),
    );
    let (lines, blocks) = state.reply_excerpt().unwrap();
    let [QuoteBlock::Table { grid, .. }] = blocks.as_slice() else {
        panic!("expected one table");
    };
    assert_eq!(
        quote_grid_text(grid),
        [
            vec!["Workshop", "Rope", "", "$15", ""],
            vec!["", "Paper", "", "$20", ""],
        ]
    );
    let store = fell_core::Store::open_in_memory().unwrap();
    let account = crate::fixtures::fixture_account();
    crate::fixtures::seed_if_empty(&store, &account).unwrap();
    let parent = store
        .message(&account.id, &fell_core::MessageId::new("rows@fell.test"))
        .unwrap()
        .unwrap();
    let mut reply = fell_core::compose::ReplyParts::default();
    reply.set_quote_excerpt(&parent, 0, &lines, &blocks);
    assert!(
        reply
            .quote_text
            .ends_with("> Workshop\tRope\t\t$15\t\n> \tPaper\t\t$20\t\n")
    );
    assert!(
        reply
            .quote_html
            .contains(r#"<td rowspan="2">Workshop</td>"#)
    );
    assert!(
        reply
            .quote_html
            .contains("<tr><td>Paper</td><td></td><td>$20</td><td></td></tr>")
    );
    assert!(!reply.quote_html.contains("Nails"));
}

#[test]
fn a_selection_from_a_table_into_one_list_item_keeps_the_marker() {
    let cell = |column| TextCtx {
        cell: Some((1, 0, column)),
        table_columns: 2,
        ..TextCtx::default()
    };
    let pieces = [
        piece("Name", 0..4, cell(0)),
        piece("Qty", 0..3, cell(1)),
        piece(
            "Order more",
            0..10,
            TextCtx {
                list: 1,
                marker: Some(Marker::Ordinal(ListLabelStyle::Decimal, 3)),
                ..TextCtx::default()
            },
        ),
    ];
    assert!(matches!(
        selection_blocks(&pieces).as_slice(),
        [QuoteBlock::Table { .. }, QuoteBlock::Lines(lines)]
            if lines.len() == 1 && lines[0].text == "3. Order more"
    ));
}

#[test]
fn selected_cells_keep_list_markers_and_join_leaves_like_plain_text() {
    let cell = |column| TextCtx {
        cell: Some((1, 1, column)),
        table_columns: 2,
        ..TextCtx::default()
    };
    let pieces = [
        piece(
            "Apple",
            0..5,
            TextCtx {
                list: 1,
                marker: Some(Marker::Ordinal(ListLabelStyle::Decimal, 1)),
                ..cell(0)
            },
        ),
        piece("pie", 0..3, cell(0)),
        piece("2", 0..1, cell(1)),
    ];
    assert_eq!(plain_text(&pieces), "1. Apple pie\t2");
    assert!(matches!(
        selection_blocks(&pieces).as_slice(),
        [QuoteBlock::Table { grid, .. }] if quote_grid_text(grid) == [vec!["1. Apple pie", "2"]]
    ));
}

#[test]
fn a_reply_keeps_quote_depth_from_a_quote_into_plain_text() {
    let text = reply_of_all("<blockquote><p>Can you send it?</p></blockquote><p>Yes, today.</p>");
    assert_eq!(text.as_deref(), Some("> Can you send it?\n\nYes, today."));
}

#[test]
fn a_reply_keeps_quote_depth_from_plain_text_into_a_nested_quote() {
    let text = reply_of_all(
        "<p>Yes.</p><blockquote><blockquote><p>Who is around?</p></blockquote></blockquote>",
    );
    assert_eq!(text.as_deref(), Some("Yes.\n\n> > Who is around?"));
}

#[test]
fn a_reply_keeps_quote_depth_from_the_middle_of_a_quoted_paragraph() {
    let (_app, mut window, state) =
        reader("<blockquote><p>Can you send it?</p></blockquote><p>Yes, today.</p>");
    let leaves = leaf_bounds(&state);
    let from = point(x_of(&mut window, &state, 0, 8), leaves[0].top() + px(4.));
    drag(
        &mut window,
        from,
        point(leaves[1].right(), leaves[1].bottom() - px(2.)),
    );
    assert_eq!(state.text().as_deref(), Some("> send it?\n\nYes, today."));
    assert_eq!(
        state.reply_text().as_deref(),
        Some("> send it?\n\nYes, today.")
    );
}

#[test]
fn a_quote_inside_a_table_cell_keeps_its_own_depth_on_its_own_line() {
    let same_cell = reply_of_all(
        "<table><tr><td><p>Hello</p><blockquote><p>Said</p></blockquote></td></tr></table>",
    );
    // Two paragraphs of one cell: a paragraph break, each at its depth.
    assert_eq!(same_cell.as_deref(), Some("Hello\n\n> Said"));
    let next_cell = reply_of_all(
        "<table><tr><td>Hello</td><td><blockquote><p>Said</p></blockquote></td></tr></table>",
    );
    assert_eq!(next_cell.as_deref(), Some("Hello\n> Said"));
}

#[test]
fn a_reply_keeps_the_depth_of_one_quoted_web_view_paragraph() {
    use crate::render::{
        web_snapshot,
        webview::{Snapshot, SnapshotText},
    };
    use std::sync::Arc;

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
    let handle = app.add_window(move |_, _| WebReader {
        state: shared,
        picture: Snapshot {
            image: Arc::new(gpui::RenderImage::new(smallvec::smallvec![
                image::Frame::new(image::RgbaImage::new(2, 2))
            ])),
            width: 800.,
            height: 220.,
            css_width: 240.,
            wide: false,
            clipped: false,
            document_height: 220.,
            resume_heading: None,
            last_row_color: None,
            links: Arc::new([]),
            text: Some(Arc::new(SnapshotText::fixture(
                r#"[
                {"quote":0,"list":0,"line":false,"runs":[
                    {"before":"","text":"Yes.","rects":[[400,20,56,24]],"rtl":false}
                ]},
                {"quote":1,"list":0,"line":false,"runs":[
                    {"before":"","text":"Arrives","rects":[[400,65,80,24]],"rtl":false},
                    {"before":" ","text":"Monday","rects":[[484,65,90,24]],"rtl":false}
                ]}
            ]"#,
            ))),
            fallback_links: Arc::new([]),
            remote_rasters: Arc::default(),
            scroll_anchors: Arc::default(),
        },
    });
    let mut window = VisualTestContext::from_window(handle.into(), &app);
    window.update(|window, cx| window.draw(cx).clear(cx));
    let web = leaf_bounds(&state)[0];
    let scale = web.size.width / px(800.);
    // A triple-click on "Arrives": the quoted paragraph alone.
    click(
        &mut window,
        point(web.left() + px(440.) * scale, web.top() + px(77.) * scale),
        3,
    );
    assert_eq!(state.text().as_deref(), Some("Arrives Monday"));
    assert_eq!(state.reply_text().as_deref(), Some("> Arrives Monday"));
}

#[test]
fn j_stays_in_its_table_column_beside_a_taller_cell() {
    let (_app, mut window, state) = reader(
        "<table><tr><td>North</td><td>First<br>Second<br>Third</td></tr>\
         <tr><td>South</td><td>End</td></tr></table>",
    );
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text().as_deref(), Some("N"));
    moved(&mut window, &state, Move::Down, 1);
    // Down the column to "South", not into the taller cell beside it.
    assert!(state.text().unwrap().ends_with("\nS"), "{:?}", state.text());
}

#[test]
fn the_nearest_line_off_screen_is_nearest_on_screen_not_in_reading_order() {
    let (_app, mut window, state) =
        reader("<table><tr><td>Top<br>Middle<br>Bottom</td><td>Right</td></tr></table>");
    let leaves = leaf_bounds(&state);
    let lowest = leaves
        .iter()
        .map(|leaf| leaf.bottom())
        .fold(px(0.), |a, b| a.max(b));
    let below = Bounds {
        origin: point(px(0.), lowest + px(200.)),
        size: gpui::size(px(4000.), px(300.)),
    };
    assert!(state.start_visual("message", below));
    window.update(|window, cx| window.draw(cx).clear(cx));
    // The left cell reaches lowest: its last line, "Bottom".
    assert_eq!(state.text().as_deref(), Some("B"));
}

#[test]
fn gg_and_capital_g_go_to_the_ends_of_the_message() {
    let (_app, mut window, state) = reader("<p>First one.</p><p>Second one.</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    moved(&mut window, &state, Move::MessageEnd, 1);
    assert_eq!(state.text().as_deref(), Some("First one.\n\nSecond one."));
    moved(&mut window, &state, Move::MessageStart, 1);
    assert_eq!(state.text().as_deref(), Some("F"));
}

#[test]
fn a_right_click_with_nothing_selected_selects_the_word_and_opens_the_menu() {
    let (_app, mut window, state) = reader("<p>Ships on Monday from the harbour.</p>");
    let leaf = leaf_bounds(&state)[0];
    let on_monday = point(x_of(&mut window, &state, 0, 11), leaf.top() + px(4.));
    right_click(&mut window, on_monday);
    assert_eq!(state.text().as_deref(), Some("Monday"));
    assert!(state.menu_open());
}

#[test]
fn a_native_link_menu_uses_the_destination_under_the_pointer() {
    let (_app, mut window, state) = reader(
        "<p>See the <a href='https://harbour.example/rota'>rota here</a> before Friday.</p>",
    );
    let y = leaf_bounds(&state)[0].center().y;
    let link = point(x_of(&mut window, &state, 0, 9), y);
    right_click(&mut window, link);
    let (menu, _) = state
        .menu_frame(Instant::now(), Motion::new(false))
        .open
        .unwrap();
    assert_eq!(menu.link.as_deref(), Some("https://harbour.example/rota"));
    assert_eq!(state.text().as_deref(), Some("rota"));
    let before = point(x_of(&mut window, &state, 0, 5), y);
    right_click(&mut window, before);
    let (menu, _) = state
        .menu_frame(Instant::now(), Motion::new(false))
        .open
        .unwrap();
    assert_eq!(menu.link, None);
    assert_eq!(state.text().as_deref(), Some("rota"));
}

#[test]
fn j_reads_the_rest_of_a_table_cell_before_moving_down_the_column() {
    let (_app, mut window, state) = reader(
        "<table><tr><td><p>One</p><p>Two</p></td><td>Side</td></tr>\
         <tr><td>Below</td><td>x</td></tr></table>",
    );
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text().as_deref(), Some("O"));
    moved(&mut window, &state, Move::Down, 1);
    assert!(state.text().unwrap().ends_with('T'), "{:?}", state.text());
}

#[test]
fn a_shift_drag_across_a_visual_anchor_keeps_its_character() {
    let (_app, mut window, state) = reader("<p>ABCDE</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    // Anchor on "C", head on "A".
    moved(&mut window, &state, Move::Right, 2);
    moved(&mut window, &state, Move::SwapEnds, 1);
    moved(&mut window, &state, Move::Left, 2);
    let leaf = leaf_bounds(&state)[0];
    let y = leaf.top() + px(4.);
    let before_b = point(x_of(&mut window, &state, 0, 1), y);
    let after_d = point(x_of(&mut window, &state, 0, 4), y);
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: before_b,
        modifiers: Modifiers::shift(),
        click_count: 1,
        first_mouse: false,
    });
    window.simulate_mouse_move(after_d, Some(MouseButton::Left), Modifiers::shift());
    window.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: after_d,
        modifiers: Modifiers::shift(),
        click_count: 1,
    });
    assert_eq!(state.text().as_deref(), Some("CD"));
}

#[test]
fn a_right_click_past_the_end_of_a_line_selects_nothing() {
    let (_app, mut window, state) = reader("<p>Ships on Monday.</p>");
    let leaf = leaf_bounds(&state)[0];
    let past_the_end = point(leaf.right() - px(4.), leaf.top() + px(4.));
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Right,
        position: past_the_end,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text(), None);
    assert!(!state.menu_open());
}

#[test]
fn paging_moves_the_head_by_distance_on_screen() {
    let (_app, mut window, state) =
        reader("<p>One.</p><p>Two.</p><p>Three.</p><p>Four.</p><p>Five.</p>");
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let leaves = leaf_bounds(&state);
    // As far as the third paragraph is below the first.
    let distance = leaves[2].top() - leaves[0].top();
    let moved = window.update(|window, _| state.visual_page(distance, whole(), window));
    let (before, after) = moved.unwrap();
    assert_eq!(before.top(), leaves[0].top());
    assert_eq!(after.top(), leaves[2].top());
    // Past the end: the last line, not nothing.
    let moved = window.update(|window, _| state.visual_page(px(10_000.), whole(), window));
    assert_eq!(moved.map(|(_, after)| after.top()), Some(leaves[4].top()));
    let moved = window.update(|window, _| state.visual_page(px(-10_000.), whole(), window));
    assert_eq!(moved.map(|(_, after)| after.top()), Some(leaves[0].top()));
}

#[test]
fn a_drag_from_the_gap_between_paragraphs_starts_at_the_edge_it_moves_toward() {
    let (_app, mut window, state) = reader("<p>First one.</p><p>Second one.</p>");
    let leaves = leaf_bounds(&state);
    assert!(
        leaves[1].top() - leaves[0].bottom() > px(4.),
        "a gap to press in"
    );
    // Down from the gap: it starts at the next paragraph, with no blank
    // lines from the gap itself.
    let in_gap = point(leaves[0].left() + px(4.), leaves[0].bottom() + px(2.));
    let to = point(x_of(&mut window, &state, 1, 6), leaves[1].top() + px(4.));
    drag(&mut window, in_gap, to);
    assert_eq!(state.text().as_deref(), Some("Second"));
    // Up from the gap: it ends at the paragraph above.
    let to = point(x_of(&mut window, &state, 0, 6), leaves[0].top() + px(4.));
    drag(&mut window, in_gap, to);
    assert_eq!(state.text().as_deref(), Some("one."));
}

#[test]
fn a_drag_can_reverse_inside_a_gap_before_selecting_either_paragraph() {
    let (_app, mut window, state) = reader("<p>First one.</p><p>Second one.</p>");
    let leaves = leaf_bounds(&state);
    let y = (leaves[0].bottom() + leaves[1].top()) / 2.;
    let x = leaves[0].left() + px(4.);
    let from = point(x, y);
    let left = Some(MouseButton::Left);
    let modifiers = Modifiers::default();
    let above = point(x_of(&mut window, &state, 0, 6), leaves[0].top() + px(4.));
    let below = point(x_of(&mut window, &state, 1, 6), leaves[1].top() + px(4.));
    for (jitter, to, text) in [(1., above, "one."), (-1., below, "Second")] {
        window.simulate_mouse_down(from, MouseButton::Left, modifiers);
        // Pass the drag threshold horizontally with a small vertical jitter.
        window.simulate_mouse_move(point(x + px(4.), y + px(jitter)), left, modifiers);
        window.simulate_mouse_move(point(x + px(6.), y - px(jitter)), left, modifiers);
        assert_eq!(state.text(), None);
        window.simulate_mouse_move(to, left, modifiers);
        window.simulate_mouse_up(to, MouseButton::Left, modifiers);
        assert_eq!(state.text().as_deref(), Some(text));
    }
}

#[test]
fn returning_to_the_starting_gap_selects_nothing() {
    let (_app, mut window, state) = reader("<p>First one.</p><p>Second one.</p>");
    let leaves = leaf_bounds(&state);
    let x = leaves[0].left() + px(4.);
    let gap = point(x, (leaves[0].bottom() + leaves[1].top()) / 2.);
    let back_in_gap = point(x, leaves[1].top() - px(1.));
    let modifiers = Modifiers::default();
    window.simulate_mouse_down(gap, MouseButton::Left, modifiers);
    window.simulate_mouse_move(leaves[0].center(), Some(MouseButton::Left), modifiers);
    window.simulate_mouse_move(back_in_gap, Some(MouseButton::Left), modifiers);
    window.simulate_mouse_up(back_in_gap, MouseButton::Left, modifiers);
    assert_eq!(state.text(), None);
}

#[test]
fn a_table_drag_uses_the_cells_under_the_pointer_through_a_gap() {
    for cached in [false, true] {
        let mut html = String::from(concat!(
            "<table><tr><td><p>NorthwesternServicePoint 0</p><p>Ready</p></td>",
            "<td>First<br>Second<br>Third</td></tr>",
        ));
        if cached {
            html.push_str(&"<tr><td>Another depot</td><td>Route</td></tr>".repeat(150));
        }
        html.push_str("</table>");
        let scroll = ScrollHandle::new();
        let (_app, mut window, state) = reader_with_scroll(&html, Some(scroll.clone()));
        window.simulate_resize(gpui::size(px(980.), px(600.)));
        redraw(&mut window);
        scroll.set_offset(point(px(0.), px(-5.)));
        redraw(&mut window);

        let leaves = leaf_bounds(&state);
        let from = point(x_of(&mut window, &state, 0, 0), leaves[0].center().y);
        let y = leaves[0].bottom() + px(2.);
        let end = "NorthwesternServicePoint 0".len();
        let gap = point(x_of(&mut window, &state, 0, end), y);
        assert!(y < leaves[1].top() && y < leaves[2].bottom());
        let row = state.0.borrow().table_rows[0].clone();
        assert!(row.cells[0].contains(&(gap - row.offset)));

        drag(&mut window, from, gap);
        assert_eq!(
            state.text().as_deref(),
            Some("NorthwesternServicePoint 0"),
            "cached={cached}",
        );

        let right = point(leaves[2].right() - px(4.), y);
        drag(&mut window, from, right);
        let text = state.text().unwrap();
        assert!(text.contains("Ready") && text.contains("Second"), "{text}");
    }
}

#[test]
fn a_drag_through_a_rowspan_continuation_keeps_its_source_cell() {
    for cached in [false, true] {
        let mut html = String::from(concat!(
            "<table><tr><td rowspan='2'>Workshop</td><td>$15</td></tr>",
            "<tr><td>$8</td></tr>",
        ));
        if cached {
            html.push_str(&"<tr><td>Another event</td><td>$20</td></tr>".repeat(150));
        }
        html.push_str("</table>");
        let scroll = ScrollHandle::new();
        let (_app, mut window, state) = reader_with_scroll(&html, Some(scroll.clone()));
        window.simulate_resize(gpui::size(px(980.), px(600.)));
        redraw(&mut window);
        scroll.set_offset(point(px(0.), px(-5.)));
        redraw(&mut window);

        let leaves = leaf_bounds(&state);
        let start = point(x_of(&mut window, &state, 0, 0), leaves[0].center().y);
        let y = leaves[2].center().y;
        let continuation = point(x_of(&mut window, &state, 0, "Workshop".len()), y);
        drag(&mut window, start, continuation);
        assert_eq!(state.text().as_deref(), Some("Workshop"), "cached={cached}");

        let price = point(x_of(&mut window, &state, 2, "$8".len()), y);
        drag(&mut window, start, price);
        assert!(state.text().unwrap().ends_with("$8"), "cached={cached}");
    }
}

#[test]
fn an_adjacent_table_cells_text_is_not_part_of_the_starting_gap() {
    let (_app, mut window, state) = reader(
        "<table><tr><td><p>One</p><p>Two</p></td><td>First<br>Second<br>Third</td></tr></table>",
    );
    let leaves = leaf_bounds(&state);
    let y = (leaves[0].bottom() + leaves[1].top()) / 2.;
    let start = point(leaves[0].left() + px(4.), y);
    let right = point(leaves[2].right() - px(4.), y);
    assert!(leaves[2].contains(&right));
    let modifiers = Modifiers::default();
    window.simulate_mouse_down(start, MouseButton::Left, modifiers);
    window.simulate_mouse_move(leaves[0].center(), Some(MouseButton::Left), modifiers);
    window.simulate_mouse_move(right, Some(MouseButton::Left), modifiers);
    window.simulate_mouse_up(right, MouseButton::Left, modifiers);
    assert!(state.text().unwrap().contains("Second"));
}

#[test]
fn visual_block_selects_the_overlapping_edge_of_a_tall_image() {
    use base64::Engine as _;

    let data = base64::engine::general_purpose::STANDARD.encode(png_bytes(60, 900));
    let html = format!(
        "<table><tr><td>Left</td><td><img src='data:image/png;base64,{data}' alt='Chart'>         </td><td>Right</td></tr></table>"
    );
    let (_app, mut window, state) = reader(&html);
    let leaves = leaf_bounds(&state);
    let (image, bounds) = state
        .0
        .borrow()
        .leaves
        .iter()
        .enumerate()
        .find_map(|(at, leaf)| leaf.is_object().then_some((at, leaf.bounds)))
        .unwrap();
    assert!(leaves.iter().all(|leaf| leaf.bottom() < bounds.center().y));
    assert!(leaves.iter().any(|leaf| leaf.bottom() > bounds.top()));
    let start = point(x_of(&mut window, &state, 0, 1), leaves[0].center().y);
    let end = point(x_of(&mut window, &state, 1, 2), leaves[1].center().y);
    assert!(start.x < bounds.left() && end.x > bounds.right());

    let alt = Modifiers {
        alt: true,
        ..Modifiers::default()
    };
    window.simulate_mouse_down(start, MouseButton::Left, alt);
    window.simulate_mouse_move(end, Some(MouseButton::Left), alt);
    window.simulate_mouse_up(end, MouseButton::Left, alt);

    assert_eq!(state.visual(), Some(VisualKind::Block));
    assert_eq!(state.text().unwrap().matches("Chart").count(), 1);
    let state = state.0.borrow();
    assert!(
        state
            .current_block
            .as_ref()
            .unwrap()
            .ranges
            .contains_key(&image)
    );
}

#[test]
fn a_blocked_image_is_one_visual_stop_and_copies_only_its_alt_text() {
    for (image, expected) in [
        (
            "<img src='https://example.test/map.png' alt='Trail map'>",
            Some("Trail map"),
        ),
        ("<img src='https://example.test/map.png'>", None),
        (
            concat!(
                "<p><img src='https://example.test/map.png' alt='Trail map'>",
                "<img src='https://example.test/route.png' alt='Route'></p>",
            ),
            Some("Trail map, Route"),
        ),
    ] {
        let html = format!("<p>Before</p>{image}<p>After</p>");
        let (_app, mut window, state) = reader(&html);
        assert_eq!(state.leaf_texts(), ["Before", "After"]);
        assert!(state.start_visual("message", whole()));
        moved(&mut window, &state, Move::Down, 1);
        assert!(state.head_is_object());
        moved(&mut window, &state, Move::Down, 1);
        assert!(!state.head_is_object());
        moved(&mut window, &state, Move::Up, 1);
        assert!(state.head_is_object());

        state.end_visual();
        assert!(state.start_visual("message", whole()));
        assert!(state.head_is_object());
        assert_eq!(state.text().as_deref(), expected);
        state.set_visual_kind(VisualKind::Line);
        assert_eq!(state.text().as_deref(), expected);
        assert!(state.reply_excerpt().is_none());
    }
}

#[test]
fn a_visual_yank_keeps_an_inline_images_alt_with_its_list_item() {
    let (_app, mut window, state) =
        reader("<ul><li>See<img src='https://example.test/chart.png' alt='Chart'>below</li></ul>");
    assert!(state.start_visual("message", whole()));
    moved(&mut window, &state, Move::MessageEnd, 1);
    assert_eq!(state.text().as_deref(), Some("• See\n  Chart\n  below"));
}

#[test]
fn a_drag_beside_a_short_inline_image_does_not_start_selecting() {
    // A 12 × 4 PNG leaves the total gap shorter than 28 px.
    let (_app, mut window, state) = reader(concat!(
        "<p>Before<img alt='Logo' src='data:image/png;base64,",
        "iVBORw0KGgoAAAANSUhEUgAAAAwAAAAECAIAAAA1REndAAAAEUlEQVR4nGMQ9C8liBjoqwgAedkn8QNAG4QAAAAASUVORK5CYII=",
        "'>After</p>",
    ));
    let leaves = leaf_bounds(&state);
    let obstacle = state.0.borrow().non_text[0].bounds;
    assert!(leaves[1].top() - leaves[0].bottom() <= px(2. * CURSOR_BAND_PX));
    assert!(obstacle.right() < leaves[1].right());
    let beside = point(obstacle.right() + px(4.), obstacle.center().y);
    assert!(
        state
            .0
            .borrow()
            .covered_gap_bands()
            .any(|band| band.contains(&beside))
    );
    let to = point(x_of(&mut window, &state, 1, 4), leaves[1].center().y);
    drag(&mut window, beside, to);
    assert_eq!(state.text(), None);
}

#[test]
fn a_double_click_in_the_gap_between_paragraphs_selects_nothing() {
    let (_app, mut window, state) = reader("<p>First line</p><p>Second line</p>");
    let leaves = leaf_bounds(&state);
    let in_gap = point(leaves[1].left() + px(4.), leaves[1].top() - px(2.));
    click(&mut window, in_gap, 1);
    click(&mut window, in_gap, 2);
    assert_eq!(state.text(), None);
}

#[test]
fn a_press_beside_text_outside_a_gap_starts_nothing() {
    let (_app, mut window, state) = reader("<p>Only paragraph.</p>");
    let leaf = leaf_bounds(&state)[0];
    // Below the last paragraph there is no second one: not a gap.
    let below = point(leaf.left() + px(4.), leaf.bottom() + px(4.));
    drag(
        &mut window,
        below,
        point(leaf.left() + px(40.), leaf.bottom() + px(8.)),
    );
    assert_eq!(state.text(), None);
}

#[test]
fn paging_down_a_grid_table_keeps_to_the_column() {
    let rows: String = (0..6)
        .map(|row| format!("<tr><td>Left {row}</td><td>Right {row}</td></tr>"))
        .collect();
    let (_app, mut window, state) = reader(&format!("<table>{rows}</table>"));
    let right = {
        let state = state.0.borrow();
        state
            .leaves
            .iter()
            .position(|leaf| leaf.text.as_ref() == "Right 0")
            .unwrap()
    };
    let leaves = leaf_bounds(&state);
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    // From "Left 0" over to "Right 0".
    moved(&mut window, &state, Move::WordNext, 2);
    assert_eq!(state.text().as_deref(), Some("Left 0\tR"));
    let row = leaves[right + 2].top() - leaves[right].top();
    let moved = window.update(|window, _| state.visual_page(row * 2., whole(), window));
    assert!(moved.is_some());
    // Two rows down, still in the right column.
    let text = state.text().unwrap();
    assert!(text.ends_with("Left 2\tR"), "{text:?}");
}

#[test]
fn paging_keeps_the_column_when_an_image_shares_the_target_row() {
    use base64::Engine as _;

    let data = base64::engine::general_purpose::STANDARD.encode(png_bytes(64, 400));
    let html = format!(
        "<table><tr><td>Left</td><td>Before</td></tr>\
         <tr><td><img src='data:image/png;base64,{data}' alt='Chart'></td><td>After</td></tr></table>"
    );
    let (_app, mut window, state) = reader(&html);
    let before = window.update(|window, _| state.point_in_text("Before", 1, window).unwrap());
    click(&mut window, before, 1);
    assert!(state.start_visual("message", whole()));
    assert_eq!(state.text().as_deref(), Some("e"));

    let target = {
        let mut state = state.0.borrow_mut();
        let after = state
            .leaves
            .iter()
            .find(|leaf| leaf.text.as_str() == "After")
            .unwrap();
        let target = after.bounds.center().y;
        let image = state
            .leaves
            .iter_mut()
            .find(|leaf| leaf.is_object())
            .unwrap();
        assert!(target >= image.bounds.top() && target < image.bounds.bottom());
        assert!(before.x > image.bounds.right());
        // Exercise the same geometry without the grid's cell guard.
        image.ctx.cell = None;
        target
    };
    let distance = target - state.head_line().unwrap().top();
    window
        .update(|window, _| state.visual_page(distance, whole(), window))
        .unwrap();
    assert!(!state.head_is_object());
    // GPUI snaps layout bounds to the device grid, while the head uses the
    // exact text pitch for its offset inside those bounds.
    assert!((state.head_line().unwrap().center().y - target).abs() < px(0.51));
}

#[test]
fn paging_to_a_staggered_table_row_checks_columns_on_both_sides_of_the_target() {
    let (_app, mut window, state) = reader(
        "<table><tr><td>One<br>Two<br>Three</td><td><p>Right one</p><p>Right two</p></td></tr></table>",
    );
    assert!(state.start_visual("message", whole()));
    let (at, second, right) = {
        let state = state.0.borrow();
        let left = &state.leaves[0];
        assert_eq!(left.line_count(), 3);
        (
            left.bounds.top(),
            left.bounds.top() + left.line_height,
            state.leaves[2].bounds.top(),
        )
    };
    assert!(right > second, "left {second:?}, right {right:?}");
    let distance = (right + second) / 2. - at;
    let (_, after) = window
        .update(|window, _| state.visual_page(distance, whole(), window))
        .unwrap();
    assert_eq!(after.top(), second);
    assert_eq!(state.text().as_deref(), Some("One\nT"));
}

#[test]
fn j_keeps_to_a_grid_column_from_a_cells_second_paragraph() {
    let (_app, mut window, state) = reader(
        "<table><tr><td>A</td><td><p>One</p><p>Two</p></td></tr>\
         <tr><td>B</td><td></td></tr>\
         <tr><td>C</td><td>Three</td></tr></table>",
    );
    let two = {
        let state = state.0.borrow();
        state
            .leaves
            .iter()
            .position(|leaf| leaf.text.as_ref() == "Two")
            .unwrap()
    };
    let viewport = leaf_bounds(&state)[two];
    assert!(state.start_visual("message", viewport));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text().as_deref(), Some("T"));
    moved(&mut window, &state, Move::Down, 1);
    // Down the right column to "Three", not across into "B".
    assert!(state.text().unwrap().ends_with("\tT"), "{:?}", state.text());
}

#[test]
fn a_drag_along_a_paragraph_gap_selects_nothing() {
    let (_app, mut window, state) = reader("<p>First line</p><p>Second line</p>");
    let leaves = leaf_bounds(&state);
    let y = leaves[1].top() - px(2.);
    drag(
        &mut window,
        point(leaves[1].left() + px(4.), y),
        point(leaves[1].left() + px(40.), y),
    );
    assert_eq!(state.text(), None);
}

/// The middle of "words" in `mixed_reader`'s snapshot, on screen.
fn web_words(state: &ReaderSelection) -> Point<Pixels> {
    let web = {
        let state = state.0.borrow();
        state
            .leaves
            .iter()
            .find(|leaf| !leaf.keyed())
            .map(|leaf| leaf.bounds)
            .expect("the snapshot registers its text")
    };
    let scale = web.size.width / px(800.);
    point(web.left() + px(512.) * scale, web.top() + px(32.) * scale)
}

#[test]
fn v_leaves_a_selection_in_web_view_text_alone() {
    let (_app, mut window, state) = mixed_reader();
    click(&mut window, web_words(&state), 2);
    assert_eq!(state.text().as_deref(), Some("words"));
    // Visual mode can't walk web view text: `v` neither starts nor replaces
    // the selection with one native character.
    assert!(!state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.visual(), None);
    assert_eq!(state.text().as_deref(), Some("words"));
}

#[test]
fn shift_click_from_visual_lines_into_web_text_keeps_the_whole_anchor_line() {
    let (_app, mut window, state) = mixed_reader();
    assert!(state.start_visual("message", whole()));
    window.update(|window, cx| window.draw(cx).clear(cx));
    // The anchor mid-line, on "first"; the head at the line's start.
    moved(&mut window, &state, Move::WordNext, 1);
    moved(&mut window, &state, Move::SwapEnds, 1);
    moved(&mut window, &state, Move::LineStart, 1);
    state.set_visual_kind(VisualKind::Line);
    assert_eq!(state.text().as_deref(), Some("Native first line."));
    let on_web = web_words(&state);
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Left,
        position: on_web,
        modifiers: Modifiers::shift(),
        click_count: 1,
        first_mouse: false,
    });
    window.simulate_event(MouseUpEvent {
        button: MouseButton::Left,
        position: on_web,
        modifiers: Modifiers::shift(),
        click_count: 1,
    });
    let text = state.text().unwrap();
    // The whole anchor line stays, not just from "first" on.
    assert!(text.starts_with("Native first line."), "{text:?}");
    assert!(text.contains("Web"), "{text:?}");
}

#[test]
fn a_right_click_in_empty_web_view_space_selects_nothing() {
    let (_app, mut window, state) = mixed_reader();
    let web = {
        let state = state.0.borrow();
        state
            .leaves
            .iter()
            .find(|leaf| !leaf.keyed())
            .map(|leaf| leaf.bounds)
            .unwrap()
    };
    let scale = web.size.width / px(800.);
    // Just under "words" (page y 20–44), in the snapshot's blank paper.
    let blank = point(web.left() + px(512.) * scale, web.top() + px(50.) * scale);
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Right,
        position: blank,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text(), None);
    assert!(!state.menu_open());
    // Beside "words" on its row, past the text's end.
    let beside = point(web.left() + px(700.) * scale, web.top() + px(32.) * scale);
    window.simulate_event(MouseDownEvent {
        button: MouseButton::Right,
        position: beside,
        modifiers: Modifiers::default(),
        click_count: 1,
        first_mouse: false,
    });
    window.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(state.text(), None);
    assert!(!state.menu_open());
}

/// Runs `body` on its own thread, so a hang fails the test instead of
/// blocking the run.
fn finishes(body: impl FnOnce() + Send + 'static) {
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        body();
        let _ = done.send(());
    });
    match finished.recv_timeout(std::time::Duration::from_secs(60)) {
        Ok(()) => {}
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("hung"),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => panic!("panicked: see above"),
    }
}

/// Leaf `at`'s text as a test needs it, until the next draw.
fn set_text(state: &ReaderSelection, at: usize, text: &str) {
    state.0.borrow_mut().leaves[at].text = text.to_owned().into();
}

#[test]
fn paragraph_objects_finish_on_a_closing_break_and_skip_empty_text() {
    finishes(|| {
        // The HTML pipeline trims an element's closing breaks, so the
        // text is set here.
        let cases = [
            ("one\ntwo\n", false, "one\ntwo"),
            ("one\ntwo\n", true, "one\ntwo"),
            ("one\n\n", false, "one"),
            ("one\n\n", true, "one\n\n"),
            ("\n", false, "\n"),
            ("\n", true, "\n"),
        ];
        let (_app, mut window, state) = reader("<p>One.</p><p>After.</p>");
        for (text, around, copied) in cases {
            place(&mut window, &state, 0, 0);
            set_text(&state, 0, text);
            object(&mut window, &state, 'p', around, 1);
            assert_eq!(
                state.text().as_deref(),
                Some(copied),
                "{text:?}, around {around}"
            );
        }
        // `v3ap` on through an element with no text.
        let (_app, mut window, state) = reader("<p>One.</p><p>Two.</p><p>Three.</p>");
        place(&mut window, &state, 0, 0);
        set_text(&state, 1, "");
        object(&mut window, &state, 'p', true, 3);
        let copied = state.text().unwrap_or_default();
        assert!(
            copied.starts_with("One.") && copied.ends_with("Three."),
            "{copied:?}"
        );
        // Repeated `ip` and `ap` step over two elements with no text, both
        // ways (#595).
        for (around, forward) in [(false, true), (true, true), (false, false), (true, false)] {
            let (_app, mut window, state) =
                reader("<p>One.</p><p>Two.</p><p>Three.</p><p>Four.</p>");
            place(&mut window, &state, if forward { 0 } else { 3 }, 0);
            set_text(&state, 1, "");
            set_text(&state, 2, "");
            object(&mut window, &state, 'p', around, 1);
            if !forward {
                moved(&mut window, &state, Move::SwapEnds, 1);
            }
            let first = state.text();
            object(&mut window, &state, 'p', around, 1);
            let copied = state.text().unwrap_or_default();
            assert_ne!(state.text(), first, "around {around}, forward {forward}");
            assert!(
                copied.contains("One.") && copied.contains("Four."),
                "around {around}, forward {forward}: {copied:?}"
            );
        }
    });
}

#[test]
fn a_page_finds_the_line_the_top_edge_would_cut() {
    let paragraph = "The ferry waits at the east gate while the tide turns. ".repeat(12);
    let html = format!("<p>{paragraph}</p><p>{paragraph}</p>");
    let scroll = ScrollHandle::new();
    let (_app, mut window, selection) = reader_with_scroll(&html, Some(scroll.clone()));
    scroll.set_offset(point(px(0.), px(-30.)));
    window.update(|window, cx| window.draw(cx).clear(cx));
    let (second, third) = {
        let state = selection.0.borrow();
        let leaf = state
            .leaves
            .iter()
            .find(|leaf| leaf.line_count() > 3)
            .expect("a wrapped paragraph");
        (leaf.line_top(1), leaf.line_top(2))
    };
    let drawn = scroll.offset().y;
    // Through the second line where it was drawn: its top.
    let y = second + px(5.);
    assert_eq!(selection.line_cut_at(y, drawn), Some((second, third)));
    // 7px further down, the same Y still cuts the second line, which will
    // sit 7px higher.
    assert_eq!(
        selection.line_cut_at(y, drawn - px(7.)),
        Some((second - px(7.), third - px(7.)))
    );
    // Between two lines, nothing is cut.
    assert_eq!(selection.line_cut_at(third, drawn), None);

    // A reader drawn without a scroll has nothing to page.
    let (_app, _window, unscrolled) = reader(&html);
    assert_eq!(unscrolled.line_cut_at(y, px(0.)), None);
}
