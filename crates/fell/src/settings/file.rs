//! Safe reads and locked atomic edits for Fell's local preference files.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::ops::Range;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use fell_core::file_lock::try_lock_briefly;

use crate::mailbox;

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn resolve(path: &Path) -> io::Result<PathBuf> {
    if !path.is_symlink() {
        return Ok(path.to_path_buf());
    }
    let target = path.canonicalize()?;
    if account_files(path).any(|account| {
        account
            .canonicalize()
            .is_ok_and(|account| account == target)
    }) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} must not link to an account file", name(path)),
        ));
    }
    Ok(target)
}

fn account_files(path: &Path) -> impl Iterator<Item = PathBuf> {
    let config = path.parent().unwrap_or_else(|| Path::new("."));
    [config.join("account.toml"), config.join("account.toml.bak")]
        .into_iter()
        .chain(
            fs::read_dir(config.join("accounts"))
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path()),
        )
}

#[derive(Debug, PartialEq, Eq)]
struct Source {
    identity: (u64, u64),
    modified: (i64, i64),
    bytes: Vec<u8>,
}

fn identity(meta: &fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

fn stamp(meta: &fs::Metadata) -> (i64, i64) {
    (meta.mtime(), meta.mtime_nsec())
}

#[derive(Clone, Copy)]
pub(crate) enum WriteAccess {
    Any,
    OwnerOnly,
}

fn safe(meta: &fs::Metadata, write_access: WriteAccess) -> bool {
    // SAFETY: geteuid has no arguments and returns the current effective user.
    let user = unsafe { libc::geteuid() };
    meta.is_file()
        && meta.uid() == user
        && (matches!(write_access, WriteAccess::Any) || meta.mode() & 0o022 == 0)
}

fn read_source(
    target: &Path,
    path: &Path,
    write_access: WriteAccess,
) -> io::Result<Option<Source>> {
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(target)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let before = file.metadata()?;
    if !safe(&before, write_access)
        || account_files(path).any(|account| {
            fs::metadata(account).is_ok_and(|meta| identity(&before) == identity(&meta))
        })
    {
        let requirements = match write_access {
            WriteAccess::Any => "a regular file owned by you and separate from account files",
            WriteAccess::OwnerOnly => {
                "a regular file you own, writable only by you and separate from account files"
            }
        };
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} must be {requirements}", name(path)),
        ));
    }
    let mut bytes = Vec::new();
    let mut second = Vec::new();
    file.read_to_end(&mut bytes)?;
    let between = file.metadata()?;
    file.rewind()?;
    file.read_to_end(&mut second)?;
    let after = file.metadata()?;
    let observed = fs::symlink_metadata(target).map_err(|_| changed(path))?;
    if bytes != second
        || [&before, &between, &after, &observed]
            .into_iter()
            .any(|meta| {
                !safe(meta, write_access)
                    || meta.len() != bytes.len() as u64
                    || stamp(meta) != stamp(&before)
            })
        || identity(&before) != identity(&observed)
        || resolve(path)? != target
    {
        return Err(changed(path));
    }
    Ok(Some(Source {
        identity: identity(&before),
        modified: stamp(&before),
        bytes,
    }))
}

fn changed(path: &Path) -> io::Error {
    io::Error::other(format!(
        "{} changed while reading or saving. Try again",
        name(path)
    ))
}

fn utf8(bytes: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(bytes).map_err(|error| {
        let line = 1 + bytes[..error.valid_up_to()]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count();
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("line {line} · Expected UTF-8 text"),
        )
    })
}

pub(crate) fn line_number(text: &str, span: Option<Range<usize>>) -> usize {
    let offset = span.map_or(0, |span| span.start);
    1 + text
        .bytes()
        .take(offset)
        .filter(|byte| *byte == b'\n')
        .count()
}

pub(crate) fn read(path: &Path, write_access: WriteAccess) -> io::Result<Option<String>> {
    let target = resolve(path)?;
    read_source(&target, path, write_access)?
        .map(|source| utf8(&source.bytes).map(str::to_owned))
        .transpose()
}

pub(crate) struct LockedFile<'a> {
    path: &'a Path,
    target: PathBuf,
    before: Option<Source>,
    write_access: WriteAccess,
    _lock: File,
}

impl<'a> LockedFile<'a> {
    pub(crate) fn open(path: &'a Path, write_access: WriteAccess) -> io::Result<Self> {
        let config = path.parent().expect("configuration file has a parent");
        let config_dir = mailbox::private_config_dir(config)?;
        let target = resolve(path)?;
        let dir = target.parent().expect("target file has a parent");
        let lock = if dir == config {
            config_dir
        } else {
            File::open(dir)?
        };
        try_lock_briefly(&lock)?;
        if resolve(path)? != target {
            return Err(changed(path));
        }
        let before = read_source(&target, path, write_access)?;
        Ok(Self {
            path,
            target,
            before,
            write_access,
            _lock: lock,
        })
    }

    pub(crate) fn exists(&self) -> bool {
        self.before.is_some()
    }

    pub(crate) fn text(&self) -> io::Result<Option<&str>> {
        self.before
            .as_ref()
            .map(|source| utf8(&source.bytes))
            .transpose()
    }

    pub(crate) fn write(self, text: &str) -> io::Result<()> {
        let dir = self.target.parent().expect("target file has a parent");
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        if resolve(self.path)? != self.target
            || read_source(&self.target, self.path, self.write_access)
                .map_err(|_| changed(self.path))?
                != self.before
        {
            return Err(changed(self.path));
        }
        if self.before.is_some() {
            file.persist(&self.target)?;
        } else {
            file.persist_noclobber(&self.target)?;
        }
        Ok(())
    }
}
