use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::io::AsRawFd;
use std::path::{Component, Path, PathBuf};

use rustix::fd::OwnedFd;
use rustix::fs::{self as sys, CWD, Mode, OFlags};
use rustix::process::geteuid;
use tempfile::TempDir;

use crate::harness::Environment;

const DIRECTORY: OFlags = OFlags::PATH
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const PRIVATE: Mode = Mode::from_raw_mode(0o700);

pub(crate) struct Workspace {
    pub(crate) path: PathBuf,
    // TempDir resolves its path through the open parent. Drop it before the FD.
    owned: Option<(TempDir, OwnedFd)>,
}

impl Workspace {
    pub(crate) fn prepare(
        cwd: Option<&Path>,
        rules: &str,
        environment: &Environment,
    ) -> io::Result<Self> {
        if let Some(cwd) = cwd {
            return Ok(Self {
                path: std::path::absolute(cwd)?,
                owned: None,
            });
        }

        let uid = geteuid().as_raw();
        let (anchor, name) = match variable(environment, "XDG_RUNTIME_DIR") {
            Some(runtime) => (runtime.to_owned(), "fell".into()),
            None => (
                variable(environment, "TMPDIR")
                    .unwrap_or(Path::new("/tmp"))
                    .to_owned(),
                format!("fell-{uid}"),
            ),
        };

        let anchor_fd = open_anchor(&anchor, uid)?;
        if variable(environment, "XDG_RUNTIME_DIR").is_some() {
            let stat = sys::fstat(&anchor_fd)?;
            if stat.st_uid != uid || stat.st_mode & 0o022 != 0 {
                return Err(refuse(&anchor));
            }
        }

        let fell = private_child(&anchor_fd, &name, uid)?;
        let agent = private_child(&fell, "agent", uid)?;
        let folder = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(fd_path(&agent))?;
        fs::set_permissions(folder.path(), fs::Permissions::from_mode(0o700))?;
        for name in ["AGENTS.md", "CLAUDE.md", "GEMINI.md"] {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(folder.path().join(name))?;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
            file.write_all(rules.as_bytes())?;
        }
        let session_name = folder
            .path()
            .file_name()
            .expect("temp directory has a name");
        let path = anchor.join(name).join("agent").join(session_name);
        Ok(Self {
            path,
            owned: Some((folder, agent)),
        })
    }

    pub(crate) fn close(self) -> io::Result<()> {
        if let Some((folder, _parent)) = self.owned {
            folder.close()?;
        }
        Ok(())
    }
}

fn variable<'a>(environment: &'a Environment, name: &str) -> Option<&'a Path> {
    environment
        .get(OsStr::new(name))
        .filter(|value| !value.is_empty())
        .map(Path::new)
}

fn refuse(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("unsafe runtime directory {}", path.display()),
    )
}

fn open_anchor(path: &Path, uid: u32) -> io::Result<OwnedFd> {
    if !path.is_absolute() {
        return Err(refuse(path));
    }
    let mut dir = sys::openat(CWD, "/", DIRECTORY, Mode::empty())?;
    for component in path.components() {
        match component {
            Component::RootDir => continue,
            Component::Normal(name) => {
                dir = sys::openat(&dir, name, DIRECTORY, Mode::empty())?;
                let stat = sys::fstat(&dir)?;
                let trusted_owner = stat.st_uid == 0 || stat.st_uid == uid;
                let sticky = stat.st_mode & 0o1000 != 0;
                if !trusted_owner || (!sticky && stat.st_mode & 0o022 != 0) {
                    return Err(refuse(path));
                }
            }
            _ => return Err(refuse(path)),
        }
    }
    Ok(dir)
}

fn private_child(parent: &OwnedFd, name: &str, uid: u32) -> io::Result<OwnedFd> {
    let created = match sys::mkdirat(parent, name, PRIVATE) {
        Ok(()) => true,
        Err(rustix::io::Errno::EXIST) => false,
        Err(err) => return Err(err.into()),
    };
    let child = sys::openat(parent, name, DIRECTORY, Mode::empty())?;
    let stat = sys::fstat(&child)?;
    // The existing Fell root may be searchable for the draft workspace.
    // Reject writable directories rather than fixing their mode after exposure.
    if stat.st_uid != uid || stat.st_mode & 0o022 != 0 {
        return Err(refuse(Path::new(name)));
    }
    if created && stat.st_mode & 0o777 != 0o700 {
        fs::set_permissions(fd_path(&child), fs::Permissions::from_mode(0o700))?;
    }
    Ok(child)
}

fn fd_path(fd: &OwnedFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}
