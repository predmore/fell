//! Native message painting, the offscreen WebKit worker, and the fixture
//! preview. The inbox owns received-mail preferences and the keymap.

mod body;
mod image_handoff;
pub(crate) use image_handoff::ImageHandoff;
mod native;
#[cfg(target_os = "linux")]
mod proxy;
#[cfg(target_os = "linux")]
pub(crate) mod remote_images;
mod theme;
#[cfg(target_os = "linux")]
pub(crate) mod webview;

pub use body::{BodyModel, MessageBody, prepare_stored, round_trip_body};
pub(crate) use native::{
    BlockColumn, BlockColumns, HeaderField, HeaderPart, PreText, ReaderSelection, SelectionFind,
    SelectionMove, SelectionObject, SelectionOnScreen, SelectionScope, TextCtx, VisualKind,
    VisualStart, blocks_column_spaced, blocks_column_with_headings, code_font, header_line,
    header_subject, join_header_text, page_row, plain_text, reading_measure,
    selection_consumed_click, selection_group, selection_release, without_selection_scope,
};
pub(crate) use native::{COPY_SLOT_PX, CopyColors, CopyTarget, copy_region};
pub use native::{ImageGallery, ListMarkerFont, blocks_column, document_column, is_right_to_left};
pub(crate) use native::{RemoteImageFrame, RemotePictures, remote_image_sources};
pub use theme::{Palette, ThemeKind};

use std::sync::Arc;

pub(crate) fn selection_trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED
        .get_or_init(|| std::env::var_os("FELL_TRACE_SELECTION").is_some_and(|value| value == "1"))
}

use fell_render::{RenderMode, WebMail, fixture, prepare};
use gpui::{Context, FocusHandle, KeyDownEvent, Render, SharedString, Window, div, prelude::*, px};

use body::BodyModel as Model;
use theme::{ThemeKind as Theme, paint};

pub struct Reader {
    focus: FocusHandle,
    did_focus: bool,
    title: SharedString,
    from_line: SharedString,
    date_line: SharedString,
    model: Model,
    theme: Theme,
    web_mail: Arc<WebMail>,
    web_key: Option<(i32, &'static str, bool)>,
    web_image: Option<webview::Snapshot>,
    web_job: Option<gpui::Task<()>>,
    web_download: Option<Arc<remote_images::Download>>,
    web_failed: bool,
    web_too_wide: bool,
    gallery: ImageGallery,
    _release: gpui::Subscription,
}

pub struct Opened {
    pub title: SharedString,
    pub from_line: SharedString,
    pub date_line: SharedString,
    pub model: Model,
    pub theme: Theme,
}

impl Reader {
    pub fn new(opened: Opened, cx: &mut Context<Self>) -> Self {
        webview::prewarm();
        let gallery = ImageGallery::from_document(opened.model.document());
        let web_mail = Arc::new(WebMail::prepare(opened.model.source_html()));
        let release = cx.on_release(|this, app| {
            if let Some(download) = this.web_download.take() {
                download.cancel();
            }
            this.gallery.release(app);
            if let Some(image) = this.web_image.take() {
                app.drop_image(image.image, None);
            }
        });
        Self {
            focus: cx.focus_handle(),
            did_focus: false,
            title: opened.title,
            from_line: opened.from_line,
            date_line: opened.date_line,
            model: opened.model,
            theme: opened.theme,
            web_mail,
            web_key: None,
            web_image: None,
            web_job: None,
            web_download: None,
            web_failed: false,
            web_too_wide: false,
            gallery,
            _release: release,
        }
    }

    fn sync_web(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let web = self.model.mode() == RenderMode::Web;
        let width = f32::from(window.viewport_size().width)
            .round()
            .clamp(1., 1600.) as i32;
        let palette = self.theme.palette();
        let (scheme, background) = self
            .web_mail
            .appearance(palette.scheme(), palette.background);
        let background = self.web_mail.has_author_colors().then_some(background);
        let text = fell_render::WebTextStyle {
            family: Some("Inter".into()),
            size: 15.,
            foreground: palette.foreground,
            link: palette.accent,
            border: palette.border,
            inset: true,
        };
        let allowed = self.model.remote_images_allowed();
        let key = web.then_some((width, scheme, allowed));
        if self.web_key == key {
            return;
        }
        self.web_key = key;
        if let Some(download) = self.web_download.take() {
            download.cancel();
        }
        self.web_job = None;
        if let Some(old) = self.web_image.take() {
            cx.drop_image(old.image, Some(window));
        }
        self.web_failed = false;
        self.web_too_wide = false;
        let Some((width, scheme, allowed)) = key else {
            return;
        };
        self.web_download = allowed.then(Arc::default);
        let download = self.web_download.as_ref().map(|download| download.job());
        let mail = Arc::clone(&self.web_mail);
        self.web_job = Some(cx.spawn(async move |this, cx| {
            let html = cx
                .background_spawn(async move {
                    if let Some(download) = download {
                        remote_images::inline_page(&mail, scheme, Some(&text), &download, || true)
                            .await
                            .0
                    } else {
                        mail.page_with_style(scheme, Some(&text), |_| None)
                    }
                })
                .await;
            let image = webview::render(webview::WebRequest {
                html,
                width,
                background,
                output: webview::WebOutput::FITTED,
            })
            .await;
            let _ = this.update(cx, |reader, cx| {
                match image {
                    Ok(image) => {
                        reader.web_failed = image.is_none();
                        reader.web_image = image;
                    }
                    Err(webview::RenderError::Superseded) => reader.web_key = None,
                    Err(webview::RenderError::TooWide | webview::RenderError::TooLarge) => {
                        reader.web_too_wide = true;
                    }
                }
                cx.notify();
            });
        }));
    }
}

fn display_address(addr: &fell_core::Address) -> String {
    match addr
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
    {
        Some(name) => format!("{name} <{}>", addr.email),
        None => addr.email.clone(),
    }
}

fn format_unix_date(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 {
        y += 1;
    }
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let clock = unix.rem_euclid(86_400);
    let hour = clock / 3_600;
    let minute = (clock % 3_600) / 60;
    format!(
        "{d} {} {y}, {hour:02}:{minute:02}",
        MONTHS[usize::try_from(m).unwrap_or(1).saturating_sub(1)]
    )
}

fn from_header(headers: &fell_render::MailHeaders) -> String {
    headers.get("From").map(str::trim).unwrap_or("").to_string()
}

pub fn open_fixture(name: &str, theme: Theme) -> Opened {
    let Some(fixture) = fixture(name) else {
        return Opened {
            title: format!("Unknown fixture {name}").into(),
            from_line: SharedString::default(),
            date_line: SharedString::default(),
            model: Model::from_prepared(prepare(
                &format!("<p>No fixture named {name}.</p>"),
                &fell_render::MailHeaders::new(),
            )),
            theme,
        };
    };
    let subject = fixture
        .headers
        .get("Subject")
        .unwrap_or(fixture.name.as_str())
        .to_string();
    if fixture.expected == RenderMode::Native {
        match round_trip_body(&fixture.html, &subject) {
            Ok(message) => {
                let title = message.headers.subject.clone().into();
                let from_line = display_address(&message.headers.from);
                let date_line = format_unix_date(message.headers.date_unix);
                Opened {
                    title,
                    from_line: from_line.into(),
                    date_line: date_line.into(),
                    model: Model::from_stored(&message),
                    theme,
                }
            }
            Err(_) => Opened {
                title: subject.into(),
                from_line: from_header(&fixture.headers).into(),
                date_line: SharedString::default(),
                model: Model::from_prepared(prepare(&fixture.html, &fixture.headers)),
                theme,
            },
        }
    } else {
        let _ = round_trip_body(&fixture.html, &subject);
        Opened {
            title: subject.into(),
            from_line: from_header(&fixture.headers).into(),
            date_line: format_unix_date(1_700_000_000).into(),
            model: Model::from_prepared(prepare(&fixture.html, &fixture.headers)),
            theme,
        }
    }
}

impl Render for Reader {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.did_focus {
            self.did_focus = true;
            self.focus.focus(window, cx);
            cx.on_focus_lost(window, |reader, window, cx| reader.focus.focus(window, cx))
                .detach();
        }
        self.sync_web(window, cx);
        let palette = self.theme.palette();
        let web = self.model.mode() == RenderMode::Web;
        let edge = banner_edge(self.theme, web, palette.border);
        let (status, action) = if self.model.remote_images_allowed() {
            ("Remote images allowed", "Block sender")
        } else {
            ("Remote images blocked", "Allow sender")
        };
        div()
            .id("fell-reader")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .bg(paint(palette.background))
            .text_color(paint(palette.foreground))
            .font_family("Inter")
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let mods = &event.keystroke.modifiers;
                if !mods.control && !mods.alt && !mods.platform && event.keystroke.key == "tab" {
                    if mods.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    cx.stop_propagation();
                    return;
                }
                if mods.control || mods.alt || mods.platform || mods.shift {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "w" => this.model.toggle_mode(),
                    "t" => this.theme = this.theme.toggle(),
                    "i" => this
                        .model
                        .set_remote_images_allowed(!this.model.remote_images_allowed()),
                    _ => return,
                }
                cx.notify();
            }))
            .child(
                div()
                    .px_4()
                    .py_3()
                    .bg(paint(palette.surface))
                    .border_b(px(1.))
                    .border_color(paint(palette.border))
                    .flex()
                    .justify_between()
                    .child(
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .justify_between()
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                            .child(self.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(paint(palette.dimmed))
                                            .mt(px(-2.))
                                            .child(self.date_line.clone()),
                                    ),
                            )
                            .when(!self.from_line.is_empty(), |this| {
                                this.child(
                                    div()
                                        .text_sm()
                                        .text_color(paint(palette.dimmed))
                                        .child(self.from_line.clone()),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .id("remote-images")
                    .px_4()
                    .py_2()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .border_b(px(1.))
                    .border_color(paint(edge))
                    .bg(paint(palette.code_bg))
                    .text_sm()
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                        this.model
                            .set_remote_images_allowed(!this.model.remote_images_allowed());
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w(px(0.))
                            .child(remote_image_mark(palette.accent))
                            .child(
                                div()
                                    .text_color(paint(palette.foreground))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .child(status),
                            ),
                    )
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .rounded(px(4.))
                            .border(px(1.))
                            .border_color(paint(palette.accent))
                            .text_color(paint(palette.accent))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(action),
                    ),
            )
            .child(message_body(self, &palette, window))
    }
}

/// Accent tick so the remote-image status is not another dimmed header line.
fn remote_image_mark(tone: u32) -> gpui::Div {
    div()
        .w(px(3.))
        .h(px(14.))
        .flex_none()
        .rounded(px(1.))
        .bg(paint(tone))
}

fn message_body(
    reader: &Reader,
    palette: &theme::Palette,
    window: &Window,
) -> gpui::Stateful<gpui::Div> {
    const NATIVE_BODY_PAD_PX: f32 = 16.;
    let web = reader.model.mode() == RenderMode::Web && !reader.web_too_wide;
    let mut body = div()
        .id("message-body")
        .flex_1()
        .min_h(px(0.))
        .overflow_y_scroll();
    if !web {
        body = body.p(px(NATIVE_BODY_PAD_PX));
    }
    if web {
        if let Some(image) = reader.web_image.clone() {
            body.child(web_snapshot(
                &image,
                f32::from(window.viewport_size().width),
                palette.background,
                palette.foreground,
                Some(("fixture", palette.accent)),
                None,
                (0., None),
            ))
        } else if reader.web_failed {
            body.child(
                div()
                    .text_color(paint(palette.foreground))
                    .child("The web view did not finish loading."),
            )
        } else {
            body.child(
                div()
                    .text_color(paint(palette.foreground))
                    .child("Opening the web view"),
            )
        }
    } else {
        let mut style = window.text_style();
        style.font_family = "Inter".into();
        let markers = ListMarkerFont::new(window, style, None);
        body.child(document_column(
            reader.model.document(),
            palette,
            reader.model.remote_images_allowed(),
            &reader.gallery,
            (f32::from(window.viewport_size().width) - 2. * NATIVE_BODY_PAD_PX).max(0.),
            &markers,
        ))
    }
}

/// Divider under the remote-image banner.
///
/// In the dark theme the shared border is lighter than the banner, so it
/// disappears where a beige newsletter starts. That edge is one flat
/// hairline, darker than the banner, with no shade on the page. Light
/// theme and native mail keep the shared border. The banner fill and the
/// accent mark stay as they are.
fn banner_edge(theme: Theme, web: bool, border: u32) -> u32 {
    if web && theme == Theme::Dark {
        0x111111
    } else {
        border
    }
}

pub(crate) const CLIP_NOTICE_HEIGHT: f32 = 30.;
pub(crate) const CLIP_FADE_HEIGHT: f32 = 48.;

pub(crate) fn web_snapshot(
    snapshot: &webview::Snapshot,
    width: f32,
    fill: u32,
    text: u32,
    interactive: Option<(&str, u32)>,
    continuation: Option<gpui::AnyElement>,
    (pan_left, pan_accent): (f32, Option<u32>),
) -> gpui::Div {
    let drawn_width = snapshot.display_width(width);
    let height = snapshot.display_height(width);
    let offset =
        (pan_left * drawn_width / snapshot.css_width).clamp(0., (drawn_width - width).max(0.));
    let image = div()
        .relative()
        .rounded_md()
        .overflow_hidden()
        .child(
            gpui::img(snapshot.image.clone())
                .w(px(drawn_width))
                .h(px(height))
                .rounded_md()
                .object_fit(gpui::ObjectFit::Fill),
        )
        .when(snapshot.clipped, |image| {
            image.child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(CLIP_FADE_HEIGHT))
                    .bg(crate::theme::scroll_fade(
                        snapshot.last_row_color.unwrap_or(fill),
                        false,
                    )),
            )
        });
    let overlay = interactive
        .filter(|_| !snapshot.links.is_empty() || snapshot.text.is_some())
        .map(|(id, accent)| native::SnapshotOverlay {
            id: gpui::ElementId::from((gpui::ElementId::from("snapshot-links"), id.to_owned())),
            links: snapshot.links.clone(),
            text: snapshot.text.clone(),
            accent,
            width: snapshot.width,
            height,
            drawn_width,
            wide_document: snapshot.wide.then(|| (Arc::from(id), snapshot.css_width)),
        });
    let image = if snapshot.wide && drawn_width > width + 0.5 {
        let paper = snapshot.last_row_color.unwrap_or(fill);
        let edge = |left: bool| {
            let paper = gpui::Hsla {
                a: 0.5,
                ..gpui::Hsla::from(paint(paper))
            };
            let gradient = gpui::linear_gradient(
                if left { 90. } else { 270. },
                gpui::linear_color_stop(paper, 0.),
                gpui::linear_color_stop(gpui::Hsla { a: 0., ..paper }, 1.),
            );
            let edge = div().absolute().top_0().bottom_0().w(px(18.)).bg(gradient);
            if left { edge.left_0() } else { edge.right_0() }
        };
        let rail = (width - 12.).max(1.);
        let thumb = (rail * width / drawn_width).clamp(rail.min(18.), rail);
        let thumb_left = (rail - thumb) * offset / (drawn_width - width);
        let ink =
            if crate::theme::contrast(0x15161e, paper) >= crate::theme::contrast(0xffffff, paper) {
                0x15161e
            } else {
                0xffffff
            };
        let track = crate::motion::mix(paper, ink, 0.18);
        let neutral = crate::motion::mix(paper, ink, 0.68);
        let thumb_color =
            crate::theme::ensure_all(pan_accent.unwrap_or(neutral), &[track, paper], 3.);
        div()
            .relative()
            .w(px(width))
            .h(px(height))
            .rounded_md()
            .overflow_hidden()
            .child(
                image
                    .absolute()
                    .left(px(-offset))
                    .top_0()
                    .w(px(drawn_width))
                    .h(px(height)),
            )
            .when(offset > 0.5, |card| card.child(edge(true)))
            .when(offset < drawn_width - width - 0.5, |card| {
                card.child(edge(false))
            })
            .children(overlay.map(|overlay| {
                div()
                    .absolute()
                    .left(px(-offset))
                    .top_0()
                    .w(px(drawn_width))
                    .h(px(height))
                    .child(overlay)
            }))
            .child(
                div()
                    .absolute()
                    .left(px(6.))
                    .bottom(px(5.))
                    .w(px(rail))
                    .h(px(4.))
                    .rounded_full()
                    .bg(paint(track))
                    .child(
                        div()
                            .absolute()
                            .left(px(thumb_left))
                            .w(px(thumb))
                            .h_full()
                            .rounded_full()
                            .bg(paint(thumb_color)),
                    ),
            )
    } else {
        // Clip the previous frame's raster while a resize capture is pending.
        div()
            .w(px(width))
            .overflow_hidden()
            .child(image.w(px(drawn_width)).children(overlay))
    };
    div().child(image).when(snapshot.clipped, |body| {
        body.child(continuation.unwrap_or_else(|| {
            web_continuation_row(fill, text, "Continue in simple view", false).into_any_element()
        }))
    })
}

pub(crate) fn web_continuation_row(fill: u32, text: u32, label: &str, live: bool) -> gpui::Div {
    div()
        .h(px(CLIP_NOTICE_HEIGHT))
        .flex()
        .items_center()
        .px_2()
        .bg(paint(fill))
        .text_sm()
        .text_color(paint(crate::theme::note_text(text, fill)))
        .child(label.to_owned())
        // A repeat click on the loading row must not refocus the card and
        // cancel continuation while the native body is still being prepared.
        .when(live, |row| {
            row.on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        })
}

#[cfg(test)]
mod tests {
    use super::{Theme, banner_edge};

    #[test]
    fn a_click_on_the_loading_continuation_row_does_not_reach_the_card() {
        use gpui::{Context, Modifiers, MouseButton, Render, TestAppContext, Window, point};
        use gpui::{div, prelude::*, px};
        use std::{cell::Cell, rc::Rc};

        struct Card(Rc<Cell<bool>>);

        impl Render for Card {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let clicked = self.0.clone();
                div()
                    .w(px(300.))
                    .h(px(60.))
                    .on_mouse_down(MouseButton::Left, move |_, _, _| clicked.set(true))
                    .child(super::web_continuation_row(
                        0,
                        0xffffff,
                        "Opening simple view…",
                        true,
                    ))
            }
        }

        let clicked = Rc::new(Cell::new(false));
        let mut app = TestAppContext::single();
        let (_, cx) = app.add_window_view(|_, _| Card(clicked.clone()));
        cx.simulate_click(point(px(20.), px(15.)), Modifiers::default());
        assert!(!clicked.get());
        cx.simulate_click(point(px(20.), px(45.)), Modifiers::default());
        assert!(clicked.get());
    }

    #[test]
    fn dark_newsletter_edge_is_darker_than_the_banner() {
        let dark = Theme::Dark.palette();
        let edge = banner_edge(Theme::Dark, true, dark.border);
        assert!(edge < dark.surface);
        assert!(edge < dark.border);
        assert_eq!(banner_edge(Theme::Dark, false, dark.border), dark.border);
        let light = Theme::Light.palette();
        assert_eq!(banner_edge(Theme::Light, true, light.border), light.border);
    }
}
