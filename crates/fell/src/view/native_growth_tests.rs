use std::io::Cursor;
use std::sync::Arc;

use fell_render::{Align, Block, Fold, ImageSource, Inline, ListItem};
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Pixels, Render, ScrollHandle,
    StatefulInteractiveElement, Styled, TestAppContext, TextStyle, Window, div, point, px,
};

use super::history_section;
use crate::render::{
    BlockColumn, BlockColumns, ImageGallery, ListMarkerFont, RemoteImageFrame, RemotePictures,
    blocks_column_with_headings,
};
use crate::scroll_anchor::{
    BodyScrollHold, LandingHold, LayoutProbe, LayoutSlot, NativeBodyPosition,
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
    group: Block,
    pictures: Arc<RemotePictures>,
    progress: f32,
    fold: Option<Fold>,
}

impl Render for Reader {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let pictures = (self.progress > 0.).then_some(&self.pictures);
        let progress = pictures.map_or(1., |_| self.progress);
        let probes = self
            .position
            .frame((pictures.map(Arc::downgrade), progress), true)
            .unwrap();
        let layout = BlockColumns::from(BlockColumn::full(300.)).with_remote_images(Some(
            RemoteImageFrame {
                pictures: pictures.map(Arc::as_ref),
                prior: None,
                progress,
                loading: pictures.is_none(),
            },
        ));
        let theme = crate::theme::load();
        let markers =
            ListMarkerFont::new(window, TextStyle::default(), theme.mono_family.as_deref());
        let gallery = ImageGallery::default();
        let section = probes.section(0);
        let blocks = std::slice::from_ref(&self.group);
        let content = if let Some(fold) = self.fold {
            history_section(
                blocks,
                Some(fold),
                &crate::mail_body::history_palette(&theme),
                &gallery,
                (&theme, false, layout, &markers, true),
                Some(&section),
            )
        } else {
            blocks_column_with_headings(
                blocks,
                &crate::mail_body::palette(&theme),
                true,
                &gallery,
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
        hold.bodies = Some(BodyScrollHold {
            native: vec![probes],
            web: Vec::new(),
            glide_adjustment: None,
            held_header: None,
            keep_position: true,
        });
        hold
    }
}

fn check_scroll_during_image_growth(
    group: Block,
    fold: Option<Fold>,
    reading_tops: impl FnOnce(&NativeBodyPosition) -> Vec<Pixels>,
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
    let (reader, cx) = app.add_window_view(|_, _| Reader {
        scroll: scroll.clone(),
        position: position.clone(),
        group,
        pictures: Arc::new(pictures),
        progress: 0.,
        fold,
    });
    cx.run_until_parked();
    let initial_height = scroll.bounds_for_item(0).unwrap().size.height;
    let tops = reading_tops(&position);
    let (&top, approach) = tops.split_last().unwrap();
    for &top in approach {
        scroll.set_offset(point(px(0.), -top));
        reader.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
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
    growth
}

fn stays_at_the_visible_text(group: Block, fold: Option<Fold>) {
    // At 100 px the top lies below the loading slot, inside the text.
    let growth =
        check_scroll_during_image_growth(group, fold, |_| vec![px(100.)], |growth| -growth);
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
                .chain((1..=24).map(|index| {
                    vec![vec![Block::Paragraph {
                        inlines: vec![Inline::Text(format!(
                            "Reader marker {index} at the foot of the tall map"
                        ))],
                    }]]
                }))
                .collect(),
            align: vec![Align::Start],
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
            rows: vec![vec![
                vec![map()],
                vec![Block::Paragraph {
                    inlines: vec![Inline::Text(text)],
                }],
            ]],
            align: vec![Align::Start; 2],
        },
        None,
        |_| vec![px(100.)],
        |_| px(0.),
    );
    // The two cells fit side by side and the text determines the row height.
    assert_eq!(growth, px(0.));
}

#[test]
fn holds_the_right_column_when_scrolling_into_a_table_cell_gap() {
    holds_the_right_column_after_scrolling(true);
}

#[test]
fn holds_right_column_text_after_scrolling_past_overlapping_left_text() {
    holds_the_right_column_after_scrolling(false);
}

fn holds_the_right_column_after_scrolling(stop_in_gap: bool) {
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
                tops.push(y);
                y += px(1.);
            }
            tops.push(stop);
            tops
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
