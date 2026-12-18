//! The live preferences in settings.toml. Account, keymap and window state
//! still have their own files.

use std::io;
use std::path::{Path, PathBuf};

use fell_core::NotificationMode;
use toml_edit::{DocumentMut, Item, Value};

use crate::agent_layout::PANEL_WIDTH_PX;
use crate::density::Density;
use crate::mailbox;
use crate::motion::Motion;

pub(crate) mod file;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ColorScheme {
    #[default]
    System,
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Preference {
    Theme,
    FontSize,
    Density,
    PaneSplit,
    AgentPanelWidth,
    ReduceMotion,
    TouchpadMomentum,
    ReadDwell,
    WebViewDefault,
    RemoteImages,
    WhichKey,
    Notifications,
}

impl Preference {
    const ALL: [Self; 12] = [
        Self::Theme,
        Self::FontSize,
        Self::Density,
        Self::PaneSplit,
        Self::AgentPanelWidth,
        Self::ReduceMotion,
        Self::TouchpadMomentum,
        Self::ReadDwell,
        Self::WebViewDefault,
        Self::RemoteImages,
        Self::WhichKey,
        Self::Notifications,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::FontSize => "font_size",
            Self::Density => "density",
            Self::PaneSplit => "pane_split",
            Self::AgentPanelWidth => "agent_panel_width",
            Self::ReduceMotion => "reduce_motion",
            Self::TouchpadMomentum => "touchpad_momentum",
            Self::ReadDwell => "read_dwell_ms",
            Self::WebViewDefault => "web_view_for_bulk",
            Self::RemoteImages => "remote_image_prompt",
            Self::WhichKey => "which_key_ms",
            Self::Notifications => "notifications",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Theme => "Theme",
            Self::FontSize => "Font size",
            Self::Density => "Density",
            Self::PaneSplit => "Pane split",
            Self::AgentPanelWidth => "Agent panel width",
            Self::ReduceMotion => "Reduce motion",
            Self::TouchpadMomentum => "Touchpad momentum",
            Self::ReadDwell => "Mark-read delay",
            Self::WebViewDefault => "Web view default",
            Self::RemoteImages => "Remote images",
            Self::WhichKey => "Which-key delay",
            Self::Notifications => "Desktop notifications",
        }
    }

    pub fn command(self) -> &'static str {
        match self {
            Self::Theme => "Settings: Theme",
            Self::FontSize => "Settings: Font size",
            Self::Density => "Settings: Density",
            Self::PaneSplit => "Settings: Pane split",
            Self::AgentPanelWidth => "Settings: Agent panel width",
            Self::ReduceMotion => "Settings: Reduce motion",
            Self::TouchpadMomentum => "Settings: Touchpad momentum",
            Self::ReadDwell => "Settings: Mark-read delay",
            Self::WebViewDefault => "Settings: Web view default",
            Self::RemoteImages => "Settings: Remote images",
            Self::WhichKey => "Settings: Which-key delay",
            Self::Notifications => "Settings: Desktop notifications",
        }
    }

    pub fn description(self, values: Values) -> &'static str {
        match self {
            Self::Theme => "Desktop colors or a Fell theme.",
            Self::FontSize => "Inbox and composer text.",
            Self::Density => "Row spacing in the thread list.",
            Self::PaneSplit => "List width beside the conversation.",
            Self::AgentPanelWidth => "Agent panel width beside the mail panes.",
            Self::ReduceMotion => "Limit interface animations.",
            Self::TouchpadMomentum => "Keep scrolling after a touchpad flick.",
            Self::ReadDwell => "Wait before marking an open thread read.",
            Self::WebViewDefault if values.reading.web_view_for_bulk => {
                "Newsletters open in web view. Senders you set with w keep theirs."
            }
            Self::WebViewDefault => {
                "Mail opens in simple view. Senders you set with w keep theirs."
            }
            Self::RemoteImages if values.reading.remote_image_prompt => {
                "Blocked images get a Load images button. Allowed senders still load."
            }
            Self::RemoteImages => {
                "Images stay blocked unless you allowed the sender. Press i to load once."
            }
            Self::WhichKey => "Wait for shortcut suggestions.",
            Self::Notifications => "What new-mail alerts show.",
        }
    }

    pub fn display(self, values: Values) -> String {
        match self {
            Self::Theme => match values.theme {
                ColorScheme::System => "Follow desktop",
                ColorScheme::Dark => "Dark",
                ColorScheme::Light => "Light",
            }
            .into(),
            Self::FontSize => values
                .font_size
                .map_or_else(|| "System".into(), |px| format!("{px} px")),
            Self::Density => values.density.label().into(),
            Self::PaneSplit => values.pane_split.map_or_else(
                || "Automatic".into(),
                |split| format!("{}%", (split + 5) / 10),
            ),
            Self::AgentPanelWidth => values
                .agent_panel_width
                .map_or_else(|| "Automatic".into(), |width| format!("{width} px")),
            Self::ReduceMotion => match values.reduce_motion {
                None => "Follow desktop",
                Some(true) => "On",
                Some(false) => "Off",
            }
            .into(),
            Self::TouchpadMomentum => if values.touchpad_momentum {
                "On"
            } else {
                "Off"
            }
            .into(),
            Self::ReadDwell => delay_label(values.read_dwell_ms),
            Self::WebViewDefault => if values.reading.web_view_for_bulk {
                "Automatic"
            } else {
                "Simple view"
            }
            .into(),
            Self::RemoteImages => if values.reading.remote_image_prompt {
                "Show prompt"
            } else {
                "Hide prompt"
            }
            .into(),
            Self::WhichKey => delay_label(values.which_key_ms),
            Self::Notifications => match values.notifications {
                NotificationMode::On => "Sender + subject",
                NotificationMode::Private => "Private",
                NotificationMode::Off => "Off",
            }
            .into(),
        }
    }

    fn advance(self, values: Values, backwards: bool) -> Value {
        match self {
            Self::Theme => cycle(
                &["system", "dark", "light"],
                match values.theme {
                    ColorScheme::System => "system",
                    ColorScheme::Dark => "dark",
                    ColorScheme::Light => "light",
                },
                backwards,
            )
            .into(),
            Self::FontSize => match step(
                &[0, 12, 13, 14, 15, 16, 17, 18],
                values.font_size.unwrap_or(0),
                backwards,
            ) {
                0 => Value::from("system"),
                px => Value::from(px as i64),
            },
            Self::Density => values.density.cycle(backwards).as_str().into(),
            Self::PaneSplit => split_value(step_split(
                values.pane_split.unwrap_or(DEFAULT_SPLIT_THOUSANDTHS),
                backwards,
            )),
            Self::AgentPanelWidth => match step(
                &[0, 340, 400, 460, 520, 560],
                values.agent_panel_width.map_or(0, u64::from),
                backwards,
            ) {
                0 => "auto".into(),
                width => Value::from(width as i64),
            },
            Self::ReduceMotion => match cycle(
                &[None, Some(true), Some(false)],
                values.reduce_motion,
                backwards,
            ) {
                Some(reduce) => reduce.into(),
                None => "system".into(),
            },
            Self::TouchpadMomentum => (!values.touchpad_momentum).into(),
            Self::ReadDwell => Value::from(step(
                &[0, 250, 500, 750, 1000, 1500, 2000, 3000, 5000, 10000],
                values.read_dwell_ms,
                backwards,
            ) as i64),
            Self::WebViewDefault => (!values.reading.web_view_for_bulk).into(),
            Self::RemoteImages => (!values.reading.remote_image_prompt).into(),
            Self::WhichKey => Value::from(step(
                &[0, 150, 300, 500, 750, 1000, 1500, 3000, 5000],
                values.which_key_ms,
                backwards,
            ) as i64),
            Self::Notifications => cycle(
                &["on", "private", "off"],
                values.notifications.as_str(),
                backwards,
            )
            .into(),
        }
    }

    fn apply(self, item: &Item, values: &mut Values) -> Option<()> {
        let integer = |range: std::ops::RangeInclusive<u64>| {
            let value = u64::try_from(item.as_integer()?).ok()?;
            range.contains(&value).then_some(value)
        };
        match self {
            Self::Theme => {
                values.theme = match item.as_str()? {
                    "system" => ColorScheme::System,
                    "dark" => ColorScheme::Dark,
                    "light" => ColorScheme::Light,
                    _ => return None,
                };
            }
            Self::FontSize => {
                values.font_size = if item.as_str() == Some("system") {
                    None
                } else {
                    Some(integer(12..=18)?)
                };
            }
            Self::Density => values.density = Density::parse(item.as_str()?)?,
            Self::PaneSplit => {
                let split = item.as_float()?;
                values.pane_split = Some(
                    SPLIT_RANGE
                        .contains(&split)
                        .then(|| (split * 1000.0).round() as u16)?,
                );
            }
            Self::AgentPanelWidth => {
                values.agent_panel_width = if item.as_str() == Some("auto") {
                    None
                } else {
                    let width = u16::try_from(item.as_integer()?).ok()?;
                    Some(PANEL_WIDTH_PX.contains(&width).then_some(width)?)
                };
            }
            Self::ReduceMotion => {
                values.reduce_motion = if item.as_str() == Some("system") {
                    None
                } else {
                    Some(item.as_bool()?)
                };
            }
            Self::TouchpadMomentum => values.touchpad_momentum = item.as_bool()?,
            Self::ReadDwell => values.read_dwell_ms = integer(0..=10_000)?,
            Self::WebViewDefault => values.reading.web_view_for_bulk = item.as_bool()?,
            Self::RemoteImages => values.reading.remote_image_prompt = item.as_bool()?,
            Self::WhichKey => values.which_key_ms = integer(0..=5_000)?,
            Self::Notifications => {
                values.notifications = match item.as_str()? {
                    "on" => NotificationMode::On,
                    "private" => NotificationMode::Private,
                    "off" => NotificationMode::Off,
                    _ => return None,
                };
            }
        }
        Some(())
    }
}

/// The list's share of the window beside the conversation, as the divider
/// allows it to be dragged.
const SPLIT_RANGE: std::ops::RangeInclusive<f64> = 0.22..=0.52;
pub(crate) const MIN_SPLIT: f32 = *SPLIT_RANGE.start() as f32;
pub(crate) const MAX_SPLIT: f32 = *SPLIT_RANGE.end() as f32;
/// [`SPLIT_RANGE`] in thousandths, the unit [`Values::pane_split`] keeps.
pub const SPLIT_THOUSANDTHS: std::ops::RangeInclusive<u16> = 220..=520;
/// Default list share for profiles without a saved split.
const DEFAULT_SPLIT_THOUSANDTHS: u16 = 420;
/// `h` and `l` move the divider in steps of 2 % of the window.
const SPLIT_STEP: u16 = 20;

/// The next whole step from `current`, stopping at either end: a dragged
/// value lands on the nearest step in that direction.
fn step_split(current: u16, backwards: bool) -> u16 {
    let next = if backwards {
        current.div_ceil(SPLIT_STEP) * SPLIT_STEP - SPLIT_STEP
    } else {
        current / SPLIT_STEP * SPLIT_STEP + SPLIT_STEP
    };
    next.clamp(*SPLIT_THOUSANDTHS.start(), *SPLIT_THOUSANDTHS.end())
}

fn split_value(thousandths: u16) -> Value {
    Value::from(f64::from(thousandths) / 1000.0)
}

/// The first saved step from an automatic split whose list takes `share`
/// of the window. An automatic share outside the divider's range only
/// steps back into it, never further out.
pub(crate) fn automatic_split_step(share: f32, backwards: bool) -> Option<u16> {
    if share < MIN_SPLIT {
        return (!backwards).then_some(*SPLIT_THOUSANDTHS.start());
    }
    if share > MAX_SPLIT {
        return backwards.then_some(*SPLIT_THOUSANDTHS.end());
    }
    Some(step_split(split_thousandths(share), backwards))
}

/// A dragged split in thousandths, within the divider's range.
pub fn split_thousandths(split: f32) -> u16 {
    ((split * 1000.0).round() as u16).clamp(*SPLIT_THOUSANDTHS.start(), *SPLIT_THOUSANDTHS.end())
}

fn delay_label(ms: u64) -> String {
    if ms == 0 {
        "Immediately".into()
    } else {
        format!("{ms} ms")
    }
}

fn cycle<T: Copy + PartialEq>(options: &[T], current: T, backwards: bool) -> T {
    let index = options
        .iter()
        .position(|value| *value == current)
        .unwrap_or(0);
    let offset = if backwards { options.len() - 1 } else { 1 };
    options[(index + offset) % options.len()]
}

fn step(options: &[u64], current: u64, backwards: bool) -> u64 {
    if backwards {
        options
            .iter()
            .rev()
            .copied()
            .find(|value| *value < current)
            .unwrap_or(options[options.len() - 1])
    } else {
        options
            .iter()
            .copied()
            .find(|value| *value > current)
            .unwrap_or(options[0])
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadingDefaults {
    pub web_view_for_bulk: bool,
    pub remote_image_prompt: bool,
}

impl Default for ReadingDefaults {
    fn default() -> Self {
        Self {
            web_view_for_bulk: true,
            remote_image_prompt: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Values {
    pub theme: ColorScheme,
    pub font_size: Option<u64>,
    pub density: Density,
    /// A saved list share in thousandths, within [`SPLIT_THOUSANDTHS`].
    /// A legacy value from ui.toml also counts as saved.
    pub pane_split: Option<u16>,
    pub agent_panel_width: Option<u16>,
    /// None follows GTK, even if a legacy environment override is set.
    pub reduce_motion: Option<bool>,
    /// A touchpad flick coasts to a stop after the fingers lift (Wayland).
    pub touchpad_momentum: bool,
    pub read_dwell_ms: u64,
    pub reading: ReadingDefaults,
    pub which_key_ms: u64,
    pub notifications: NotificationMode,
}

impl Default for Values {
    fn default() -> Self {
        Self {
            theme: ColorScheme::System,
            font_size: None,
            density: Density::default(),
            pane_split: None,
            agent_panel_width: None,
            reduce_motion: Motion::environment_preference(),
            touchpad_momentum: true,
            read_dwell_ms: 0,
            reading: ReadingDefaults::default(),
            which_key_ms: 300,
            notifications: NotificationMode::On,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub values: Values,
    pub read_error: Option<String>,
    pub unknown: Vec<String>,
    pub invalid: Vec<(Preference, String)>,
}

impl Snapshot {
    fn parse(document: &DocumentMut, mut values: Values) -> Self {
        let mut invalid = Vec::new();
        for preference in Preference::ALL {
            if let Some(item) = document.get(preference.key())
                && preference.apply(item, &mut values).is_none()
            {
                invalid.push((preference, invalid_label(item)));
            }
        }
        let unknown = document
            .iter()
            .filter(|(key, _)| {
                !Preference::ALL
                    .iter()
                    .any(|preference| preference.key() == *key)
            })
            .map(|(key, _)| key.to_owned())
            .collect();
        Self {
            values,
            read_error: None,
            unknown,
            invalid,
        }
    }

    pub fn notice(&self) -> Option<String> {
        self.read_error.clone().or_else(|| {
            (!self.invalid.is_empty()).then(|| {
                format!(
                    "Invalid in settings.toml · {}",
                    self.invalid
                        .iter()
                        .map(|(key, value)| format!("{} = {value}", key.key()))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
        })
    }

    pub fn read(path: Option<&Path>, defaults: Values) -> Self {
        let fallback = Self::parse(&DocumentMut::new(), defaults);
        fallback.reload(path, defaults)
    }

    pub fn reload(&self, path: Option<&Path>, defaults: Values) -> Self {
        let Some(path) = path else {
            return Self::parse(&DocumentMut::new(), defaults);
        };
        match file::read(path, file::WriteAccess::Any)
            .and_then(|text| parse_document(text.as_deref().unwrap_or_default()))
        {
            Ok(document) => Self::parse(&document, defaults),
            Err(error) => Self {
                read_error: Some(format!("Could not read settings.toml · {error}")),
                ..self.clone()
            },
        }
    }
}

fn invalid_label(item: &Item) -> String {
    let bounded = |text: &str| {
        let mut chars = text.chars();
        let mut label: String = chars.by_ref().take(18).collect();
        if chars.next().is_some() {
            label.push('…');
        }
        crate::present::display_safe(&label)
    };
    if let Some(text) = item.as_str() {
        format!("{:?}", bounded(text))
    } else if let Some(value) = item.as_value() {
        let mut value = value.clone();
        value.decor_mut().clear();
        bounded(&value.to_string())
    } else {
        "Table".into()
    }
}

pub fn path() -> Option<PathBuf> {
    mailbox::config_dir().map(|dir| dir.join("settings.toml"))
}

fn parse_document(text: &str) -> io::Result<DocumentMut> {
    text.parse().map_err(|error: toml_edit::TomlError| {
        let line = file::line_number(text, error.span());
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("TOML syntax error on line {line} · {}", error.message()),
        )
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    Cycle(Preference, bool),
    /// The step to take if the split is still automatic, and the direction
    /// to step if a manual value was saved in the meantime.
    CyclePaneSplit(Option<u16>, bool),
    Notifications(NotificationMode),
    /// The divider was dragged to this split, in thousandths.
    PaneSplit(u16),
    AgentPanelWidth(u16),
}

pub fn save(path: &Path, defaults: Values, edit: Edit) -> io::Result<Snapshot> {
    let file = file::LockedFile::open(path, file::WriteAccess::Any)?;
    let mut document = parse_document(file.text()?.unwrap_or_default())?;
    let (preference, mut value) = match edit {
        Edit::Cycle(preference, backwards) => (
            preference,
            preference.advance(Snapshot::parse(&document, defaults).values, backwards),
        ),
        Edit::CyclePaneSplit(automatic, backwards) => {
            let snapshot = Snapshot::parse(&document, defaults);
            let step = snapshot
                .values
                .pane_split
                .map_or(automatic, |split| Some(step_split(split, backwards)));
            let Some(split) = step else {
                return Ok(snapshot);
            };
            (Preference::PaneSplit, split_value(split))
        }
        Edit::Notifications(mode) => (Preference::Notifications, Value::from(mode.as_str())),
        Edit::PaneSplit(split) => (
            Preference::PaneSplit,
            split_value(split.clamp(*SPLIT_THOUSANDTHS.start(), *SPLIT_THOUSANDTHS.end())),
        ),
        Edit::AgentPanelWidth(width) => (
            Preference::AgentPanelWidth,
            Value::from(i64::from(
                width.clamp(*PANEL_WIDTH_PX.start(), *PANEL_WIDTH_PX.end()),
            )),
        ),
    };
    if let Some(existing) = document.get_mut(preference.key()) {
        let Some(old) = existing.as_value().filter(|old| !old.is_inline_table()) else {
            return Err(io::Error::other(
                "Correct the setting in settings.toml first",
            ));
        };
        *value.decor_mut() = old.decor().clone();
        *existing = Item::Value(value);
    } else {
        document.insert(preference.key(), Item::Value(value));
    }
    file.write(&document.to_string())?;
    Ok(Snapshot::parse(&document, defaults))
}

/// Watch the directory as well as the file's ancestors, since the first
/// settings save may also create the config directory.
pub fn watched_dirs(path: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![];
    for file in std::iter::once(path.to_path_buf()).chain(path.canonicalize().ok()) {
        for dir in file.ancestors().skip(1) {
            dirs.push(dir.to_path_buf());
            if dir.is_dir() {
                break;
            }
        }
    }
    if let Some(parent) = path.parent().and_then(Path::parent) {
        dirs.push(parent.to_path_buf());
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

pub fn appearance() -> Values {
    Snapshot::read(path().as_deref(), Values::default()).values
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    #[test]
    fn touchpad_momentum_defaults_on_cycles_off_and_ignores_bad_values() {
        let defaults = Values::default();
        assert!(defaults.touchpad_momentum);
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");

        let saved = save(
            &path,
            defaults,
            Edit::Cycle(Preference::TouchpadMomentum, false),
        )
        .unwrap();
        assert!(!saved.values.touchpad_momentum);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "touchpad_momentum = false\n"
        );
        assert_eq!(Preference::TouchpadMomentum.display(saved.values), "Off");

        fs::write(&path, "touchpad_momentum = \"fast\"\n").unwrap();
        let invalid = saved.reload(Some(&path), defaults);
        assert!(invalid.values.touchpad_momentum);
        assert_eq!(
            invalid.invalid,
            [(Preference::TouchpadMomentum, "\"fast\"".to_owned())]
        );
    }

    #[test]
    fn reading_defaults_validate_and_persist_independently() {
        let defaults = Values::default();
        let initial = Snapshot::read(None, defaults);
        assert!(initial.values.reading.web_view_for_bulk);
        assert!(initial.values.reading.remote_image_prompt);

        for (preference, invalid_value, backwards) in [
            (Preference::WebViewDefault, "sometimes", false),
            (Preference::RemoteImages, "allow", true),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("settings.toml");
            fs::write(&path, format!("{} = {invalid_value:?}\n", preference.key())).unwrap();
            let invalid = initial.reload(Some(&path), defaults);
            assert_eq!(invalid.values.reading, initial.values.reading);
            assert_eq!(
                invalid.invalid,
                [(preference, format!("{invalid_value:?}"))]
            );

            let saved = save(&path, defaults, Edit::Cycle(preference, backwards)).unwrap();
            assert_eq!(
                saved.values.reading.web_view_for_bulk,
                preference != Preference::WebViewDefault
            );
            assert_eq!(
                saved.values.reading.remote_image_prompt,
                preference != Preference::RemoteImages
            );
            assert!(saved.notice().is_none());
            assert_eq!(Snapshot::read(Some(&path), defaults), saved);
        }
    }

    #[test]
    fn the_agent_panel_width_is_saved_and_loaded_with_the_list_split() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        fs::write(&path, "pane_split = 0.43\n").unwrap();
        let defaults = Values::default();
        assert_eq!(
            Snapshot::read(Some(&path), defaults)
                .values
                .agent_panel_width,
            None
        );
        save(&path, defaults, Edit::AgentPanelWidth(487)).unwrap();
        let settings = Snapshot::read(Some(&path), defaults);
        assert_eq!(settings.values.agent_panel_width, Some(487));
        assert_eq!(settings.values.pane_split, Some(430));
    }

    #[test]
    fn the_first_split_edit_steps_from_the_automatic_share() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        let defaults = Values::default();
        save(&path, defaults, Edit::Cycle(Preference::Density, false)).unwrap();
        let initial = Snapshot::read(Some(&path), defaults);
        assert_eq!(initial.values.pane_split, None);
        assert_eq!(Preference::PaneSplit.display(initial.values), "Automatic");

        let automatic = automatic_split_step(600.0 / 1920.0, true);
        let saved = save(&path, defaults, Edit::CyclePaneSplit(automatic, true)).unwrap();
        assert_eq!(saved.values.pane_split, Some(300));
        assert_eq!(Preference::PaneSplit.display(saved.values), "30%");

        let wider = save(&path, defaults, Edit::CyclePaneSplit(Some(420), false)).unwrap();
        assert_eq!(wider.values.pane_split, Some(320));
        assert_eq!(Snapshot::read(Some(&path), defaults), wider);
    }

    #[test]
    fn an_automatic_split_below_the_manual_floor_can_only_grow() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        let defaults = Values::default();
        let share = 600.0 / 3440.0;
        let step = |backwards| {
            save(
                &path,
                defaults,
                Edit::CyclePaneSplit(automatic_split_step(share, backwards), backwards),
            )
            .unwrap()
            .values
            .pane_split
        };
        assert_eq!(step(true), None);
        assert_eq!(step(false), Some(220));
    }

    #[test]
    fn an_automatic_split_above_the_manual_ceiling_can_only_shrink() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        let defaults = Values::default();
        let share = 1075.0 / 1920.0;
        let step = |backwards| {
            save(
                &path,
                defaults,
                Edit::CyclePaneSplit(automatic_split_step(share, backwards), backwards),
            )
            .unwrap()
            .values
            .pane_split
        };
        assert_eq!(step(false), None);
        assert_eq!(step(true), Some(520));
    }

    #[test]
    fn density_and_pane_split_cycle_save_and_keep_the_dragged_split() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        // The split dragged into ui.toml is the default until settings.toml has one.
        let legacy = Values {
            pane_split: Some(split_thousandths(0.4123)),
            ..Values::default()
        };
        let start = Snapshot::read(Some(&path), legacy);
        assert_eq!(start.values.pane_split, Some(412));
        assert_eq!(start.values.density, Density::Comfortable);
        assert_eq!(Preference::PaneSplit.display(start.values), "41%");
        assert_eq!(Preference::Density.display(start.values), "Comfortable");

        let cycle = |preference, backwards| {
            save(&path, legacy, Edit::Cycle(preference, backwards))
                .unwrap()
                .values
        };
        // A dragged value steps to the next whole 2 % either way.
        assert_eq!(cycle(Preference::PaneSplit, false).pane_split, Some(420));
        assert!(
            fs::read_to_string(&path)
                .unwrap()
                .contains("pane_split = 0.42")
        );
        assert_eq!(cycle(Preference::PaneSplit, true).pane_split, Some(400));
        // Steps stop at the divider's ends instead of wrapping.
        save(&path, legacy, Edit::PaneSplit(517)).unwrap();
        assert_eq!(cycle(Preference::PaneSplit, false).pane_split, Some(520));
        assert_eq!(cycle(Preference::PaneSplit, false).pane_split, Some(520));
        save(&path, legacy, Edit::PaneSplit(223)).unwrap();
        assert_eq!(cycle(Preference::PaneSplit, true).pane_split, Some(220));
        assert_eq!(cycle(Preference::PaneSplit, true).pane_split, Some(220));
        assert_eq!(
            save(&path, legacy, Edit::PaneSplit(900))
                .unwrap()
                .values
                .pane_split,
            Some(520)
        );

        assert_eq!(cycle(Preference::Density, false).density, Density::Spacious);
        assert_eq!(cycle(Preference::Density, false).density, Density::Compact);
        assert_eq!(cycle(Preference::Density, true).density, Density::Spacious);
        let saved = Snapshot::read(Some(&path), legacy);
        assert_eq!(saved.values.density, Density::Spacious);
        assert_eq!(saved.values.pane_split, Some(520));
        assert!(saved.notice().is_none());

        fs::write(&path, "density = 'dense'\npane_split = 0.9\n").unwrap();
        let invalid = Snapshot::read(Some(&path), legacy);
        assert_eq!(invalid.values, legacy);
        assert_eq!(
            invalid.notice().unwrap(),
            r#"Invalid in settings.toml · density = "dense", pane_split = 0.9"#
        );
    }

    #[test]
    fn new_config_and_settings_have_private_permissions() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("fell");
        let path = dir.join("settings.toml");
        let defaults = Values::default();
        save(&path, defaults, Edit::Cycle(Preference::FontSize, false)).unwrap();
        assert_eq!(fs::metadata(dir).unwrap().mode() & 0o777, 0o700);
        assert_eq!(fs::metadata(path).unwrap().mode() & 0o777, 0o600);
    }

    #[test]
    fn reads_and_edits_owned_settings_with_group_or_other_write_access() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        let defaults = Values::default();
        for mode in [0o664, 0o606] {
            fs::write(&path, "read_dwell_ms = 500\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let snapshot = Snapshot::read(Some(&path), defaults);
            assert!(snapshot.notice().is_none());
            assert_eq!(snapshot.values.read_dwell_ms, 500);

            let saved = save(&path, defaults, Edit::Cycle(Preference::FontSize, false)).unwrap();
            assert_eq!(saved.values.font_size, Some(12));
            assert_eq!(saved.values.read_dwell_ms, 500);
            assert_eq!(Snapshot::read(Some(&path), defaults), saved);
        }
    }

    #[test]
    fn settings_symlinks_preserve_owned_dotfiles_and_refuse_account_files() {
        use std::os::unix::fs::symlink;

        let temp = tempfile::tempdir().unwrap();
        let owned = temp.path().join("preferences.toml");
        let config = temp.path().join("settings.toml");
        let account = temp.path().join("account.toml");
        fs::write(&account, "# Existing account\n").unwrap();
        let defaults = Values::default();
        symlink(&account, &config).unwrap();
        assert!(save(&config, defaults, Edit::Cycle(Preference::FontSize, false)).is_err());
        assert_eq!(
            fs::read_to_string(&account).unwrap(),
            "# Existing account\n"
        );

        let path = temp.path().join("fell/settings.toml");
        mailbox::create_mailbox_dirs(path.parent().unwrap()).unwrap();
        fs::write(&owned, "# Existing preferences\n").unwrap();
        symlink(&owned, &path).unwrap();
        save(&path, defaults, Edit::Cycle(Preference::FontSize, false)).unwrap();
        assert!(path.is_symlink());
        let updated = fs::read_to_string(owned).unwrap();
        assert!(updated.contains("# Existing preferences"));
        assert!(updated.contains("font_size = 12"));
    }

    #[test]
    fn completed_in_place_edits_can_shrink_or_empty_the_file() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        let defaults = Values::default();
        let original = "# Reading preferences\nread_dwell_ms = 500\nnotifications = 'private'\n";
        for (edited, dwell, notifications) in [
            (
                "read_dwell_ms = 500\nnotifications = 'private'\n",
                500,
                NotificationMode::Private,
            ),
            (original.trim_end(), 500, NotificationMode::Private),
            (
                "# Reading preferences\nread_dwell_ms = 500\n",
                500,
                defaults.notifications,
            ),
            ("", defaults.read_dwell_ms, defaults.notifications),
        ] {
            fs::write(&path, original).unwrap();
            let previous = Snapshot::read(Some(&path), defaults);
            fs::write(&path, edited).unwrap();
            let next = previous.reload(Some(&path), defaults);
            assert_eq!(next.values.read_dwell_ms, dwell);
            assert_eq!(next.values.notifications, notifications);
            assert!(next.notice().is_none());

            let saved = save(&path, defaults, Edit::Cycle(Preference::FontSize, false)).unwrap();
            assert_eq!(saved.values.read_dwell_ms, dwell);
            assert_eq!(saved.values.notifications, notifications);
            assert_eq!(saved.values.font_size, Some(12));
        }
    }

    #[test]
    fn a_syntax_error_keeps_previous_values_and_a_valid_edit_recovers() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        let defaults = Values::default();
        fs::write(&path, "read_dwell_ms = 500\n").unwrap();
        let previous = Snapshot::read(Some(&path), defaults);
        let broken = "# Reading preferences\nread_dwell_ms = [";
        fs::write(&path, broken).unwrap();

        let next = previous.reload(Some(&path), defaults);
        assert_eq!(next.values, previous.values);
        assert!(
            next.notice()
                .unwrap()
                .contains("TOML syntax error on line 2")
        );
        let error = save(&path, defaults, Edit::Cycle(Preference::FontSize, false)).unwrap_err();
        assert!(error.to_string().contains("TOML syntax error on line 2"));
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);

        fs::write(&path, "read_dwell_ms=250").unwrap();
        let recovered = next.reload(Some(&path), defaults);
        assert_eq!(recovered.values.read_dwell_ms, 250);
        assert!(recovered.notice().is_none());
        assert!(save(&path, defaults, Edit::Cycle(Preference::FontSize, false)).is_ok());
    }

    #[test]
    fn edit_keeps_comments_order_and_unknown_settings_from_latest_disk_contents() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        let original = "# quiet\nwhich_key_ms   =   300 # delay\nfuture = 'spelling'\n\n[other]\nchoice = [1, 2] # saved\n";
        fs::write(&path, original).unwrap();

        let snapshot = save(
            &path,
            Values::default(),
            Edit::Cycle(Preference::WhichKey, false),
        )
        .unwrap();

        assert_eq!(snapshot.values.which_key_ms, 500);
        assert_eq!(snapshot.unknown, ["future", "other"]);
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            original.replace("300", "500")
        );
        assert_eq!(Snapshot::read(Some(&path), Values::default()), snapshot);
    }

    #[test]
    fn reload_applies_first_save_and_atomic_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("fell");
        let path = dir.join("settings.toml");
        let defaults = Values::default();
        let previous = Snapshot::read(Some(&path), defaults);

        save(&path, defaults, Edit::Cycle(Preference::ReadDwell, false)).unwrap();
        let previous = previous.reload(Some(&path), defaults);
        assert_eq!(previous.values.read_dwell_ms, 250);

        let mut edit = tempfile::NamedTempFile::new_in(&dir).unwrap();
        write!(edit, "read_dwell_ms = 1500\nnotifications = 'off'\n").unwrap();
        edit.persist(&path).unwrap();
        let reloaded = previous.reload(Some(&path), defaults);
        assert_eq!(reloaded.values.read_dwell_ms, 1500);
        assert_eq!(reloaded.values.notifications, NotificationMode::Off);
    }

    #[test]
    fn missing_or_bad_keys_keep_legacy_preferences_and_valid_keys_apply() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("settings.toml");
        let legacy = Values {
            which_key_ms: 730,
            read_dwell_ms: 1200,
            reduce_motion: Some(true),
            notifications: NotificationMode::Private,
            ..Values::default()
        };
        assert_eq!(Snapshot::read(Some(&path), legacy).values, legacy);
        fs::write(&path, "which_key_ms = -1\nread_dwell_ms = 'now'\nnotifications = 0\nreduce_motion = 'system'\n").unwrap();
        let bad = Snapshot::read(Some(&path), legacy);
        assert_eq!(
            bad.values,
            Values {
                reduce_motion: None,
                ..legacy
            }
        );
        assert_eq!(
            bad.notice().unwrap(),
            r#"Invalid in settings.toml · read_dwell_ms = "now", which_key_ms = -1, notifications = 0"#
        );

        fs::write(&path, "theme = 'dark'\nwhich_key_ms = [").unwrap();
        let broken = Snapshot::read(Some(&path), legacy);
        assert_eq!(broken.values, legacy);
        assert!(broken.notice().is_some());
        assert!(save(&path, legacy, Edit::Cycle(Preference::Theme, false)).is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "theme = 'dark'\nwhich_key_ms = ["
        );
    }
}
