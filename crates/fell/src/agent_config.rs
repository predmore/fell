//! The user-selected ACP harness and optional overrides in agents.toml.

use std::fmt;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};

use fell_agent::{HarnessId, HarnessPreset, LaunchSpec, resolve_program};
use fell_api::ai::{Locality, valid_harness_id};
use toml_edit::{Document, DocumentMut, Item, Table, TableLike, Value};

use crate::{mailbox, settings::file};

const TEMPLATE: &str = r#"# Choose a preset ID or a custom harness below.
# Presets: claude-code, codex, gemini, opencode, goose.
# [panel]
# harness = "claude-code"

# For presets, only cwd, pass_env, session_access and local can be set.
# A harness can read the values of the variables named in pass_env.
# session_access = true also passes the desktop session (XDG_RUNTIME_DIR,
# DBUS_SESSION_BUS_ADDRESS, WAYLAND_DISPLAY), for a harness that keeps its
# sign-in in the system keyring, as Goose does by default. Off by default.
# [harness.claude-code]
# pass_env = ["ANTHROPIC_API_KEY"]
# local = false # Set true if the harness runs a local model. Fell cannot verify it.

# [harness.my-agent]
# command = "/home/me/bin/my-agent"
# args = ["--acp"]
# cwd = "/home/me/agent-work" # Optional. Omit for a private session folder.
# pass_env = []
# session_access = false
"#;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    selected: Option<String>,
    harnesses: Vec<(String, Harness)>,
}

impl Config {
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    fn harness(&self, id: &str) -> Option<&Harness> {
        self.harnesses
            .iter()
            .find(|(name, _)| name == id)
            .map(|(_, harness)| harness)
    }

    /// The declared locality of a configured harness or built-in preset.
    pub fn locality(&self, id: &str) -> Option<Locality> {
        if let Some(harness) = self.harness(id) {
            Some(harness.locality)
        } else {
            preset(id).map(|_| Locality::Remote)
        }
    }

    fn dangling_selection(&self) -> Option<&str> {
        self.selected().filter(|id| self.locality(id).is_none())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Harness {
    command: Option<PathBuf>,
    args: Vec<String>,
    cwd: Option<PathBuf>,
    pass_env: Vec<String>,
    session_access: bool,
    locality: Locality,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    NotChosen,
    NotInstalled {
        preset: HarnessPreset<'static>,
        install_hint: &'static str,
    },
    Invalid(String),
    Unsafe(String),
    /// The file was read, but writing the change failed (with the OS's
    /// reason): a save error, not a read error.
    Save(String),
}

impl fmt::Display for Problem {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotChosen => out.write_str("No panel harness chosen"),
            Self::NotInstalled { preset, .. } => write!(out, "{} is not installed", preset.label),
            Self::Invalid(message) => write!(out, "Invalid in agents.toml · {message}"),
            Self::Unsafe(message) => write!(out, "Could not read agents.toml · {message}"),
            Self::Save(message) => write!(out, "Could not save agents.toml · {message}"),
        }
    }
}

impl std::error::Error for Problem {}

impl From<io::Error> for Problem {
    fn from(error: io::Error) -> Self {
        match error.kind() {
            io::ErrorKind::InvalidData => Self::Invalid(error.to_string()),
            _ => Self::Unsafe(error.to_string()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub installed: bool,
    pub custom: bool,
}

pub fn path() -> Option<PathBuf> {
    mailbox::config_dir().map(|dir| dir.join("agents.toml"))
}

pub fn current() -> Result<Config, Problem> {
    path().map_or_else(|| Ok(Config::default()), |path| read(&path))
}

/// A missing file is an unconfigured panel. An unsafe or invalid file fails closed.
pub fn read(path: &Path) -> Result<Config, Problem> {
    let text = file::read(path, file::WriteAccess::OwnerOnly)?;
    parse(text.as_deref().unwrap_or_default())
}

pub fn parse(text: &str) -> Result<Config, Problem> {
    let document = document(text)?;
    let config = parse_config(&document)?;
    if let Some(id) = config.dangling_selection() {
        let span = document
            .get("panel")
            .and_then(Item::as_table_like)
            .and_then(|panel| panel.get("harness"))
            .and_then(Item::span);
        return Err(invalid(text, span, format_args!("No harness named {id}")));
    }
    Ok(config)
}

fn document(text: &str) -> Result<Document<&str>, Problem> {
    Document::parse(text).map_err(|error| invalid(text, error.span(), error.message()))
}

fn invalid(text: &str, span: Option<Range<usize>>, message: impl fmt::Display) -> Problem {
    let line = file::line_number(text, span);
    Problem::Invalid(format!("line {line} · {message}"))
}

fn presets() -> impl Iterator<Item = HarnessPreset<'static>> {
    HarnessId::BUILT_INS.iter().filter_map(HarnessId::preset)
}

fn preset(id: &str) -> Option<HarnessPreset<'static>> {
    presets().find(|preset| preset.id == id)
}

fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

fn parse_config(document: &Document<&str>) -> Result<Config, Problem> {
    let text = document.raw();
    let mut config = Config::default();
    for (name, item) in document.iter() {
        let table = item
            .as_table_like()
            .ok_or_else(|| invalid(text, item.span(), format_args!("{name} must be a table")))?;
        match name {
            "panel" => {
                for (key, value) in table.iter() {
                    if key != "harness" {
                        return Err(invalid(
                            text,
                            value.span(),
                            format_args!("Unknown setting panel.{key}"),
                        ));
                    }
                    let id = value
                        .as_str()
                        .filter(|id| valid_harness_id(id))
                        .ok_or_else(|| {
                            invalid(text, value.span(), "panel.harness must be a harness ID")
                        })?;
                    config.selected = Some(id.to_owned());
                }
            }
            "harness" => {
                for (id, item) in table.iter() {
                    if !valid_harness_id(id) {
                        return Err(invalid(
                            text,
                            item.span(),
                            "Harness IDs use lowercase letters, digits and hyphens",
                        ));
                    }
                    config
                        .harnesses
                        .push((id.to_owned(), parse_harness(text, id, item)?));
                }
            }
            _ => {
                return Err(invalid(
                    text,
                    item.span(),
                    format_args!("Unknown setting {name}"),
                ));
            }
        }
    }
    Ok(config)
}

fn parse_harness(text: &str, id: &str, item: &Item) -> Result<Harness, Problem> {
    let table = item.as_table_like().ok_or_else(|| {
        invalid(
            text,
            item.span(),
            format_args!("harness.{id} must be a table"),
        )
    })?;
    let built_in = preset(id).is_some();
    let mut harness = Harness::default();
    for (key, value) in table.iter() {
        match key {
            "command" if !built_in => harness.command = Some(absolute_path(text, key, value)?),
            "args" if !built_in => {
                harness.args = string_list(text, key, value, |arg| !arg.contains('\0'))?;
            }
            "cwd" => harness.cwd = Some(absolute_path(text, key, value)?),
            "pass_env" => harness.pass_env = string_list(text, key, value, valid_env_name)?,
            "session_access" => {
                harness.session_access = value.as_bool().ok_or_else(|| {
                    invalid(
                        text,
                        value.span(),
                        format_args!("session_access must be true or false"),
                    )
                })?;
            }
            "local" => {
                let local = value
                    .as_bool()
                    .ok_or_else(|| invalid(text, value.span(), "local must be true or false"))?;
                harness.locality = if local {
                    Locality::Local
                } else {
                    Locality::Remote
                };
            }
            "command" | "args" => {
                return Err(invalid(
                    text,
                    value.span(),
                    format_args!(
                        "Preset {id} can only set cwd, pass_env, session_access and local"
                    ),
                ));
            }
            _ => {
                return Err(invalid(
                    text,
                    value.span(),
                    format_args!("Unknown setting harness.{id}.{key}"),
                ));
            }
        }
    }
    if !built_in && harness.command.is_none() {
        return Err(invalid(
            text,
            item.span(),
            format_args!("Custom harness {id} needs an absolute command"),
        ));
    }
    Ok(harness)
}

fn absolute_path(text: &str, key: &str, item: &Item) -> Result<PathBuf, Problem> {
    item.as_str()
        .filter(|path| !path.contains('\0') && Path::new(path).is_absolute())
        .map(PathBuf::from)
        .ok_or_else(|| {
            invalid(
                text,
                item.span(),
                format_args!("{key} must be an absolute path"),
            )
        })
}

fn string_list(
    text: &str,
    key: &str,
    item: &Item,
    valid: impl Fn(&str) -> bool,
) -> Result<Vec<String>, Problem> {
    let expected = match key {
        "pass_env" => "an array of environment variable names",
        _ => "an array of strings without NUL bytes",
    };
    let error = |span| invalid(text, span, format_args!("{key} must be {expected}"));
    let array = item.as_array().ok_or_else(|| error(item.span()))?;
    array
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|value| valid(value))
                .map(str::to_owned)
                .ok_or_else(|| error(value.span()))
        })
        .collect()
}

/// Resolve an explicit ID, or the saved choice when `id` is `None`.
/// Reload with [read] before a launch and call this off the UI thread.
pub fn resolve(config: &Config, id: Option<&str>) -> Result<LaunchSpec, Problem> {
    let id = id.or_else(|| config.selected()).ok_or(Problem::NotChosen)?;
    let settings = config.harness(id);
    let (program, args) = if let Some(preset) = preset(id) {
        let program = resolve_program(preset.program).map_err(|_| Problem::NotInstalled {
            preset,
            install_hint: preset.install_hint,
        })?;
        (
            program,
            preset.args.iter().map(|arg| (*arg).to_owned()).collect(),
        )
    } else {
        let harness = settings.ok_or_else(|| Problem::Invalid(format!("No harness named {id}")))?;
        let command = harness.command.as_ref().expect("validated custom command");
        let program =
            resolve_program(command).map_err(|error| Problem::Invalid(error.to_string()))?;
        (program, harness.args.clone())
    };
    Ok(LaunchSpec {
        program,
        args,
        cwd: settings.and_then(|harness| harness.cwd.clone()),
        session_access: settings.is_some_and(|harness| harness.session_access),
        pass_env: settings.map_or_else(Vec::new, |harness| harness.pass_env.clone()),
    })
}

/// Probe installed presets and custom commands off the UI thread.
pub fn choices(config: &Config) -> Vec<Choice> {
    let (mut installed, missing): (Vec<_>, Vec<_>) = presets()
        .map(|preset| Choice {
            id: preset.id.to_owned(),
            label: preset.label.to_owned(),
            installed: resolve_program(preset.program).is_ok(),
            custom: false,
        })
        .partition(|choice| choice.installed);
    installed.extend(missing);
    installed.extend(config.harnesses.iter().filter_map(|(id, harness)| {
        let command = harness.command.as_ref()?;
        Some(Choice {
            id: id.clone(),
            label: id.clone(),
            installed: resolve_program(command).is_ok(),
            custom: true,
        })
    }));
    installed
}

/// Create the commented template if absent and return the path to open in the editor.
pub fn ensure_file(path: &Path) -> Result<PathBuf, Problem> {
    let file = file::LockedFile::open(path, file::WriteAccess::OwnerOnly)?;
    if !file.exists() {
        file.write(TEMPLATE)?;
    }
    Ok(path.to_owned())
}

/// Save an explicit choice while keeping the user's comments and other settings.
pub fn save_choice(path: &Path, id: &str) -> Result<Config, Problem> {
    edit_choice(path, |_| (id.to_owned(), ())).map(|(config, ())| config)
}

/// Forget the saved choice ("Choose another" on a harness that can't run),
/// keeping comments and every other setting. Returns the config without one.
pub fn clear_choice(path: &Path) -> Result<Config, Problem> {
    let file = file::LockedFile::open(path, file::WriteAccess::OwnerOnly)?;
    let text = file.text()?.unwrap_or_default();
    // The choice goes first and the rest is checked after, so a choice that
    // is itself the mistake (`harness = 42`) can still be cleared. A file
    // that's still wrong without it is left as it was.
    let mut edited = document(text)?.into_mut();
    let removed = edited
        .get_mut("panel")
        .and_then(Item::as_table_like_mut)
        .and_then(|panel| panel.remove("harness"))
        .is_some();
    let new_text = edited.to_string();
    let config = parse_config(&document(&new_text)?)?;
    if removed {
        file.write(&new_text)
            .map_err(|error| Problem::Save(error.to_string()))?;
    }
    Ok(config)
}

pub(crate) fn cycle_choice(path: &Path, backwards: bool) -> Result<(Config, Vec<Choice>), Problem> {
    edit_choice(path, |config| {
        let choices = choices(config);
        let len = choices.len();
        let index = match config
            .selected()
            .and_then(|id| choices.iter().position(|choice| choice.id == id))
        {
            Some(index) if backwards => (index + len - 1) % len,
            Some(index) => (index + 1) % len,
            None if backwards => len - 1,
            None => 0,
        };
        (choices[index].id.clone(), choices)
    })
}

fn edit_choice<T>(
    path: &Path,
    choose: impl FnOnce(&Config) -> (String, T),
) -> Result<(Config, T), Problem> {
    let file = file::LockedFile::open(path, file::WriteAccess::OwnerOnly)?;
    let document = document(file.text()?.unwrap_or_default())?;
    let mut config = parse_config(&document)?;
    if config.dangling_selection().is_some() {
        config.selected = None;
    }
    let (id, extra) = choose(&config);
    if config.locality(&id).is_none() {
        return Err(Problem::Invalid(format!("No harness named {id}")));
    }
    if config.selected.as_ref() != Some(&id) {
        let mut document = document.into_mut();
        set_selection(&mut document, &id);
        file.write(&document.to_string())
            .map_err(|error| Problem::Save(error.to_string()))?;
        config.selected = Some(id);
    }
    Ok((config, extra))
}

fn set_selection(document: &mut DocumentMut, id: &str) {
    let panel: &mut dyn TableLike = document
        .entry("panel")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_like_mut()
        .expect("validated panel table");
    let mut value = Value::from(id);
    if let Some(existing) = panel.get_mut("harness") {
        *value.decor_mut() = existing
            .as_value()
            .expect("validated harness ID")
            .decor()
            .clone();
        *existing = Item::Value(value);
    } else {
        panel.insert("harness", Item::Value(value));
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::Command;

    use tempfile::TempDir;

    use super::*;

    const SETTINGS: &str = r#"# Panel preferences
[panel] # next session
harness  =  "claude-code" # keep this comment

[harness.claude-code]
cwd = "/home/me/work"
pass_env = ["ANTHROPIC_API_KEY", "_TEST2"]

[harness.goose]
session_access = true
local = false

[harness.my-agent]
command = "/home/me/bin/my-agent"
args = ["--acp", "one argument with spaces"]
local = true
"#;

    #[test]
    fn parses_preset_overrides_and_custom_commands() {
        assert_eq!(parse("").unwrap(), Config::default());
        assert!(matches!(
            resolve(&Config::default(), None),
            Err(Problem::NotChosen)
        ));
        let config = parse(SETTINGS).unwrap();
        assert_eq!(config.selected(), Some("claude-code"));
        let claude = config.harness("claude-code").unwrap();
        assert_eq!(claude.cwd.as_deref(), Some(Path::new("/home/me/work")));
        assert_eq!(claude.pass_env, ["ANTHROPIC_API_KEY", "_TEST2"]);
        // The desktop session is an opt-in, off unless a table says so.
        assert!(!claude.session_access);
        assert!(config.harness("goose").unwrap().session_access);
        let custom = config.harness("my-agent").unwrap();
        assert_eq!(
            custom.command.as_deref(),
            Some(Path::new("/home/me/bin/my-agent"))
        );
        assert_eq!(custom.args, ["--acp", "one argument with spaces"]);
        assert_eq!(custom.cwd, None);
        assert_eq!(config.locality("goose"), Some(Locality::Remote));
        assert_eq!(config.locality("my-agent"), Some(Locality::Local));
        assert_eq!(config.locality("codex"), Some(Locality::Remote));
        assert_eq!(config.locality("missing"), None);
        let config = parse("[harness.goose]\nlocal = true\n").unwrap();
        assert_eq!(config.locality("goose"), Some(Locality::Local));
    }

    #[test]
    fn invalid_settings_name_the_line() {
        for (text, line, expected) in [
            ("\n[panel]\nharness = [", 3, "expected"),
            ("\n[panel]\nharness = 'Bad'", 3, "harness ID"),
            (
                "\n[panel]\nharness = 'absent'",
                3,
                "No harness named absent",
            ),
            (
                "\n[panel]\ncommand = '/bin/true'",
                3,
                "Unknown setting panel.command",
            ),
            (
                "\n[harness.bad_id]\ncommand = '/bin/true'",
                2,
                "Harness IDs",
            ),
            (
                "\n[harness.local]\nargs = []",
                2,
                "needs an absolute command",
            ),
            (
                "\n[harness.local]\ncommand = 'bin/true'",
                3,
                "command must be an absolute path",
            ),
            (
                "\n[harness.goose]\ncwd = 'work'",
                3,
                "cwd must be an absolute path",
            ),
            (
                "\n[harness.goose]\ncommand = '/bin/true'",
                3,
                "can only set cwd, pass_env, session_access and local",
            ),
            (
                "\n[harness.codex]\nargs = []",
                3,
                "can only set cwd, pass_env, session_access and local",
            ),
            (
                "\n[harness.goose]\nsession_access = 'yes'",
                3,
                "session_access must be true or false",
            ),
            (
                "\n[harness.goose]\nlocal = 'yes'",
                3,
                "local must be true or false",
            ),
            (
                "\n[harness.gemini]\npass_env = [\n  'OK',\n  'bad-key',\n]",
                5,
                "environment variable names",
            ),
            (
                "\n[harness.local]\ncommand = '/bin/true'\nargs = [1]",
                4,
                "array of strings",
            ),
            (
                "\n[harness.local]\ncommand = '/bin/true'\nargs = '--acp'",
                4,
                "array of strings",
            ),
            (
                "\n[harness.opencode]\nexecutable = '/bin/true'",
                3,
                "Unknown setting",
            ),
        ] {
            let error = parse(text).unwrap_err();
            assert!(matches!(&error, Problem::Invalid(_)));
            let message = error.to_string();
            assert!(
                message.contains(&format!("line {line} ·")) && message.contains(expected),
                "{text:?}: {message}"
            );
        }
    }

    #[test]
    fn unsafe_files_never_supply_a_harness() {
        let root = TempDir::new().unwrap();
        let path = root.path().join("agents.toml");
        assert_eq!(read(&path).unwrap(), Config::default());
        fs::write(&path, SETTINGS).unwrap();
        for mode in [0o620, 0o602] {
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            assert!(matches!(read(&path), Err(Problem::Unsafe(_))));
            assert!(matches!(
                save_choice(&path, "goose"),
                Err(Problem::Unsafe(_))
            ));
            assert!(matches!(ensure_file(&path), Err(Problem::Unsafe(_))));
            assert_eq!(fs::read_to_string(&path).unwrap(), SETTINGS);
        }
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        assert!(matches!(read(&path), Err(Problem::Unsafe(_))));
        fs::remove_dir(&path).unwrap();

        let accounts = root.path().join("accounts");
        fs::create_dir(&accounts).unwrap();
        for account in [
            root.path().join("account.toml.bak"),
            accounts.join("jane.toml"),
        ] {
            fs::write(&account, SETTINGS).unwrap();
            symlink(&account, &path).unwrap();
            assert!(matches!(read(&path), Err(Problem::Unsafe(_))));
            assert!(matches!(ensure_file(&path), Err(Problem::Unsafe(_))));
            fs::remove_file(&path).unwrap();

            fs::hard_link(&account, &path).unwrap();
            assert!(matches!(read(&path), Err(Problem::Unsafe(_))));
            fs::remove_file(&path).unwrap();
            assert_eq!(fs::read_to_string(&account).unwrap(), SETTINGS);
        }
    }

    #[test]
    fn saves_only_the_choice_and_keeps_owned_dotfiles_linked() {
        let root = TempDir::new().unwrap();
        let path = root.path().join("config/agents.toml");
        fs::create_dir(path.parent().unwrap()).unwrap();
        let dotfile = root.path().join("dotfile.toml");
        fs::write(&dotfile, SETTINGS).unwrap();
        symlink(&dotfile, &path).unwrap();
        assert_eq!(
            save_choice(&path, "my-agent").unwrap().selected(),
            Some("my-agent")
        );
        assert!(path.is_symlink());
        assert_eq!(
            fs::read_to_string(&dotfile).unwrap(),
            SETTINGS.replacen("\"claude-code\"", "\"my-agent\"", 1)
        );

        let inline = "panel = { harness = \"codex\" } # leave inline\n";
        fs::write(&dotfile, inline).unwrap();
        save_choice(&path, "goose").unwrap();
        assert_eq!(
            fs::read_to_string(&dotfile).unwrap(),
            inline.replace("codex", "goose")
        );
    }

    #[test]
    fn a_failed_write_is_a_save_error_with_the_os_reason() {
        // Fell keeps its own config folder private and writable, so the
        // write fails where a dotfile setup links `agents.toml` into a
        // folder Fell can read but not write.
        let root = TempDir::new().unwrap();
        let config = root.path().join("config");
        fs::create_dir(&config).unwrap();
        let dotfiles = root.path().join("dotfiles");
        fs::create_dir(&dotfiles).unwrap();
        let real = dotfiles.join("agents.toml");
        fs::write(&real, SETTINGS).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o600)).unwrap();
        let path = config.join("agents.toml");
        symlink(&real, &path).unwrap();
        fs::set_permissions(&dotfiles, fs::Permissions::from_mode(0o500)).unwrap();
        // A privileged runner writes through a read-only folder anyway.
        let privileged = fs::write(dotfiles.join("probe"), "").is_ok();
        let result = save_choice(&path, "my-agent");
        fs::set_permissions(&dotfiles, fs::Permissions::from_mode(0o700)).unwrap();
        if privileged {
            return;
        }
        let error = result.unwrap_err();
        let Problem::Save(reason) = &error else {
            panic!("expected a save error, got {error:?}");
        };
        assert!(reason.contains("ermission denied"), "{reason}");
        assert!(
            error
                .to_string()
                .starts_with("Could not save agents.toml · ")
        );
        // The file is as it was.
        assert_eq!(fs::read_to_string(&real).unwrap(), SETTINGS);
    }

    #[test]
    fn choosing_another_forgets_the_choice_and_lists_every_preset() {
        let root = TempDir::new().unwrap();
        let config = root.path().join("config");
        fs::create_dir(&config).unwrap();
        let path = config.join("agents.toml");
        fs::write(&path, SETTINGS).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let cleared = clear_choice(&path).unwrap();
        assert_eq!(cleared.selected(), None);
        // The file keeps its comments and every harness, minus the choice.
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# Panel preferences"), "{text}");
        assert!(text.contains("[harness.my-agent]"), "{text}");
        assert!(!text.contains("harness  =  \"claude-code\""), "{text}");
        assert_eq!(read(&path).unwrap().selected(), None);
        // The chooser lists the presets as well as custom harnesses.
        let ids: Vec<String> = choices(&cleared)
            .into_iter()
            .map(|choice| choice.id)
            .collect();
        for preset in [
            "claude-code",
            "codex",
            "gemini",
            "opencode",
            "goose",
            "my-agent",
        ] {
            assert!(ids.iter().any(|id| id == preset), "{preset} in {ids:?}");
        }
        // Nothing saved: clearing again changes nothing.
        clear_choice(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn a_choice_that_is_itself_the_mistake_can_be_cleared() {
        let root = TempDir::new().unwrap();
        let config = root.path().join("config");
        fs::create_dir(&config).unwrap();
        let path = config.join("agents.toml");
        fs::write(&path, "[panel]\nharness = 42\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read(&path).is_err());
        assert_eq!(clear_choice(&path).unwrap().selected(), None);
        assert_eq!(read(&path).unwrap().selected(), None);
        // Then a preset can be chosen.
        assert_eq!(
            save_choice(&path, "codex").unwrap().selected(),
            Some("codex")
        );
        // A file still wrong without the choice is left alone.
        let broken = "[panel]\nharness = 42\n\n[harness.x]\nfoo = 1\n";
        fs::write(&path, broken).unwrap();
        assert!(clear_choice(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    }

    #[test]
    fn choice_edits_repair_a_dangling_selection() {
        let root = TempDir::new().unwrap();
        let path = root.path().join("agents.toml");
        let dangling = SETTINGS.replacen("\"claude-code\"", "\"old-agent\"", 1);
        fs::write(&path, &dangling).unwrap();

        assert_eq!(
            read(&path),
            Err(Problem::Invalid(
                "line 3 · No harness named old-agent".into()
            ))
        );
        let config = parse_config(&document(&dangling).unwrap()).unwrap();
        assert_eq!(
            resolve(&config, None).unwrap_err(),
            Problem::Invalid("No harness named old-agent".into())
        );

        assert_eq!(
            save_choice(&path, "my-agent").unwrap().selected(),
            Some("my-agent")
        );
        assert_eq!(read(&path).unwrap().selected(), Some("my-agent"));

        for backwards in [false, true] {
            fs::write(&path, &dangling).unwrap();
            let (config, choices) = cycle_choice(&path, backwards).unwrap();
            let expected = if backwards {
                choices.last().unwrap()
            } else {
                &choices[0]
            };
            assert_eq!(config.selected(), Some(expected.id.as_str()));
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                dangling.replacen("old-agent", &expected.id, 1)
            );
        }

        let invalid = format!("{dangling}typo = true\n");
        fs::write(&path, &invalid).unwrap();
        assert!(matches!(
            cycle_choice(&path, false),
            Err(Problem::Invalid(message)) if message.contains("Unknown setting")
        ));
        assert!(matches!(
            save_choice(&path, "goose"),
            Err(Problem::Invalid(message)) if message.contains("Unknown setting")
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }

    #[test]
    fn creates_a_private_template_and_opens_invalid_files_for_repair() {
        let root = TempDir::new().unwrap();
        let path = root.path().join("fell/agents.toml");
        assert_eq!(ensure_file(&path).unwrap(), path);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(read(&path).unwrap(), Config::default());
        let template = fs::read_to_string(&path).unwrap();
        assert!(template.contains("A harness can read the values"));
        assert!(template.contains("# [harness.my-agent]"));

        // Reading a malformed file fails until the editor repairs it.
        fs::write(&path, b"[panel\n").unwrap();
        assert!(matches!(read(&path), Err(Problem::Invalid(_))));
        assert_eq!(ensure_file(&path).unwrap(), path);
        assert_eq!(fs::read(&path).unwrap(), b"[panel\n");
        assert!(matches!(
            save_choice(&path, "goose"),
            Err(Problem::Invalid(_))
        ));
        fs::write(&path, "[panel]\nharness = 'goose'\n").unwrap();
        assert_eq!(read(&path).unwrap().selected(), Some("goose"));
    }

    fn executable(path: &Path) {
        fs::write(path, "#!/bin/sh\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    #[test]
    fn custom_command_must_still_be_a_regular_executable_at_launch() {
        let root = TempDir::new().unwrap();
        let command = root.path().join("my-agent");
        let config = parse(&format!(
            "[panel]\nharness = 'my-agent'\n[harness.my-agent]\ncommand = {:?}\nargs = ['--acp']\n",
            command.to_str().unwrap(),
        ))
        .unwrap();
        assert!(matches!(resolve(&config, None), Err(Problem::Invalid(_))));
        fs::create_dir(&command).unwrap();
        assert!(matches!(resolve(&config, None), Err(Problem::Invalid(_))));
        fs::remove_dir(&command).unwrap();
        executable(&command);
        let launch = resolve(&config, None).unwrap();
        assert_eq!(launch.program, command);
        assert_eq!(launch.args, ["--acp"]);
        fs::set_permissions(&command, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(matches!(resolve(&config, None), Err(Problem::Invalid(_))));
    }

    #[test]
    fn presets_are_looked_up_at_each_launch_and_choices_cycle_in_order() {
        // Exercise the real PATH resolver without changing the test process's environment.
        const FIXTURE: &str = "FELL_TEST_HARNESS_ROOT";
        let Some(fixture) = std::env::var_os(FIXTURE).map(PathBuf::from) else {
            let root = TempDir::new().unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "agent_config::tests::presets_are_looked_up_at_each_launch_and_choices_cycle_in_order"])
                .env(FIXTURE, root.path())
                .env("PATH", root.path().join("bin"))
                .env("HOME", root.path())
                .env("XDG_CONFIG_HOME", root.path().join("config"))
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };

        let path = path().unwrap();
        assert_eq!(path, fixture.join("config/fell/agents.toml"));
        let direct = fixture.join("bin/gemini");
        let fallback = fixture.join(".local/bin/gemini");
        for program in [&direct, &fallback] {
            fs::create_dir_all(program.parent().unwrap()).unwrap();
        }
        executable(&direct);
        let custom = fixture.join("custom");
        executable(&custom);
        let config = parse(&format!(
            "[harness.z-custom]\ncommand = {:?}\n[harness.a-custom]\ncommand = '/absent/command'\n",
            custom.to_str().unwrap(),
        ))
        .unwrap();

        let launch = resolve(&config, Some("gemini")).unwrap();
        assert_eq!(launch.program, direct);
        assert_eq!(launch.args, ["--acp"]);
        fs::rename(&direct, &fallback).unwrap();
        assert_eq!(resolve(&config, Some("gemini")).unwrap().program, fallback);

        let available = choices(&config);
        let rank = |choice: &Choice| match (choice.custom, choice.installed) {
            (false, true) => 0,
            (false, false) => 1,
            (true, _) => 2,
        };
        assert!(
            available
                .windows(2)
                .all(|pair| rank(&pair[0]) <= rank(&pair[1]))
        );
        assert!(
            available
                .iter()
                .any(|choice| choice.id == "gemini" && choice.installed)
        );
        let custom = &available[available.len() - 2..];
        assert_eq!(
            custom
                .iter()
                .map(|choice| choice.id.as_str())
                .collect::<Vec<_>>(),
            ["z-custom", "a-custom"]
        );
        assert!(custom[0].installed);
        assert!(!custom[1].installed);
        if let Some(missing) = available
            .iter()
            .find(|choice| !choice.custom && !choice.installed)
        {
            assert!(matches!(
                resolve(&config, Some(&missing.id)),
                Err(Problem::NotInstalled { preset, install_hint })
                    if preset.id == missing.id && !install_hint.is_empty()
            ));
        }

        ensure_file(&path).unwrap();
        let choices = choices(&Config::default());
        assert_eq!(
            cycle_choice(&path, false).unwrap().0.selected(),
            Some(choices[0].id.as_str())
        );
        assert_eq!(
            cycle_choice(&path, true).unwrap().0.selected(),
            Some(choices.last().unwrap().id.as_str())
        );
        assert_eq!(
            cycle_choice(&path, false).unwrap().0.selected(),
            Some(choices[0].id.as_str())
        );
        assert_eq!(
            cycle_choice(&path, false).unwrap().0.selected(),
            Some(choices[1].id.as_str())
        );
        assert_eq!(
            read(&path).unwrap().selected(),
            Some(choices[1].id.as_str())
        );
    }
}
