use std::io::Cursor;
use std::sync::Arc;

use fell_render::{Align, Block, Fold, ImageSource, Inline, ListItem, StyledDocument};
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Pixels, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, TestAppContext, TextStyle, Window, div, point, px,
};

use super::history_section;
use crate::render::{
    BlockColumn, BlockColumns, ImageGallery, ListMarkerFont, ReaderSelection, RemoteImageFrame,
    RemotePictures, SelectionScope, blocks_column_with_headings, selection_group,
};
use crate::scroll_anchor::{
    BodyScrollHold, ColumnSettle, LandingHold, LayoutProbe, LayoutSlot, NativeBodyPosition,
    NativeBodyProbes,
};

const MAP: &str = "https://images.example.test/grouped-map.png";

fn map_source() -> ImageSource {
    ImageSource::Remote {
        url: MAP.into(),
        width: None,
        height: None,
    }
}

fn map() -> Block {
    Block::Image {
        source: map_source(),
        alt: "Map".into(),
    }
}

fn paragraphs() -> impl Iterator<Item = Block> {
    (1..=24).map(|index| Block::Paragraph {
        inlines: vec![Inline::Text(format!("Reader marker {index}"))],
    })
}

struct Reader {
    scroll: ScrollHandle,
    position: NativeBodyPosition,
    document: StyledDocument,
    gallery: ImageGallery,
    selection: ReaderSelection,
    large_table: bool,
    previous_probes: Option<NativeBodyProbes>,
    pictures: Arc<RemotePictures>,
    progress: f32,
    fold: Option<Fold>,
    column_settle: ColumnSettle,
}

impl Render for Reader {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let pictures = (self.progress > 0.).then_some(&self.pictures);
        let allow_remote = !self.large_table || pictures.is_some();
        let progress = pictures.map_or(1., |_| self.progress);
        let probes = self
            .position
            .frame((pictures.map(Arc::downgrade), progress), true)
            .unwrap();
        let theme = crate::theme::load();
        let column = if self.large_table {
            BlockColumn::reading(
                (300., 0.),
                (300., 0., 300.),
                (300., 0.),
                (300., 300.),
                theme.background,
            )
        } else {
            BlockColumn::full(300.)
        };
        let layout = BlockColumns::from(column).with_remote_images(Some(RemoteImageFrame {
            pictures: pictures.map(Arc::as_ref),
            prior: None,
            progress,
            caption_opacity: u8::MAX,
            loading: allow_remote && pictures.is_none(),
            handoff: None,
        }));
        let markers =
            ListMarkerFont::new(window, TextStyle::default(), theme.mono_family.as_deref());
        let section = probes.section(0);
        let blocks = &self.document.blocks;
        let content = if let Some(fold) = self.fold {
            history_section(
                blocks,
                Some(fold),
                &crate::mail_body::history_palette(&theme),
                &self.gallery,
                (&theme, false, layout, &markers, true),
                Some(&section),
            )
        } else {
            blocks_column_with_headings(
                blocks,
                &crate::mail_body::palette(&theme),
                allow_remote,
                &self.gallery,
                layout,
                (8., None, Some(&section)),
                &markers,
            )
            .into_any_element()
        };
        let native = LayoutProbe {
            inner: content,
            slot: probes.root.clone(),
        };
        let body = LayoutProbe {
            inner: native.into_any_element(),
            slot: probes.body.clone(),
        };
        let body = body.into_any_element();
        let body = if self.large_table {
            SelectionScope::new(
                self.selection.clone(),
                selection_group("image-test", body).into_any_element(),
                (std::time::Instant::now(), crate::motion::Motion::new(false)),
                0x99bbff,
                Some(self.scroll.clone()),
            )
            .into_any_element()
        } else {
            body
        };
        let content = div()
            .id("grouped-native-reader")
            .w(px(300.))
            .h(px(200.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(body)
            .child(div().h(px(300.)))
            .into_any_element();
        let mut hold =
            LandingHold::reveal(content, self.scroll.clone(), LayoutSlot::default(), None);
        self.previous_probes = Some(probes.clone());
        hold.bodies = Some(BodyScrollHold {
            native: vec![probes],
            web: Vec::new(),
            glide_adjustment: None,
            held_header: None,
            keep_position: true,
            column_settle: self.column_settle.clone(),
        });
        hold
    }
}

fn check_scroll_during_image_growth(
    group: Block,
    fold: Option<Fold>,
    reading_tops: impl FnOnce(&NativeBodyPosition) -> Vec<(Pixels, bool)>,
    expected_offset_change: impl Fn(Pixels) -> Pixels,
) -> Pixels {
    let mut png = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::new(240, 180))
        .write_to(&mut png, image::ImageFormat::Png)
        .unwrap();
    let mut pictures = RemotePictures::default();
    assert!(pictures.insert(MAP, png.get_ref()).is_ok());

    let mut app = TestAppContext::single();
    let scroll = ScrollHandle::new();
    let position = NativeBodyPosition::default();
    let large_table = matches!(&group, Block::Table { rows, .. } if rows.len() >= 128);
    let document = StyledDocument {
        blocks: vec![group],
    };
    let gallery = ImageGallery::from_document(&document);
    let (reader, cx) = app.add_window_view(|_, _| Reader {
        scroll: scroll.clone(),
        position: position.clone(),
        document,
        gallery,
        selection: ReaderSelection::default(),
        large_table,
        previous_probes: None,
        pictures: Arc::new(pictures),
        progress: 0.,
        fold,
        column_settle: ColumnSettle::default(),
    });
    cx.run_until_parked();
    if large_table {
        let first_body_row = [0, 2, 0, 0];
        let cold = position.element_bounds(&first_body_row);
        reader.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        reader.read_with(cx, |reader, _| {
            assert!(reader.previous_probes.as_ref().unwrap().projected_table());
        });
        assert_eq!(position.element_bounds(&first_body_row), cold);
    }
    let initial_height = scroll.bounds_for_item(0).unwrap().size.height;
    let tops = reading_tops(&position);
    let top = tops.last().unwrap().0;
    for (top, rest) in tops {
        scroll.set_offset(point(px(0.), -top));
        reader.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        if rest {
            cx.executor().advance_clock(crate::motion::QUICK);
            reader.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
        }
    }
    let initial_offset = -top;
    assert!(initial_height > -initial_offset + scroll.bounds().size.height);
    scroll.set_offset(point(px(0.), initial_offset));
    let mut growth = px(0.);
    for progress in [0.25, 0.5, 0.75, 1.] {
        reader.update(cx, |reader, cx| {
            reader.progress = progress;
            cx.notify();
        });
        cx.run_until_parked();
        growth = scroll.bounds_for_item(0).unwrap().size.height - initial_height;
        let shift = scroll.offset().y - initial_offset - expected_offset_change(growth);
        assert!(
            shift.abs() <= px(1.),
            "visible text moved by {shift:?} at {progress}"
        );
    }
    if large_table {
        let loaded = position.element_bounds(&[0, 2, 0, 0]);
        reader.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        reader.read_with(cx, |reader, _| {
            assert!(reader.previous_probes.as_ref().unwrap().projected_table());
        });
        assert_eq!(position.element_bounds(&[0, 2, 0, 0]), loaded);
        reader.update(cx, |reader, cx| {
            reader.progress = 0.;
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(
            scroll.bounds_for_item(0).unwrap().size.height,
            initial_height
        );
    }
    growth
}

fn stays_at_the_visible_text(group: Block, fold: Option<Fold>) {
    // At 100 px the top lies below the loading slot, inside the text.
    let growth =
        check_scroll_during_image_growth(group, fold, |_| vec![(px(100.), true)], |growth| -growth);
    assert!(growth > px(100.), "the unsized image grew by {growth:?}");
}

#[test]
fn holds_text_inside_a_caption_below_an_inline_image() {
    let caption = (1..=24)
        .map(|index| format!("Map caption {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    stays_at_the_visible_text(
        Block::Paragraph {
            inlines: vec![
                Inline::Image {
                    source: map_source(),
                    alt: "Map".into(),
                },
                Inline::Text(caption),
            ],
        },
        None,
    );
}

#[test]
fn holds_text_in_a_table_row_below_an_image() {
    stays_at_the_visible_text(
        Block::Table {
            header: Vec::new(),
            rows: std::iter::once(vec![vec![map()]])
                .chain((1..=150).map(|index| {
                    vec![vec![Block::Paragraph {
                        inlines: vec![Inline::Text(format!(
                            "Reader marker {index} at the foot of the tall map"
                        ))],
                    }]]
                }))
                .collect(),
            align: vec![Align::Start],
            quote: None,
        },
        None,
    );
}

#[test]
fn holds_text_beside_a_growing_image_in_a_table_row() {
    let text = (1..=24)
        .map(|index| format!("Reader marker {index}"))
        .collect::<Vec<_>>()
        .join("\n");
    let growth = check_scroll_during_image_growth(
        Block::Table {
            header: Vec::new(),
            rows: std::iter::once(vec![
                vec![map()],
                vec![Block::Paragraph {
                    inlines: vec![Inline::Text(text)],
                }],
            ])
            .chain((0..150).map(|_| vec![vec![paragraphs().next().unwrap()], vec![]]))
            .collect(),
            align: vec![Align::Start; 2],
            quote: None,
        },
        None,
        |_| vec![(px(100.), true)],
        |_| px(0.),
    );
    // The two cells fit side by side and the text determines the row height.
    assert_eq!(growth, px(0.));
}

#[test]
fn holds_the_right_column_when_scrolling_into_a_table_cell_gap() {
    holds_the_right_column_after_scrolling(true, false);
}

#[test]
fn holds_right_column_text_after_scrolling_past_overlapping_left_text() {
    holds_the_right_column_after_scrolling(false, false);
}

#[test]
fn remembers_the_right_column_after_leaving_and_returning_to_the_message() {
    holds_the_right_column_after_scrolling(true, true);
}

fn holds_the_right_column_after_scrolling(stop_in_gap: bool, leave_message: bool) {
    let right = |index| [0, 1, 1, index];
    let left = |index| [0, 1, 0, index];
    check_scroll_during_image_growth(
        Block::Table {
            header: Vec::new(),
            rows: vec![vec![
                std::iter::once(map()).chain(paragraphs().take(2)).collect(),
                paragraphs().collect(),
            ]],
            align: vec![Align::Start; 2],
            quote: None,
        },
        None,
        |position| {
            let (image_start, image_end) = position.element_bounds(&left(0));
            let (left_start, left_end) = position.element_bounds(&left(1));
            let (right_start, right_end) = position.element_bounds(&right(0));
            let (next_right, _) = position.element_bounds(&right(1));
            let reading = image_end.max(right_start) + px(1.);
            let gap = left_start.max(right_end) + px(1.);
            let mut y = image_start.max(right_start) + px(1.);
            assert!(y < image_end.min(right_end));
            assert!(reading < left_start.min(right_end));
            assert!(gap < next_right.min(left_end));
            let stop = if stop_in_gap { gap } else { reading };
            let mut tops = Vec::new();
            while y < stop {
                tops.push((y, false));
                y += px(1.);
            }
            if stop_in_gap {
                // Land briefly on right text before the second scroll into its gap.
                tops.iter_mut().find(|(top, _)| *top >= reading).unwrap().1 = true;
            }
            if leave_message {
                tops.push((px(0.), true));
            }
            tops.push((stop, true));
            tops
        },
        |_| px(0.),
    );
}

#[test]
fn gliding_past_a_gap_cannot_claim_the_other_column() {
    let paragraph = |line: &str, count| Block::Paragraph {
        inlines: vec![Inline::Text(vec![line; count].join("\n"))],
    };
    check_scroll_during_image_growth(
        Block::Table {
            header: Vec::new(),
            rows: vec![vec![
                vec![paragraph("Intro", 5), map(), paragraph("Caption", 6)],
                (1..=24).map(|_| paragraph("Reader", 3)).collect(),
            ]],
            align: vec![Align::Start; 2],
            quote: None,
        },
        None,
        |position| {
            let (intro_start, intro_end) = position.element_bounds(&[0, 1, 0, 0]);
            let (caption_start, caption_end) = position.element_bounds(&[0, 1, 0, 2]);
            let (right_start, right_end) = position.element_bounds(&[0, 1, 1, 0]);
            let (next_right, _) = position.element_bounds(&[0, 1, 1, 1]);
            let (stop_start, stop_end) = position.element_bounds(&[0, 1, 1, 2]);
            assert!(right_end + px(1.) < next_right.min(intro_end));
            assert!(
                stop_end - stop_start < caption_end - caption_start,
                "right {stop_start:?}..{stop_end:?}, caption {caption_start:?}..{caption_end:?}"
            );
            let stop = caption_start.max(stop_start) + px(1.);
            assert!(stop < stop_end.min(caption_end));
            let first = intro_start.max(right_start) + px(1.);
            std::iter::successors(Some(first), |top| Some(*top + px(1.)))
                .take_while(|top| *top < stop)
                .map(|top| (top, false))
                .chain([(stop, true)])
                .collect()
        },
        |_| px(0.),
    );
}

#[test]
fn holds_text_in_a_list_item_below_an_image() {
    stays_at_the_visible_text(
        Block::List {
            ordered: false,
            start: 1,
            style: Default::default(),
            items: std::iter::once(map())
                .chain(paragraphs())
                .map(|block| ListItem {
                    blocks: vec![block],
                })
                .collect(),
        },
        None,
    );
}

#[test]
fn holds_text_inside_fine_print_in_history() {
    stays_at_the_visible_text(
        Block::Quote {
            blocks: vec![Block::Small {
                blocks: std::iter::once(map()).chain(paragraphs()).collect(),
            }],
        },
        Some(Fold::Quote),
    );
}

#[test]
fn holds_text_inside_open_and_nested_quotes() {
    let quote = Block::Quote {
        blocks: std::iter::once(map()).chain(paragraphs()).collect(),
    };
    stays_at_the_visible_text(quote.clone(), Some(Fold::Quote));
    stays_at_the_visible_text(quote.clone(), Some(Fold::SignatureAndQuote));
    stays_at_the_visible_text(
        Block::Quote {
            blocks: vec![quote],
        },
        Some(Fold::Quote),
    );
}
