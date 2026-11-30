use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rustix::fd::{AsRawFd, OwnedFd};
use rustix::fs::{Access, AtFlags, CWD, FileType, Mode, OFlags, accessat, fstat, open};
use rustix::process::geteuid;

use crate::HostError;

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
            Self::Custom { program, args, .. } => (program.as_str(), args.clone()),
            _ => {
                let preset = self.preset().expect("built-in harness");
                (
                    preset.program,
                    preset.args.iter().map(|arg| (*arg).into()).collect(),
                )
            }
        };
        Ok(LaunchSpec {
            program: resolve_program(program)?,
            args,
            cwd: None,
            pass_env: Vec::new(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct LaunchSpec {
    /// Absolute path to a regular executable file.
    pub program: PathBuf,
    pub args: Vec<String>,
    /// An explicit workspace owned by the current user or root, without
    /// symlink components or group or other write permissions on the directory.
    /// Fell leaves its files untouched.
    pub cwd: Option<PathBuf>,
    /// Additional environment names to copy from Fell at start.
    pub pass_env: Vec<String>,
}

/// Search PATH followed by common install directories, without shell expansion.
pub fn resolve_program(name: impl AsRef<Path>) -> Result<PathBuf, HostError> {
    let name = name.as_ref();
    if name.as_os_str().as_encoded_bytes().contains(&b'/') {
        let path = std::path::absolute(name).map_err(HostError::Spawn)?;
        pin_program(&path)?;
        return Ok(path);
    }

    let mut paths: Vec<_> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
        let home = PathBuf::from(home);
        paths.extend(
            [".local/bin", ".npm-global/bin", ".bun/bin", ".cargo/bin"].map(|dir| home.join(dir)),
        );
    }
    paths.push(PathBuf::from("/usr/local/bin"));

    let mut refused = None;
    for dir in paths.into_iter().filter(|dir| dir.is_absolute()) {
        let candidate = dir.join(name);
        match pin_program(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(HostError::NotFound(_)) => {}
            Err(error) => {
                refused.get_or_insert(error);
            }
        }
    }
    Err(refused.unwrap_or_else(|| HostError::NotFound(name.to_owned())))
}

pub(crate) fn pin_program(path: &Path) -> Result<OwnedFd, HostError> {
    let classify = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => {
            HostError::NotFound(path.to_owned())
        }
        io::ErrorKind::PermissionDenied => HostError::NotExecutable(path.to_owned()),
        _ => HostError::Spawn(error),
    };
    let file = open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())
        .map_err(|error| classify(error.into()))?;
    // Opening the path follows installation symlinks. Check the inode that
    // the launch will use, including its ownership and write permissions.
    let stat = fstat(&file).map_err(|error| classify(error.into()))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile
        || (stat.st_uid != 0 && stat.st_uid != geteuid().as_raw())
        || stat.st_mode & 0o022 != 0
        || !path.parent().is_some_and(safe_search_dir)
    {
        return Err(HostError::NotExecutable(path.to_owned()));
    }
    // Check access to the pinned inode through procfs. Rustix's accessat
    // rejects AT_EMPTY_PATH even on kernels that support it.
    let pinned_path = format!("/proc/self/fd/{}", file.as_raw_fd());
    accessat(CWD, pinned_path, Access::EXEC_OK, AtFlags::EACCESS)
        .map_err(|error| classify(error.into()))?;
    Ok(file)
}

fn safe_search_dir(path: &Path) -> bool {
    path.is_absolute()
        && std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.is_dir() && metadata.permissions().mode() & 0o022 == 0)
}

pub(crate) type Environment = BTreeMap<OsString, OsString>;

pub(crate) fn child_environment(
    parent: &Environment,
    program_dir: &Path,
    pass_env: &[String],
) -> io::Result<(Environment, Vec<String>)> {
    let mut env: Environment = parent
        .iter()
        .filter(|(key, _)| key.to_str().is_some_and(inherited_by_default))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    let mut ignored = Vec::new();
    for name in pass_env {
        if name.starts_with("FELL_") || !valid_env_name(name) {
            ignored.push(name.clone());
        } else if let Some(value) = parent.get(OsStr::new(name)) {
            env.insert(name.into(), value.clone());
        }
    }

    let mut paths: Vec<_> = env
        .get(OsStr::new("PATH"))
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|path| safe_search_dir(path))
        .collect();
    // Keep an existing system directory in its original position. Move a
    // user-owned program directory behind the other PATH entries.
    if !std::fs::metadata(program_dir).is_ok_and(|metadata| metadata.uid() == 0) {
        paths.retain(|path| path != program_dir);
    }
    if !paths.iter().any(|path| path == program_dir) {
        paths.push(program_dir.to_owned());
    }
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
            | "XDG_RUNTIME_DIR"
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
            Path::new("/home/test/.local/bin"),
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
        let expected: Environment = [
            ("HOME", "/home/test"),
            ("PATH", "/usr/bin:/home/test/.local/bin"),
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
        assert_eq!(env, expected);
        assert_eq!(
            refused,
            ["FELL_TEST_SECRET", "a=b", "9PREFIX", "BAD\0NAME", ""]
        );
    }

    #[test]
    fn filters_path_without_moving_existing_system_directories() {
        let parent = [("PATH".into(), ":.:relative:/usr/bin:/bin".into())].into();
        let (env, _) = child_environment(&parent, Path::new("/usr/bin"), &[]).unwrap();
        assert_eq!(env[OsStr::new("PATH")], "/usr/bin:/bin");
    }
}
