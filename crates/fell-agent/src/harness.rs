use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};

use crate::HostError;
use crate::launch_path::{resolve_program, validate_program};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessId {
    ClaudeCode,
    Codex,
    Gemini,
    OpenCode,
    Goose,
    Custom {
        id: String,
        label: String,
        program: String,
        args: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarnessPreset<'a> {
    pub id: &'a str,
    pub label: &'a str,
    pub program: &'a str,
    pub args: &'a [&'a str],
    pub install_hint: &'a str,
}

impl HarnessId {
    pub const BUILT_INS: [Self; 5] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::Gemini,
        Self::OpenCode,
        Self::Goose,
    ];

    pub fn preset(&self) -> Option<HarnessPreset<'static>> {
        let (id, label, program, args, install_hint): (_, _, _, &[_], _) = match self {
            Self::ClaudeCode => (
                "claude-code",
                "Claude Code",
                "claude-agent-acp",
                &[],
                "npm i -g @agentclientprotocol/claude-agent-acp",
            ),
            Self::Codex => (
                "codex",
                "Codex",
                "codex-acp",
                &[],
                "npm i -g @agentclientprotocol/codex-acp",
            ),
            Self::Gemini => (
                "gemini",
                "Gemini CLI",
                "gemini",
                &["--acp"],
                "npm i -g @google/gemini-cli",
            ),
            Self::OpenCode => (
                "opencode",
                "OpenCode",
                "opencode",
                &["acp"],
                "npm i -g opencode-ai",
            ),
            Self::Goose => ("goose", "Goose", "goose", &["acp"], "Goose's installer"),
            Self::Custom { .. } => return None,
        };
        Some(HarnessPreset {
            id,
            label,
            program,
            args,
            install_hint,
        })
    }

    pub fn id(&self) -> &str {
        match self {
            Self::Custom { id, .. } => id,
            _ => self.preset().expect("built-in harness").id,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Custom { label, .. } => label,
            _ => self.preset().expect("built-in harness").label,
        }
    }

    pub fn resolve(&self) -> Result<LaunchSpec, HostError> {
        let (program, args) = match self {
            Self::Custom { program, args, .. } => {
                let program = PathBuf::from(program);
                validate_program(&program)?;
                (program, args.clone())
            }
            _ => {
                let preset = self.preset().expect("built-in harness");
                (
                    resolve_program(preset.program)?,
                    preset.args.iter().map(|arg| (*arg).into()).collect(),
                )
            }
        };
        Ok(LaunchSpec {
            program,
            args,
            cwd: None,
            session_access: false,
            pass_env: Vec::new(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct LaunchSpec {
    /// Absolute path to a regular executable file.
    pub program: PathBuf,
    pub args: Vec<String>,
    /// An absolute directory owned by the current user or root and without
    /// world-write permission. Fell follows symlinks and leaves its files untouched.
    pub cwd: Option<PathBuf>,
    /// Pass the desktop session's runtime directory, D-Bus address and Wayland display.
    pub session_access: bool,
    /// Additional environment names to copy from Fell at start.
    pub pass_env: Vec<String>,
}

pub(crate) type Environment = BTreeMap<OsString, OsString>;

pub(crate) fn child_environment(
    parent: &Environment,
    program_dir: &Path,
    session_access: bool,
    pass_env: &[String],
) -> io::Result<(Environment, Vec<String>)> {
    let mut env: Environment = parent
        .iter()
        .filter(|(key, _)| key.to_str().is_some_and(inherited_by_default))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    if session_access {
        for name in [
            "XDG_RUNTIME_DIR",
            "DBUS_SESSION_BUS_ADDRESS",
            "WAYLAND_DISPLAY",
        ] {
            if let Some(value) = parent.get(OsStr::new(name)) {
                env.insert(name.into(), value.clone());
            }
        }
    }
    let mut ignored = Vec::new();
    for name in pass_env {
        if name.starts_with("FELL_") || !valid_env_name(name) {
            ignored.push(name.clone());
        } else if let Some(value) = parent.get(OsStr::new(name)) {
            env.insert(name.into(), value.clone());
        }
    }

    let paths = env
        .get(OsStr::new("PATH"))
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|path| path.is_absolute())
        .chain(std::iter::once(program_dir.to_owned()));
    let path = std::env::join_paths(paths).map_err(io::Error::other)?;
    env.insert("PATH".into(), path);
    Ok((env, ignored))
}

fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
        && bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
}

fn inherited_by_default(name: &str) -> bool {
    matches!(
        name,
        "HOME"
            | "USER"
            | "LOGNAME"
            | "SHELL"
            | "PATH"
            | "LANG"
            | "LANGUAGE"
            | "TZ"
            | "TMPDIR"
            | "XDG_CONFIG_HOME"
            | "XDG_DATA_HOME"
            | "XDG_CACHE_HOME"
            | "XDG_STATE_HOME"
            | "XDG_CONFIG_DIRS"
            | "XDG_DATA_DIRS"
            | "HTTP_PROXY"
            | "HTTPS_PROXY"
            | "NO_PROXY"
            | "ALL_PROXY"
            | "http_proxy"
            | "https_proxy"
            | "no_proxy"
            | "all_proxy"
            | "SSL_CERT_FILE"
            | "SSL_CERT_DIR"
            | "NODE_EXTRA_CA_CERTS"
    ) || (name.starts_with("LC_") && valid_env_name(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_environment_and_refuses_reserved_or_invalid_names() {
        let program_dir = tempfile::tempdir().unwrap();
        let parent = [
            ("HOME", "/home/test"),
            ("PATH", "/usr/bin"),
            ("LC_COLLATE", "C"),
            ("LANGUAGE", "en"),
            ("HTTP_PROXY", "http://proxy:80"),
            ("https_proxy", "http://proxy:80"),
            ("SSL_CERT_DIR", "/certs"),
            ("ANTHROPIC_API_KEY", "allowed"),
            ("FELL_TEST_SECRET", "private"),
            ("DBUS_SESSION_BUS_ADDRESS", "private"),
            ("XDG_SESSION_ID", "private"),
            ("SSH_AUTH_SOCK", "explicit"),
            ("LC_bad-name", "invalid"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
        .into();
        let (env, refused) = child_environment(
            &parent,
            program_dir.path(),
            false,
            &[
                "ANTHROPIC_API_KEY".into(),
                "SSH_AUTH_SOCK".into(),
                "FELL_TEST_SECRET".into(),
                "a=b".into(),
                "9PREFIX".into(),
                "BAD\0NAME".into(),
                "".into(),
                "MISSING".into(),
            ],
        )
        .unwrap();
        let mut expected: Environment = [
            ("HOME", "/home/test"),
            ("LC_COLLATE", "C"),
            ("LANGUAGE", "en"),
            ("HTTP_PROXY", "http://proxy:80"),
            ("https_proxy", "http://proxy:80"),
            ("SSL_CERT_DIR", "/certs"),
            ("ANTHROPIC_API_KEY", "allowed"),
            ("SSH_AUTH_SOCK", "explicit"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
        .into();
        expected.insert(
            "PATH".into(),
            std::env::join_paths([Path::new("/usr/bin"), program_dir.path()]).unwrap(),
        );
        assert_eq!(env, expected);
        assert_eq!(
            refused,
            ["FELL_TEST_SECRET", "a=b", "9PREFIX", "BAD\0NAME", ""]
        );
    }

    #[test]
    fn drops_only_relative_path_entries_and_appends_the_program_directory() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("bin");
        std::os::unix::fs::symlink("/usr/bin", &link).unwrap();
        let missing = dir.path().join("missing");
        let path = std::env::join_paths(
            ["", ".", "relative", "/usr/bin"]
                .map(Path::new)
                .into_iter()
                .chain([link.as_path(), missing.as_path()]),
        )
        .unwrap();
        let parent = [("PATH".into(), path)].into();
        let (env, _) = child_environment(&parent, Path::new("/usr/bin"), false, &[]).unwrap();
        assert_eq!(
            std::env::split_paths(&env[OsStr::new("PATH")]).collect::<Vec<_>>(),
            [
                PathBuf::from("/usr/bin"),
                link,
                missing,
                PathBuf::from("/usr/bin")
            ]
        );
    }
}
