use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use rustix::fd::OwnedFd;
use rustix::fs::{self as sys, Access, AtFlags, CWD, Mode, OFlags};
use rustix::process::geteuid;
use tempfile::TempDir;

use crate::harness::Environment;
use crate::launch_path::check_owner_and_mode;

const DIRECTORY: OFlags = OFlags::PATH
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const PRIVATE: Mode = Mode::from_raw_mode(0o700);

pub(crate) struct Workspace {
    pub(crate) path: PathBuf,
    private: Option<PrivateWorkspace>,
}

struct PrivateWorkspace {
    // TempDir resolves its path through the open parent. Drop it before the FD.
    folder: TempDir,
    _parent: OwnedFd,
}

impl Workspace {
    pub(crate) fn prepare(
        cwd: Option<&Path>,
        rules: &str,
        environment: &Environment,
    ) -> io::Result<Self> {
        let uid = geteuid().as_raw();
        if let Some(cwd) = cwd {
            return Self::configured(cwd).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("configured directory {}: {error}", cwd.display()),
                )
            });
        }

        let (anchor, name) = match variable(environment, "XDG_RUNTIME_DIR") {
            Some(runtime) => (runtime.to_owned(), "fell".into()),
            None => (
                variable(environment, "TMPDIR")
                    .unwrap_or(Path::new("/tmp"))
                    .to_owned(),
                format!("fell-{uid}"),
            ),
        };

        if !anchor.is_absolute() || anchor.components().any(|part| part == Component::ParentDir) {
            return Err(refuse(&anchor));
        }
        let is_runtime_dir = variable(environment, "XDG_RUNTIME_DIR").is_some();
        let anchor_fd = sys::open(&anchor, DIRECTORY, Mode::empty())?;
        let stat = sys::fstat(&anchor_fd)?;
        if is_runtime_dir {
            if stat.st_uid != uid || stat.st_mode & 0o022 != 0 {
                return Err(refuse(&anchor));
            }
        } else if (stat.st_uid != 0 && stat.st_uid != uid)
            || (stat.st_mode & 0o022 != 0 && stat.st_mode & 0o1000 == 0)
        {
            // A shared temporary directory needs the sticky bit to protect
            // the user-owned Fell directory from replacement.
            return Err(refuse(&anchor));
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
            private: Some(PrivateWorkspace {
                folder,
                _parent: agent,
            }),
        })
    }

    fn configured(cwd: &Path) -> io::Result<Self> {
        if !cwd.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "must be an absolute path",
            ));
        }
        let metadata = fs::metadata(cwd)?;
        if !metadata.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
        check_owner_and_mode(&metadata)?;
        sys::accessat(CWD, cwd, Access::EXEC_OK, AtFlags::EACCESS)?;
        Ok(Self {
            path: cwd.to_owned(),
            private: None,
        })
    }

    pub(crate) fn close(self) -> io::Result<()> {
        if let Some(PrivateWorkspace { folder, _parent }) = self.private {
            folder.close()?;
        }
        Ok(())
    }
}

fn fd_path(fd: &OwnedFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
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
