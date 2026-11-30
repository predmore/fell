use std::cell::OnceCell;
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Component, Path, PathBuf};

use rustix::fd::OwnedFd;
use rustix::fs::{self, CWD, FileType, Mode, OFlags, Stat};
use rustix::process::geteuid;

pub(crate) const NOFOLLOW: OFlags = OFlags::PATH.union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

pub(crate) struct TrustedPath {
    uid: u32,
    private_gid: OnceCell<Option<u32>>,
}

impl TrustedPath {
    pub(crate) fn new() -> Self {
        Self {
            uid: geteuid().as_raw(),
            private_gid: OnceCell::new(),
        }
    }

    pub(crate) fn owns(&self, stat: &Stat) -> bool {
        stat.st_uid == 0 || stat.st_uid == self.uid
    }

    pub(crate) fn check_mode(&self, stat: &Stat, ancestor: bool) -> bool {
        trusted_mode(stat.st_mode, stat.st_gid, ancestor, || {
            *self.private_gid.get_or_init(|| private_group(self.uid))
        })
    }

    pub(crate) fn open_directory(&self, path: &Path, ancestor: bool) -> io::Result<OwnedFd> {
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected an absolute directory path",
            ));
        }
        let mut dir = fs::openat(CWD, "/", NOFOLLOW, Mode::empty())?;
        let mut components = path.components().peekable();
        while let Some(component) = components.next() {
            let name = component.as_os_str();
            if component != Component::RootDir {
                dir = fs::openat(&dir, name, NOFOLLOW, Mode::empty())?;
            }
            let stat = fs::fstat(&dir)?;
            match FileType::from_raw_mode(stat.st_mode) {
                FileType::Directory => {}
                FileType::Symlink => {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("directory component {name:?} is a symlink"),
                    ));
                }
                _ => return Err(io::ErrorKind::NotADirectory.into()),
            }
            if !self.owns(&stat) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "directory component {name:?} must be owned by the current user or root"
                    ),
                ));
            }
            if !self.check_mode(&stat, ancestor || components.peek().is_some()) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!(
                        "directory component {name:?} must not be world-writable, shared-group-writable, or sticky"
                    ),
                ));
            }
        }
        Ok(dir)
    }
}

fn trusted_mode(
    mode: u32,
    gid: u32,
    ancestor: bool,
    private_gid: impl FnOnce() -> Option<u32>,
) -> bool {
    // In a trusted sticky ancestor like /tmp, only the directory owner and
    // the entry's owner can replace that entry. The walk checks both owners.
    if mode & 0o1000 != 0 {
        return ancestor;
    }
    mode & 0o002 == 0 && (mode & 0o020 == 0 || private_gid() == Some(gid))
}

/// Recognize the user-private-group convention through NSS. The user's
/// primary and effective GIDs must match, the group must have the user's
/// name, and its explicit member list may only contain that user. Checking
/// the name as well as the list avoids treating groups such as `users` as
/// private when primary members are omitted from the group record.
#[allow(unsafe_code)]
fn private_group(uid: u32) -> Option<u32> {
    use std::ffi::CStr;
    use std::mem::MaybeUninit;
    use std::ptr::null_mut;

    let mut user = MaybeUninit::<libc::passwd>::uninit();
    let mut group = MaybeUninit::<libc::group>::uninit();
    let mut user_result = null_mut();
    let mut group_result = null_mut();
    // Lookup failures, including records too large for these buffers, deny
    // the group-write exception.
    let mut user_buf = vec![0; 16 * 1024];
    let mut group_buf = vec![0; 16 * 1024];
    // SAFETY: both NSS lookups write into caller-owned records and buffers.
    // Read the fields and nul-terminated strings only after successful lookups.
    unsafe {
        let gid = libc::getegid();
        if libc::getpwuid_r(
            uid,
            user.as_mut_ptr(),
            user_buf.as_mut_ptr(),
            user_buf.len(),
            &mut user_result,
        ) != 0
            || user_result.is_null()
            || (*user_result).pw_gid != gid
            || libc::getgrgid_r(
                gid,
                group.as_mut_ptr(),
                group_buf.as_mut_ptr(),
                group_buf.len(),
                &mut group_result,
            ) != 0
            || group_result.is_null()
        {
            return None;
        }
        let name = CStr::from_ptr((*user_result).pw_name);
        let group = &*group_result;
        if CStr::from_ptr(group.gr_name) != name || group.gr_mem.is_null() {
            return None;
        }
        let mut member = group.gr_mem;
        while !(*member).is_null() {
            if CStr::from_ptr(*member) != name {
                return None;
            }
            member = member.add(1);
        }
        Some(gid)
    }
}

pub(crate) fn fd_path(fd: &OwnedFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn permits_only_private_group_write_on_directories_and_files() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("bin");
        let file = dir.join("agent");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(&file, "").unwrap();
        for path in [&dir, &file] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o775)).unwrap();
        }
        let group = fs::stat(&dir).unwrap().st_gid;
        let private = TrustedPath::new();
        private.private_gid.set(Some(group)).unwrap();
        let shared = TrustedPath::new();
        shared.private_gid.set(Some(group.wrapping_add(1))).unwrap();
        assert!(private.open_directory(&dir, false).is_ok());
        assert!(shared.open_directory(&dir, false).is_err());
        let stat = fs::stat(&file).unwrap();
        assert!(private.check_mode(&stat, false));
        assert!(!shared.check_mode(&stat, false));

        for path in [&dir, &file] {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o777)).unwrap();
        }
        assert!(private.open_directory(&dir, false).is_err());
        assert!(!private.check_mode(&fs::stat(&file).unwrap(), false));
    }
}
