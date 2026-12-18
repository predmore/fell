//! Omarchy palette mapping, live file load, and the built-in dark and light themes.
//!
//! Text and markers are adjusted until they meet WCAG AA against the mapped
//! surfaces. Stock Omarchy `colors.toml` files are checked in CI.

use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub(crate) const TEXT_CONTRAST: f64 = 4.5;
pub(crate) const LINK_TEXT_CONTRAST: f64 = 4.6;
pub(crate) const MARK_CONTRAST: f64 = 3.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeKind {
    Omarchy,
    FellDark,
    FellLight,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub name: String,
    pub kind: ThemeKind,
    pub background: u32,
    pub surface: u32,
    pub recipient_surface: u32,
    pub recipient_text: (u32, u32),
    pub recipient_selection: u32,
    pub recipient_selected_text: (u32, u32),
    pub foreground: u32,
    pub dimmed: u32,
    pub accent: u32,
    pub selection: u32,
    pub inactive_selection: u32,
    pub on_selection: u32,
    /// Snippet and meta on a selected row. Dimmer than `on_selection`, still AA on `selection`.
    pub on_selection_dim: u32,
    pub on_selection_accent: u32,
    pub search_match: (u32, u32),
    pub selected_search_match: (u32, u32),
    /// Surrounding label text and its match in a picker row.
    pub picker_match: (u32, u32),
    pub selected_picker_match: (u32, u32),
    label_outline: u32,
    selected_label_outline: u32,
    pub error: u32,
    pub success: u32,
    pub border: u32,
    pub input_border: u32,
    pub star: u32,
    pub draft_pending_mark: u32,
    pub draft_failure_mark: u32,
    pub ui_family: Option<String>,
    pub ui_px: f32,
    pub mono_family: Option<String>,
    pub mono_px: f32,
}

#[derive(Clone, Debug)]
struct RawPalette {
    mode: Option<String>,
    colors: HashMap<String, u32>,
}

#[derive(Clone, Debug)]
struct Fonts {
    ui_family: Option<String>,
    ui_px: f32,
    mono_family: Option<String>,
    mono_px: f32,
}

impl Theme {
    pub(crate) fn note_rule(&self) -> u32 {
        self.accent
    }

    pub fn is_light(&self) -> bool {
        luminance(self.background) > 0.4
    }

    pub(crate) fn label_outline(&self, background: u32) -> u32 {
        if background == self.background {
            self.label_outline
        } else if background == self.selection {
            self.selected_label_outline
        } else {
            label_outline(background, self.dimmed)
        }
    }
}

fn label_outline(background: u32, text: u32) -> u32 {
    push_toward(background, background, MARK_CONTRAST, text).map_or_else(
        || ensure(background, background, MARK_CONTRAST),
        |(color, _)| color,
    )
}

/// Read the active Omarchy theme, or the built-in theme that follows the desktop.
pub fn load() -> Theme {
    load_with(crate::settings::appearance())
}

pub fn load_with(settings: crate::settings::Values) -> Theme {
    use crate::settings::ColorScheme;

    let mut fonts = load_fonts();
    if let Some(size) = settings.font_size {
        fonts.ui_px = size as f32;
    }
    let theme = match settings.theme {
        ColorScheme::Dark => builtin(true, fonts),
        ColorScheme::Light => builtin(false, fonts),
        ColorScheme::System => {
            let theme = theme_candidates().into_iter().find_map(|path| {
                let text = fs::read_to_string(&path).ok()?;
                theme_from_palette(&text, &fonts, palette_name(&path))
            });
            theme.unwrap_or_else(|| builtin(prefers_dark(), fonts))
        }
    };
    let _ = (contrast_ok(&theme), theme.is_light());
    theme
}

fn theme_from_palette(text: &str, fonts: &Fonts, name: String) -> Option<Theme> {
    let raw = parse_palette(text);
    let background = color(&raw, &["background"])?;
    let foreground = color(&raw, &["foreground", "color7"])?;
    Some(map_palette(
        name,
        ThemeKind::Omarchy,
        &raw,
        background,
        foreground,
        fonts,
    ))
}

fn builtin(dark: bool, fonts: Fonts) -> Theme {
    if dark {
        let raw = RawPalette {
            mode: Some("dark".into()),
            colors: pairs(&[
                ("background", 0x1c1b19),
                ("foreground", 0xe8e4dc),
                ("accent", 0x3d9a86),
                ("selection", 0x2c333b),
                ("dark_foreground", 0xa39e94),
                ("red", 0xe06c75),
                ("yellow", 0xe0b15a),
            ]),
        };
        map_palette(
            "Fell dark".into(),
            ThemeKind::FellDark,
            &raw,
            0x1c1b19,
            0xe8e4dc,
            &fonts,
        )
    } else {
        let raw = RawPalette {
            mode: Some("light".into()),
            colors: pairs(&[
                ("background", 0xf6f4ef),
                ("foreground", 0x1f1c18),
                ("accent", 0x0f6e62),
                ("selection", 0xe4dfd4),
                ("dark_foreground", 0x5c564e),
                ("red", 0xb42318),
                ("yellow", 0x8a5a00),
            ]),
        };
        map_palette(
            "Fell light".into(),
            ThemeKind::FellLight,
            &raw,
            0xf6f4ef,
            0x1f1c18,
            &fonts,
        )
    }
}

pub(crate) fn builtin_for_compose(dark: bool) -> &'static Theme {
    static DARK: std::sync::OnceLock<Theme> = std::sync::OnceLock::new();
    static LIGHT: std::sync::OnceLock<Theme> = std::sync::OnceLock::new();
    let theme = if dark { &DARK } else { &LIGHT };
    theme.get_or_init(|| {
        builtin(
            dark,
            Fonts {
                ui_family: None,
                ui_px: 16.,
                mono_family: None,
                mono_px: 16.,
            },
        )
    })
}

fn map_palette(
    name: String,
    kind: ThemeKind,
    raw: &RawPalette,
    background: u32,
    foreground_raw: u32,
    fonts: &Fonts,
) -> Theme {
    let dark = match raw.mode.as_deref() {
        Some("dark") => true,
        Some("light") => false,
        _ => luminance(background) <= 0.4,
    };
    let dim_raw = color(raw, &["dark_foreground", "muted", "color8"])
        .unwrap_or_else(|| mix(foreground_raw, background, 0.55));
    let (foreground, dimmed) = text_pair(foreground_raw, dim_raw, background);
    let surface = mix(background, foreground, 0.045);
    let (foreground, dimmed) = text_pair(foreground, dimmed, surface);
    let recipient_surface = mix(surface, foreground, 0.05);
    let recipient_text = text_pair(foreground, dimmed, recipient_surface);
    let accent_raw = color(raw, &["accent", "blue", "color4", "color12"]).unwrap_or(foreground);
    let error_raw = color(raw, &["red", "bright_red", "color1"]).unwrap_or(0xcc3333);
    let success_raw = color(raw, &["green", "bright_green", "color2"]).unwrap_or(0x31935d);
    let star_raw = color(raw, &["yellow", "bright_yellow", "color3"]).unwrap_or(accent_raw);
    // The row highlight is the theme selection, or the theme surface when a
    // palette has no selection key. A light wash stays light. Text on it is
    // adjusted to AA instead of turning the wash into a mid-gray band.
    let selection_raw = color(raw, &["selection", "selection_background"])
        .or_else(|| color(raw, &["lighter_background"]))
        .unwrap_or(surface);
    let selection = usable_fill(selection_raw, background);
    let on_selection_raw = color(raw, &["selection_foreground"]).unwrap_or(foreground);
    let (on_selection, on_selection_dim) = text_pair(on_selection_raw, on_selection_raw, selection);
    let accent = ensure_all(accent_raw, &[background, surface], TEXT_CONTRAST);
    let row_fills = [background, surface, selection];
    let star = ensure_all(star_raw, &row_fills, TEXT_CONTRAST);
    let draft_pending_mark = ensure_all(star_raw, &row_fills, MARK_CONTRAST);
    let draft_failure_mark = ensure_all(error_raw, &row_fills, MARK_CONTRAST);
    let inactive_selection = quiet_selection(
        selection,
        background,
        [foreground, dimmed, accent, star],
        [draft_pending_mark, draft_failure_mark],
    );
    let recipient_fill = if dark {
        mix(selection, accent, 0.14)
    } else {
        selection
    };
    let recipient_selection = ensure(recipient_fill, recipient_surface, 1.25);
    let recipient_selected_text = if dark {
        let bright = color(raw, &["bright_foreground"]).unwrap_or(foreground);
        (
            ensure(bright, recipient_selection, TEXT_CONTRAST),
            fade_toward(dimmed, recipient_selection),
        )
    } else {
        text_pair(on_selection_raw, on_selection_raw, recipient_selection)
    };
    let on_selection_accent = if contrast(accent, selection) >= TEXT_CONTRAST {
        accent
    } else {
        push_toward(accent, selection, TEXT_CONTRAST, on_selection)
            .map_or(on_selection, |(color, _)| color)
    };
    let search_match = |fg, bg| {
        let fill = mix(bg, fg, 0.14);
        (ensure(fg, fill, TEXT_CONTRAST), fill)
    };
    let border = mix(background, foreground, 0.16);
    Theme {
        name,
        kind,
        background,
        surface,
        recipient_surface,
        recipient_text,
        recipient_selection,
        recipient_selected_text,
        foreground,
        dimmed,
        accent,
        selection,
        inactive_selection,
        on_selection,
        on_selection_dim,
        on_selection_accent,
        search_match: search_match(accent, background),
        selected_search_match: search_match(on_selection, selection),
        picker_match: picker_match(dimmed, accent, surface, dark),
        selected_picker_match: picker_match(on_selection_dim, on_selection_accent, selection, dark),
        label_outline: label_outline(background, dimmed),
        selected_label_outline: label_outline(selection, on_selection),
        // A warning chip sits on a selected row too, so the error colour
        // holds AA on the selection as well as on the page.
        error: ensure_all(
            error_raw,
            &[background, surface, selection],
            DETAIL_TEXT_CONTRAST,
        ),
        success: ensure_all(success_raw, &[background, surface], TEXT_CONTRAST),
        border,
        input_border: ensure_all(
            mix(border, foreground, 0.35),
            &[background, surface],
            MARK_CONTRAST,
        ),
        // The star shows on the selected row too, so it meets AA there.
        star,
        draft_pending_mark,
        draft_failure_mark,
        ui_family: fonts.ui_family.clone(),
        ui_px: fonts.ui_px,
        mono_family: fonts.mono_family.clone(),
        mono_px: fonts.mono_px,
    }
}

/// Every stock Omarchy theme in `stock-themes/`, plus the two built-in
/// themes, for contrast tests elsewhere in the crate.
#[cfg(test)]
pub(crate) fn every_test_theme() -> Vec<Theme> {
    let fonts = Fonts {
        ui_family: None,
        ui_px: 15.0,
        mono_family: None,
        mono_px: 13.0,
    };
    let mut themes = vec![builtin(true, fonts.clone()), builtin(false, fonts.clone())];
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("stock-themes");
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        let name = path.file_stem().unwrap().to_string_lossy().into_owned();
        themes.push(theme_from_palette(&text, &fonts, name).unwrap());
    }
    themes
}

/// The border for marks a reader follows, like a quote's rule: the theme's
/// border pushed toward the text until it reaches 3:1 non-text contrast on
/// the background and the surface.
pub fn strong_border(theme: &Theme) -> u32 {
    let mut t = 0.16;
    loop {
        let color = mix(theme.background, theme.foreground, t);
        let enough = [theme.background, theme.surface]
            .iter()
            .all(|bg| contrast(color, *bg) >= MARK_CONTRAST);
        if enough || t >= 1.0 {
            return color;
        }
        t = (t + 0.02).min(1.0);
    }
}

const NOTE_TEXT_CONTRAST: f64 = 4.7;

pub(crate) fn note_text(color: u32, background: u32) -> u32 {
    ensure(color, background, NOTE_TEXT_CONTRAST)
}

pub(crate) fn scroll_fade(color: u32, top: bool) -> gpui::Background {
    let solid = gpui::Hsla::from(gpui::rgb(color));
    let clear = gpui::Hsla { a: 0., ..solid };
    gpui::linear_gradient(
        if top { 0. } else { 180. },
        gpui::linear_color_stop(clear, 0.),
        gpui::linear_color_stop(solid, 1.),
    )
}

pub fn contrast_ok(theme: &Theme) -> bool {
    let surfaces = [theme.background, theme.surface];
    for bg in surfaces {
        if contrast(theme.foreground, bg) < TEXT_CONTRAST
            || contrast(theme.dimmed, bg) < TEXT_CONTRAST
            || contrast(theme.accent, bg) < TEXT_CONTRAST
            || contrast(theme.error, bg) < TEXT_CONTRAST
            || contrast(theme.success, bg) < TEXT_CONTRAST
            || contrast(theme.star, bg) < TEXT_CONTRAST
        {
            return false;
        }
    }
    [theme.draft_pending_mark, theme.draft_failure_mark]
        .into_iter()
        .all(|mark| {
            [
                theme.background,
                theme.surface,
                theme.selection,
                theme.inactive_selection,
            ]
            .into_iter()
            .all(|bg| contrast(mark, bg) >= MARK_CONTRAST)
        })
        && [theme.foreground, theme.dimmed, theme.accent, theme.star]
            .into_iter()
            .all(|ink| contrast(ink, theme.inactive_selection) >= TEXT_CONTRAST)
        && [theme.search_match, theme.selected_search_match]
            .into_iter()
            .all(|(fg, fill)| contrast(fg, fill) >= TEXT_CONTRAST)
        && contrast(theme.on_selection, theme.selection) >= TEXT_CONTRAST
        && contrast(theme.star, theme.selection) >= TEXT_CONTRAST
        && contrast(theme.on_selection_dim, theme.selection) >= TEXT_CONTRAST
        && contrast(theme.on_selection_accent, theme.selection) >= TEXT_CONTRAST
        && contrast(theme.recipient_text.0, theme.recipient_surface) >= TEXT_CONTRAST
        && contrast(theme.recipient_text.1, theme.recipient_surface) >= TEXT_CONTRAST
        && contrast(theme.recipient_selection, theme.recipient_surface) >= 1.25
        && contrast(theme.recipient_selected_text.0, theme.recipient_selection) >= TEXT_CONTRAST
        && contrast(theme.recipient_selected_text.1, theme.recipient_selection) >= TEXT_CONTRAST
        && contrast(theme.error, theme.selection) >= TEXT_CONTRAST
        && contrast(theme.foreground, theme.background)
            >= contrast(theme.dimmed, theme.background) + 0.8
        && contrast(theme.on_selection, theme.selection)
            >= contrast(theme.on_selection_dim, theme.selection) + 0.8
        && contrast(theme.note_rule(), theme.background) >= MARK_CONTRAST
        && [theme.dimmed, theme.accent].into_iter().all(|color| {
            contrast(note_text(color, theme.background), theme.background) >= NOTE_TEXT_CONTRAST
        })
        && contrast(strong_border(theme), theme.background) >= MARK_CONTRAST
}

/// Keep the list's usual ink readable even on palettes with a strong selection.
fn quiet_selection(selection: u32, background: u32, inks: [u32; 4], marks: [u32; 2]) -> u32 {
    let readable = |fill| {
        inks.into_iter()
            .all(|ink| contrast(ink, fill) >= TEXT_CONTRAST)
            && marks
                .into_iter()
                .all(|mark| contrast(mark, fill) >= MARK_CONTRAST)
    };
    let half = mix(background, selection, 0.5);
    if readable(half) {
        return half;
    }
    let mut lo = 0.0;
    let mut hi = 0.5;
    let mut best = background;
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        let fill = mix(background, selection, mid);
        if readable(fill) {
            best = fill;
            lo = mid;
        } else {
            hi = mid;
        }
    }
    best
}

/// A thread watching Fell settings, the Omarchy theme, GTK, and Alacritty.
/// It sends `()` (at most every 100 ms) when one of them may have changed,
/// and ends when the receiver is gone. `false` when inotify is unavailable,
/// so the caller polls instead.
pub fn watch(changed: futures::channel::mpsc::UnboundedSender<()>) -> bool {
    watch_dirs(watched_dirs(), changed)
}

/// The inbox also follows the harness file, including a linked dotfile's directory.
pub(crate) fn watch_with_config(
    path: Option<PathBuf>,
    changed: futures::channel::mpsc::UnboundedSender<()>,
) -> bool {
    let base = watched_dirs();
    watch_resolving_dirs(
        move || {
            let mut dirs = base.clone();
            if let Some(path) = &path {
                dirs.extend(crate::settings::watched_dirs(path));
            }
            dirs
        },
        changed,
    )
}

pub fn follow<V: 'static>(
    cx: &mut gpui::Context<V>,
    mut update: impl FnMut(&mut V, Theme, crate::motion::Motion, &mut gpui::Context<V>) + 'static,
) {
    use futures::StreamExt as _;

    let (changed, mut changes) = futures::channel::mpsc::unbounded();
    let watching = watch(changed);
    let settings_path = crate::settings::path();
    let defaults = crate::settings::Values::default();
    let mut previous = crate::settings::Snapshot::read(settings_path.as_deref(), defaults);
    gpui_platform_linux::set_kinetic_scrolling(previous.values.touchpad_momentum);
    cx.spawn(async move |this, cx| {
        loop {
            if watching {
                if changes.next().await.is_none() {
                    break;
                }
            } else {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(1))
                    .await;
            }
            let path = settings_path.clone();
            let (snapshot, next, motion) = cx
                .background_executor()
                .spawn(async move {
                    let snapshot = previous.reload(path.as_deref(), defaults);
                    let settings = snapshot.values;
                    (
                        snapshot,
                        load_with(settings),
                        crate::motion::Motion::for_preference(settings.reduce_motion),
                    )
                })
                .await;
            previous = snapshot;
            // Here rather than in the reload, so it lands in order on this thread.
            gpui_platform_linux::set_kinetic_scrolling(previous.values.touchpad_momentum);
            if this
                .update(cx, |view, cx| update(view, next, motion, cx))
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

/// Each folder holding a file `load` reads, and that folder's parent, so a
/// replaced folder (Omarchy rewrites `current/theme`) is noticed and
/// watched again.
pub(crate) fn watched_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for file in theme_candidates()
        .into_iter()
        .chain(gtk_settings_paths())
        .chain(alacritty_paths())
    {
        let Some(dir) = file.parent() else {
            continue;
        };
        dirs.push(dir.to_path_buf());
        if let Some(parent) = dir.parent() {
            dirs.push(parent.to_path_buf());
        }
    }
    if let Some(path) = crate::settings::path() {
        dirs.extend(crate::settings::watched_dirs(&path));
    }
    if let Ok(registry) = fell_core::accounts::Registry::resolve() {
        dirs.extend(crate::settings::watched_dirs(
            &registry.directory().join("mail.toml"),
        ));
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

pub(crate) fn watch_dirs(
    dirs: Vec<PathBuf>,
    changed: futures::channel::mpsc::UnboundedSender<()>,
) -> bool {
    watch_resolving_dirs(move || dirs.clone(), changed)
}

fn watch_resolving_dirs(
    dirs: impl Fn() -> Vec<PathBuf> + Send + 'static,
    changed: futures::channel::mpsc::UnboundedSender<()>,
) -> bool {
    use notify::{RecursiveMode, Watcher};
    use std::collections::BTreeSet;
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let Ok(mut watcher) =
        notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            if event.is_ok_and(|event| changes_content(&event.kind)) {
                let _ = tx.send(());
            }
        })
    else {
        return false;
    };
    let mut watched_dirs = BTreeSet::new();
    let mut rewatch = move |watcher: &mut notify::RecommendedWatcher| {
        let dirs: BTreeSet<_> = dirs().into_iter().collect();
        for dir in watched_dirs.difference(&dirs) {
            let _ = watcher.unwatch(dir);
        }
        watched_dirs = dirs;
        watched_dirs
            .iter()
            .filter(|dir| dir.is_dir() && watcher.watch(dir, RecursiveMode::NonRecursive).is_ok())
            .count()
    };
    // Out of inotify watches (or nothing to watch): let the caller poll.
    if rewatch(&mut watcher) == 0 {
        return false;
    }
    std::thread::Builder::new()
        .name("fell-config-watch".into())
        .spawn(move || {
            loop {
                match rx.recv_timeout(std::time::Duration::from_secs(1)) {
                    Ok(()) => {}
                    // Nothing changed. Stop once the window is gone.
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if changed.is_closed() {
                            break;
                        }
                        continue;
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
                // A config edit can write several files. Settle, then reload once.
                std::thread::sleep(std::time::Duration::from_millis(100));
                while rx.try_recv().is_ok() {}
                rewatch(&mut watcher);
                if changed.unbounded_send(()).is_err() {
                    break;
                }
            }
        })
        .is_ok()
}

/// Reload on content or permission changes. Ignore reads from our own reload.
fn changes_content(kind: &notify::EventKind) -> bool {
    !matches!(kind, notify::EventKind::Access(_))
}

fn theme_candidates() -> Vec<PathBuf> {
    if let Ok(raw) = env::var("FELL_OMARCHY_THEME") {
        let path = PathBuf::from(raw);
        if path.is_dir() {
            return vec![path.join("colors.toml")];
        }
        return vec![path];
    }
    let home = home_dir();
    vec![
        home.join(".local/state/omarchy/current/theme/colors.toml"),
        home.join(".config/omarchy/current/theme/colors.toml"),
    ]
}

fn palette_name(path: &Path) -> String {
    path.parent()
        .and_then(|dir| dir.file_name())
        .and_then(|name| name.to_str())
        .filter(|name| *name != "theme")
        .unwrap_or("Omarchy")
        .to_string()
}

pub(crate) const DEFAULT_UI_FAMILY: &str = "DejaVu Sans";

fn load_fonts() -> Fonts {
    let mut fonts = Fonts {
        // A face with a real bold cut, so unread rows are heavier than read ones
        // even when Omarchy has not named a UI font.
        ui_family: Some(DEFAULT_UI_FAMILY.into()),
        ui_px: 15.0,
        mono_family: Some("DejaVu Sans Mono".into()),
        mono_px: 13.0,
    };
    for path in gtk_settings_paths() {
        if let Ok(text) = fs::read_to_string(&path)
            && let Some((family, px)) = gtk_font(&text)
        {
            fonts.ui_family = Some(family);
            fonts.ui_px = px;
            break;
        }
    }
    for path in alacritty_paths() {
        if let Ok(text) = fs::read_to_string(&path) {
            let (family, size) = alacritty_font(&text);
            if fonts.mono_family.is_none() {
                fonts.mono_family = family;
            }
            if let Some(size) = size {
                fonts.mono_px = size;
            }
            break;
        }
    }
    if let Ok(family) = env::var("FELL_UI_FONT")
        && !family.is_empty()
    {
        fonts.ui_family = Some(family);
    }
    if let Ok(px) = env::var("FELL_UI_FONT_PX")
        && let Ok(px) = px.parse::<f32>()
    {
        fonts.ui_px = px;
    }
    if let Ok(family) = env::var("FELL_MONO_FONT")
        && !family.is_empty()
    {
        fonts.mono_family = Some(family);
    }
    if let Ok(px) = env::var("FELL_MONO_FONT_PX")
        && let Ok(px) = px.parse::<f32>()
    {
        fonts.mono_px = px;
    }
    fonts
}

fn gtk_settings_paths() -> Vec<PathBuf> {
    let home = home_dir();
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    vec![
        config.join("gtk-3.0/settings.ini"),
        config.join("gtk-4.0/settings.ini"),
    ]
}

fn alacritty_paths() -> Vec<PathBuf> {
    let home = home_dir();
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    vec![
        config.join("alacritty/alacritty.toml"),
        home.join(".config/alacritty/alacritty.toml"),
    ]
}

fn gtk_font(text: &str) -> Option<(String, f32)> {
    for line in text.lines() {
        let line = line.trim();
        let Some(rest) = line.strip_prefix("gtk-font-name") else {
            continue;
        };
        let value = rest.trim().trim_start_matches('=').trim();
        if value.is_empty() {
            continue;
        }
        let mut parts: Vec<&str> = value.split_whitespace().collect();
        let size = parts
            .last()
            .and_then(|token| token.parse::<f32>().ok())
            .unwrap_or(11.0);
        if parts
            .last()
            .and_then(|token| token.parse::<f32>().ok())
            .is_some()
        {
            parts.pop();
        }
        let family = parts.join(" ");
        if family.is_empty() {
            continue;
        }
        let px = (size * 96.0 / 72.0).clamp(11.0, 22.0);
        return Some((family, px));
    }
    None
}

fn alacritty_font(text: &str) -> (Option<String>, Option<f32>) {
    let mut in_font = false;
    let mut family = None;
    let mut size = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_font = trimmed.starts_with("[font");
            continue;
        }
        if !in_font {
            continue;
        }
        if family.is_none()
            && let Some(value) = value_of(trimmed, "family")
        {
            family = Some(value.trim_matches('"').trim_matches('\'').to_string());
        }
        if size.is_none()
            && let Some(value) = value_of(trimmed, "size")
        {
            size = value.parse().ok();
        }
    }
    (family, size)
}

fn prefers_dark() -> bool {
    if let Ok(value) = env::var("FELL_COLOR_SCHEME") {
        return !value.eq_ignore_ascii_case("light");
    }
    for path in gtk_settings_paths() {
        if let Ok(text) = fs::read_to_string(&path) {
            for line in text.lines() {
                let line = line.trim().replace(' ', "");
                if let Some(value) = line.strip_prefix("gtk-application-prefer-dark-theme=") {
                    return value != "0" && !value.eq_ignore_ascii_case("false");
                }
            }
        }
    }
    true
}

fn home_dir() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

fn parse_palette(text: &str) -> RawPalette {
    let mut colors = HashMap::new();
    let mut mode = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let value = strip_inline_comment(value.trim())
            .trim()
            .trim_matches('"')
            .trim_matches('\'');
        if key == "mode" {
            mode = Some(value.to_string());
            continue;
        }
        if let Some(hex) = parse_hex(value) {
            colors.insert(key, hex);
        }
    }
    RawPalette { mode, colors }
}

fn strip_inline_comment(value: &str) -> &str {
    value.split(" #").next().unwrap_or(value)
}

fn parse_hex(value: &str) -> Option<u32> {
    let hex = value.strip_prefix('#')?;
    match hex.len() {
        6 => u32::from_str_radix(hex, 16).ok(),
        3 => {
            let chars: Vec<char> = hex.chars().collect();
            let expanded: String = chars.iter().flat_map(|ch| [*ch, *ch]).collect();
            u32::from_str_radix(&expanded, 16).ok()
        }
        _ => None,
    }
}

fn color(raw: &RawPalette, keys: &[&str]) -> Option<u32> {
    keys.iter().find_map(|key| raw.colors.get(*key).copied())
}

fn pairs(items: &[(&str, u32)]) -> HashMap<String, u32> {
    items
        .iter()
        .map(|(key, value)| ((*key).to_string(), *value))
        .collect()
}

fn value_of<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (name, value) = line.split_once('=')?;
    if name.trim() == key {
        Some(value.trim())
    } else {
        None
    }
}

fn channel(c: f64) -> f64 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn luminance(rgb: u32) -> f64 {
    let r = ((rgb >> 16) & 255) as f64 / 255.0;
    let g = ((rgb >> 8) & 255) as f64 / 255.0;
    let b = (rgb & 255) as f64 / 255.0;
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

pub fn contrast(a: u32, b: u32) -> f64 {
    let l1 = luminance(a);
    let l2 = luminance(b);
    let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

fn picker_match(dim: u32, accent: u32, row: u32, dark: bool) -> (u32, u32) {
    const MATCH_CONTRAST: f64 = 1.3;
    let dim = ensure(dim, row, if dark { TEXT_CONTRAST } else { 6.0 });
    // Increase the match's contrast against the row until it is also
    // distinguishable in luminance from the surrounding label text.
    let target = MATCH_CONTRAST * contrast(dim, row);
    let matched = ensure(accent, row, target);
    if contrast(matched, row) >= target {
        return (dim, matched);
    }

    // The match is already black or white. Fade the label toward the row,
    // stopping at the AA limit if there is too little room for 1.3:1.
    let quietest = fade_toward(matched, row);
    let dim = push_toward(dim, matched, MATCH_CONTRAST, quietest)
        .map(|(color, _)| color)
        .filter(|&color| contrast(color, row) >= TEXT_CONTRAST)
        .unwrap_or(quietest);
    (dim, matched)
}

pub(crate) fn mix(a: u32, b: u32, t: f64) -> u32 {
    fn mix_channel(a: u32, b: u32, shift: u32, t: f64) -> u32 {
        let av = (a >> shift) & 255;
        let bv = (b >> shift) & 255;
        let mixed = (av as f64 * (1.0 - t) + bv as f64 * t)
            .round()
            .clamp(0.0, 255.0) as u32;
        mixed << shift
    }
    mix_channel(a, b, 16, t) | mix_channel(a, b, 8, t) | mix_channel(a, b, 0, t)
}

const DETAIL_TEXT_CONTRAST: f64 = 5.2;

/// Give small account labels room above the normal text contrast minimum.
pub(crate) fn account_detail_color(color: u32, background: u32) -> u32 {
    ensure(color, background, DETAIL_TEXT_CONTRAST)
}

fn ensure(fg: u32, bg: u32, min: f64) -> u32 {
    if contrast(fg, bg) >= min {
        return fg;
    }
    let dark = push_toward(fg, bg, min, 0x000000);
    let light = push_toward(fg, bg, min, 0x00ffffff);
    match (dark, light) {
        (Some((color, t)), Some((other, other_t))) => {
            if t <= other_t {
                color
            } else {
                other
            }
        }
        (Some((color, _)), None) => color,
        (None, Some((color, _))) => color,
        (None, None) => {
            if contrast(0x000000, bg) >= contrast(0x00ffffff, bg) {
                0x000000
            } else {
                0x00ffffff
            }
        }
    }
}

fn push_toward(fg: u32, bg: u32, min: f64, toward: u32) -> Option<(u32, f64)> {
    if contrast(toward, bg) < min {
        return None;
    }
    let mut lo = 0.0;
    let mut hi = 1.0;
    let mut best = toward;
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        let mixed = mix(fg, toward, mid);
        if contrast(mixed, bg) >= min {
            best = mixed;
            hi = mid;
        } else {
            lo = mid;
        }
    }
    if contrast(best, bg) >= min {
        Some((best, hi))
    } else {
        Some((toward, 1.0))
    }
}

pub(crate) fn ensure_all(fg: u32, backgrounds: &[u32], min: f64) -> u32 {
    let mut color = fg;
    for _ in 0..3 {
        let mut next = color;
        for bg in backgrounds {
            next = ensure(next, *bg, min);
        }
        if next == color {
            break;
        }
        color = next;
    }
    color
}

/// Keep `raw` when black or white text can meet AA on it. Otherwise walk it
/// toward `page` until one of those can, so a light selection stays light.
fn usable_fill(raw: u32, page: u32) -> u32 {
    if can_hold_text(raw) {
        return raw;
    }
    let mut lo = 0.0;
    let mut hi = 1.0;
    let mut best = page;
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        let mixed = mix(raw, page, mid);
        if can_hold_text(mixed) {
            best = mixed;
            hi = mid;
        } else {
            lo = mid;
        }
    }
    if can_hold_text(best) { best } else { page }
}

fn can_hold_text(fill: u32) -> bool {
    contrast(0x000000, fill) >= TEXT_CONTRAST || contrast(0xffffff, fill) >= TEXT_CONTRAST
}

/// Primary text and a dimmer secondary, both at least AA on `surface`.
/// The secondary starts from the theme's muted color and fades toward the
/// surface until it is clearly quieter than the primary.
fn text_pair(primary_raw: u32, dim_raw: u32, surface: u32) -> (u32, u32) {
    let mut primary = ensure(primary_raw, surface, TEXT_CONTRAST);
    let mut dim = fade_toward(dim_raw, surface);
    for _ in 0..10 {
        if contrast(primary, surface) >= contrast(dim, surface) + 0.8
            && contrast(primary, dim) >= 1.2
        {
            break;
        }
        let away = if luminance(surface) > 0.45 {
            0x000000
        } else {
            0xffffff
        };
        primary = ensure(mix(primary, away, 0.22), surface, TEXT_CONTRAST);
        dim = fade_toward(mix(dim, surface, 0.35), surface);
    }
    (primary, dim)
}

/// The quietest color on `surface` that still meets AA, starting from `color`.
fn fade_toward(color: u32, surface: u32) -> u32 {
    let mut lo = 0.0;
    let mut hi = 1.0;
    let mut best = ensure(color, surface, TEXT_CONTRAST);
    for _ in 0..24 {
        let mid = (lo + hi) / 2.0;
        let mixed = mix(color, surface, mid);
        if contrast(mixed, surface) >= TEXT_CONTRAST {
            best = mixed;
            lo = mid;
        } else {
            hi = mid;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_themes_meet_aa() {
        let fonts = Fonts {
            ui_family: None,
            ui_px: 15.0,
            mono_family: None,
            mono_px: 13.0,
        };
        assert!(contrast_ok(&builtin(true, fonts.clone())));
        assert!(contrast_ok(&builtin(false, fonts)));
    }

    #[test]
    fn selected_reader_text_meets_aa_on_every_stock_theme() {
        let fonts = Fonts {
            ui_family: None,
            ui_px: 15.0,
            mono_family: None,
            mono_px: 13.0,
        };
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("stock-themes");
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
                continue;
            }
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let theme =
                theme_from_palette(&fs::read_to_string(&path).unwrap(), &fonts, name.clone())
                    .unwrap_or_else(|| panic!("palette {name}"));
            let highlight = crate::view::reader_selection_color(&theme);
            assert!(
                contrast(highlight, theme.surface) >= 1.39,
                "{name}: the highlight shows on the card"
            );
            // Visual mode's mark on the head stands out as a control does.
            let head = crate::view::reader_selection_head_color(&theme);
            for fill in [highlight, theme.surface] {
                assert!(
                    contrast(head, fill) >= 3.0,
                    "{name}: head mark {head:06x} on {fill:06x}"
                );
            }
            // Body, dimmed history, and links, as the reader recolours them.
            let palette = crate::mail_body::palette(&theme);
            let history = crate::mail_body::history_palette(&theme);
            // The right-click menu's text, as it draws it, on its own fill
            // and on the row under the pointer.
            for (hovered, fill) in [
                (false, theme.recipient_surface),
                (true, theme.recipient_selection),
            ] {
                let (label, key) = crate::view::reader_selection_menu_text(&theme, hovered);
                for text in [label, key] {
                    assert!(
                        contrast(text, fill) >= TEXT_CONTRAST,
                        "{name}: menu {text:06x} on {fill:06x}"
                    );
                }
            }
            for text in [
                theme.foreground,
                theme.dimmed,
                palette.accent,
                history.accent,
            ] {
                let shown = ensure_all(text, &[highlight], TEXT_CONTRAST + 0.05);
                assert!(
                    contrast(shown, highlight) >= TEXT_CONTRAST,
                    "{name}: {text:06x} on {highlight:06x}"
                );
            }
        }
    }

    #[test]
    fn stock_omarchy_themes_meet_aa() {
        let fonts = Fonts {
            ui_family: None,
            ui_px: 15.0,
            mono_family: None,
            mono_px: 13.0,
        };
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("stock-themes");
        let mut count = 0;
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
                continue;
            }
            let text = fs::read_to_string(&path).unwrap();
            let name = path.file_stem().unwrap().to_string_lossy().into_owned();
            let theme = theme_from_palette(&text, &fonts, name.clone())
                .unwrap_or_else(|| panic!("palette {name}"));
            if name == "tokyo-night" {
                assert_eq!(theme.recipient_selected_text.0, 0xc0caf5);
            }
            assert!(
                contrast_ok(&theme),
                "{name} fg {:06x}/{:.2} dim {:06x}/{:.2}/{:.2} accent {:06x}/{:.2} sel {:06x}/{:.2} on {:06x}/{:.2} err {:06x}/{:.2}/sel {:.2} star {:06x}/{:.2}/sel {:.2} bg {:06x} surface {:06x}",
                theme.foreground,
                contrast(theme.foreground, theme.background),
                theme.dimmed,
                contrast(theme.dimmed, theme.background),
                contrast(theme.dimmed, theme.surface),
                theme.accent,
                contrast(theme.accent, theme.background),
                theme.selection,
                contrast(theme.selection, theme.background),
                theme.on_selection,
                contrast(theme.on_selection, theme.selection),
                theme.error,
                contrast(theme.error, theme.background),
                contrast(theme.error, theme.selection),
                theme.star,
                contrast(theme.star, theme.background),
                contrast(theme.star, theme.selection),
                theme.background,
                theme.surface,
            );
            count += 1;
        }
        assert!(count >= 20, "expected the stock Omarchy set, got {count}");
    }

    #[test]
    fn latte_selection_stays_light_and_text_meets_aa() {
        let fonts = Fonts {
            ui_family: None,
            ui_px: 15.0,
            mono_family: None,
            mono_px: 13.0,
        };
        let text = fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("stock-themes/catppuccin-latte.toml"),
        )
        .unwrap();
        let theme = theme_from_palette(&text, &fonts, "catppuccin-latte".into()).unwrap();
        assert!(contrast_ok(&theme));
        assert!(
            luminance(theme.selection) > 0.45,
            "selection {:06x} collapsed into a mid-gray",
            theme.selection
        );
        assert!(contrast(theme.on_selection, theme.selection) >= TEXT_CONTRAST);
        assert!(contrast(theme.on_selection_dim, theme.selection) >= TEXT_CONTRAST);
        assert!(contrast(theme.accent, theme.selection) < TEXT_CONTRAST);
        assert!(contrast(theme.on_selection_accent, theme.selection) >= TEXT_CONTRAST);
        assert_ne!(theme.on_selection_accent, theme.on_selection);
        // The star on the selected row (was #945e13 on #ccd0da, 3.5:1).
        assert!(
            contrast(theme.star, theme.selection) >= TEXT_CONTRAST,
            "star {:06x} on selection {:06x}: {:.2}",
            theme.star,
            theme.selection,
            contrast(theme.star, theme.selection)
        );
        assert!(luminance(theme.dimmed) > luminance(theme.foreground));
        assert!(luminance(theme.on_selection_dim) > luminance(theme.on_selection));
    }

    #[test]
    fn dim_text_on_white_is_lifted() {
        let fonts = Fonts {
            ui_family: None,
            ui_px: 15.0,
            mono_family: None,
            mono_px: 13.0,
        };
        let text = "mode = \"light\"\nbackground = \"#ffffff\"\nforeground = \"#000000\"\naccent = \"#666666\"\ndark_foreground = \"#c0c0c0\"\nselection = \"#c0c0c0\"\nred = \"#dddddd\"\nyellow = \"#eeeeee\"\n";
        let theme = theme_from_palette(text, &fonts, "white".into()).unwrap();
        assert!(contrast(theme.dimmed, theme.background) >= TEXT_CONTRAST);
        assert!(contrast(theme.on_selection, theme.selection) >= TEXT_CONTRAST);
        assert!(contrast_ok(&theme));
        assert!(theme.is_light());
    }

    #[test]
    fn gtk_font_size_is_respected() {
        let (family, px) = gtk_font("gtk-font-name = Adwaita Sans 11\n").unwrap();
        assert_eq!(family, "Adwaita Sans");
        assert!((px - 14.666).abs() < 0.1);
    }

    #[test]
    fn live_mapping_changes_when_the_palette_changes() {
        let fonts = Fonts {
            ui_family: None,
            ui_px: 15.0,
            mono_family: None,
            mono_px: 13.0,
        };
        let dark = theme_from_palette(
            "background = \"#1a1b26\"\nforeground = \"#a9b1d6\"\naccent = \"#7aa2f7\"\n",
            &fonts,
            "tokyo-night".into(),
        )
        .unwrap();
        let light = theme_from_palette(
            "mode = \"light\"\nbackground = \"#eff1f5\"\nforeground = \"#4c4f69\"\naccent = \"#1e66f5\"\n",
            &fonts,
            "catppuccin-latte".into(),
        )
        .unwrap();
        assert_ne!(dark.background, light.background);
        assert!(!dark.is_light());
        assert!(light.is_light());
    }

    fn next_change(rx: &mut futures::channel::mpsc::UnboundedReceiver<()>) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if rx.try_recv().is_ok() {
                return true;
            }
            if std::time::Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn the_watch_follows_a_new_harness_dotfile_and_permission_changes() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("config/fell");
        let dotfiles = root.path().join("dotfiles");
        fs::create_dir_all(&config).unwrap();
        fs::create_dir(&dotfiles).unwrap();
        let path = config.join("agents.toml");
        let target = dotfiles.join("harnesses.toml");
        fs::write(&target, "[panel]\nharness = 'codex'\n").unwrap();

        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        assert!(watch_resolving_dirs(
            {
                let path = path.clone();
                move || crate::settings::watched_dirs(&path)
            },
            tx,
        ));
        symlink(&target, &path).unwrap();
        assert!(next_change(&mut rx), "a new link to the user dotfile");
        assert_eq!(
            crate::agent_config::read(&path).unwrap().selected(),
            Some("codex")
        );

        fs::set_permissions(&target, fs::Permissions::from_mode(0o622)).unwrap();
        assert!(next_change(&mut rx), "the new target's permissions changed");
        assert!(matches!(
            crate::agent_config::read(&path),
            Err(crate::agent_config::Problem::Unsafe(_))
        ));
    }

    #[test]
    fn the_watch_sees_a_rewritten_and_a_replaced_theme_folder() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().to_path_buf();
        let theme = root.join("current/theme");
        fs::create_dir_all(&theme).unwrap();
        fs::write(theme.join("colors.toml"), "background = \"#000000\"\n").unwrap();
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        assert!(watch_dirs(vec![theme.clone(), root.join("current")], tx));
        fs::write(theme.join("colors.toml"), "background = \"#111111\"\n").unwrap();
        assert!(next_change(&mut rx), "a rewritten colors.toml");
        // Replace the folder the way a theme switch can.
        let staged = root.join("current/theme.new");
        fs::create_dir_all(&staged).unwrap();
        fs::write(staged.join("colors.toml"), "background = \"#222222\"\n").unwrap();
        fs::remove_dir_all(&theme).unwrap();
        fs::rename(&staged, &theme).unwrap();
        assert!(next_change(&mut rx), "a replaced theme folder");
        std::thread::sleep(std::time::Duration::from_millis(300));
        while rx.try_recv().is_ok() {}
        fs::write(theme.join("colors.toml"), "background = \"#333333\"\n").unwrap();
        assert!(next_change(&mut rx), "the new folder is watched too");
        // Reading the files, as a reload does, must not signal again.
        std::thread::sleep(std::time::Duration::from_millis(300));
        while rx.try_recv().is_ok() {}
        for _ in 0..5 {
            let _ = fs::read_to_string(theme.join("colors.toml"));
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert!(
            rx.try_recv().is_err(),
            "a reload's own reads woke the watcher"
        );
        drop(rx);
    }

    #[test]
    fn onboarding_controls_meet_contrast_requirements() {
        for theme in every_test_theme() {
            let button = contrast(theme.accent, theme.background);
            let border_on_page = contrast(theme.input_border, theme.background);
            let border_on_input = contrast(theme.input_border, theme.surface);
            assert!(button >= TEXT_CONTRAST, "{}", theme.name);
            assert!(border_on_page >= MARK_CONTRAST, "{}", theme.name);
            assert!(border_on_input >= MARK_CONTRAST, "{}", theme.name);
            println!(
                "{}: primary {button:.2}, input against page {border_on_page:.2}, input fill {border_on_input:.2}",
                theme.name
            );
        }
    }

    #[test]
    fn reader_links_and_image_captions_meet_contrast_on_resting_and_focused_cards() {
        for theme in every_test_theme() {
            let normal = crate::mail_body::palette(&theme);
            let history = crate::mail_body::history_palette(&theme);
            for fill in [theme.background, theme.surface] {
                assert!(
                    contrast(note_text(theme.dimmed, fill), fill) >= NOTE_TEXT_CONTRAST,
                    "{}",
                    theme.name
                );
                for accent in [normal.accent, history.accent] {
                    assert!(
                        contrast(accent, fill) >= LINK_TEXT_CONTRAST,
                        "{}",
                        theme.name
                    );
                }
            }
        }
    }

    #[test]
    fn strong_border_reaches_mark_contrast_on_every_stock_theme() {
        for theme in every_test_theme() {
            let border = strong_border(&theme);
            for bg in [theme.background, theme.surface] {
                assert!(
                    contrast(border, bg) >= MARK_CONTRAST,
                    "{}: {:.2}",
                    theme.name,
                    contrast(border, bg)
                );
            }
            // Still a rule, not text: quieter than the dimmed text.
            assert!(contrast(border, theme.background) <= contrast(theme.dimmed, theme.background));
        }
    }

    #[test]
    fn label_outlines_reach_mark_contrast_on_every_stock_theme() {
        for theme in every_test_theme() {
            let plain = contrast(theme.label_outline(theme.background), theme.background);
            let selected = contrast(theme.label_outline(theme.selection), theme.selection);
            assert!(
                plain >= MARK_CONTRAST && selected >= MARK_CONTRAST,
                "{}: {plain:.3} and {selected:.3}",
                theme.name
            );
            if matches!(theme.name.as_str(), "tokyo-night" | "catppuccin-latte") {
                eprintln!(
                    "{}: {plain:.3} unselected, {selected:.3} selected",
                    theme.name
                );
            }
        }
    }

    #[test]
    fn picker_matches_are_distinct_in_luminance_on_every_stock_theme() {
        for theme in every_test_theme() {
            for (row, (dim, matched)) in [
                (theme.surface, theme.picker_match),
                (theme.selection, theme.selected_picker_match),
            ] {
                let minimum = if theme.is_light() { 6.0 } else { TEXT_CONTRAST };
                let (surrounding, separation) = (contrast(dim, row), contrast(dim, matched));
                assert!(surrounding >= minimum, "{}: {surrounding:.3}", theme.name);
                assert!(contrast(matched, row) >= TEXT_CONTRAST, "{}", theme.name);
                assert!(separation >= 1.3, "{}: {separation:.3}", theme.name);
                if theme.is_light() {
                    assert!(luminance(matched) < luminance(dim), "{}", theme.name);
                }
            }
        }
    }

    #[test]
    fn picker_matches_stay_distinct_on_gray_selections_in_light_themes() {
        let fonts = Fonts {
            ui_family: None,
            ui_px: 15.0,
            mono_family: None,
            mono_px: 13.0,
        };
        for (selection, can_separate) in [(0x767676, false), (0x939393, true)] {
            let palette = format!(
                "mode = \"light\"\nbackground = \"#ffffff\"\nforeground = \"#000000\"\naccent = \"#1e66f5\"\nselection = \"#{selection:06x}\"\n"
            );
            let theme = theme_from_palette(&palette, &fonts, "gray selection".into()).unwrap();
            assert_eq!(theme.selection, selection);
            let (dim, matched) = theme.selected_picker_match;
            let separation = contrast(dim, matched);
            assert!(contrast(dim, selection) >= TEXT_CONTRAST);
            assert_eq!(matched, 0x000000);
            assert!(separation > 1.0, "#{selection:06x}: {separation:.3}");
            assert_eq!(
                separation >= 1.3,
                can_separate,
                "#{selection:06x}: {separation:.3}"
            );
        }
    }
}
