use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use rustix::fs::{Access, access};
use rustix::process::geteuid;

use crate::HostError;

/// Search absolute PATH entries followed by common install directories.
/// A program specified by path must be absolute.
pub fn resolve_program(name: impl AsRef<Path>) -> Result<PathBuf, HostError> {
    let name = name.as_ref();
    if name.as_os_str().as_encoded_bytes().contains(&b'/') {
        validate_program(name)?;
        return Ok(name.to_owned());
    }
    if name.file_name().is_none() {
        return Err(HostError::NotFound(name.to_owned()));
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
        match check_executable(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if missing(&error) => {}
            Err(error) => {
                refused.get_or_insert_with(|| program_error(&candidate, error));
            }
        }
    }
    Err(refused.unwrap_or_else(|| HostError::NotFound(name.to_owned())))
}

pub(crate) fn validate_program(path: &Path) -> Result<(), HostError> {
    require_absolute("the harness", path)?;
    check_executable(path).map_err(|error| program_error(path, error))
}

pub(crate) fn require_absolute(component: &'static str, path: &Path) -> Result<(), HostError> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(HostError::InvalidPath {
            component,
            path: path.to_owned(),
        })
    }
}

fn check_executable(path: &Path) -> io::Result<()> {
    let metadata = fs::metadata(path)?;
    if !metadata.is_file() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    check_owner_and_mode(&metadata)?;
    Ok(access(path, Access::EXEC_OK)?)
}

pub(crate) fn check_owner_and_mode(metadata: &Metadata) -> io::Result<()> {
    let uid = metadata.uid();
    let message = if uid != 0 && uid != geteuid().as_raw() {
        "must be owned by the current user or root"
    } else if metadata.mode() & 0o002 != 0 {
        "must not be world-writable"
    } else {
        return Ok(());
    };
    Err(io::Error::new(io::ErrorKind::PermissionDenied, message))
}

fn missing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn program_error(path: &Path, error: io::Error) -> HostError {
    if missing(&error) {
        HostError::NotFound(path.to_owned())
    } else if error.kind() == io::ErrorKind::PermissionDenied {
        HostError::NotExecutable(path.to_owned())
    } else {
        HostError::Spawn(error)
    }
}
