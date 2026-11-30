use std::ffi::{CString, OsStr};
use std::io;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use rustix::process::{Pid, Signal, getppid, kill_process_group, set_parent_process_death_signal};

const READY: libc::c_int = 3;

/// A trusted host executable implementing [supervisor_main]. The host may
/// select it with an optional subcommand, such as `fell agent-supervisor`.
#[derive(Debug, Clone)]
pub struct SupervisorSpec {
    /// Absolute path to the supervisor executable.
    pub program: PathBuf,
    pub subcommand: Option<String>,
}

pub(crate) struct PreparedSupervisor {
    program: CString,
    subcommand: Option<CString>,
}

impl PreparedSupervisor {
    pub(crate) fn new(spec: &SupervisorSpec) -> io::Result<Self> {
        if !spec.program.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "the agent supervisor needs an absolute path",
            ));
        }
        Ok(Self {
            program: CString::new(spec.program.as_os_str().as_encoded_bytes())?,
            subcommand: spec
                .subcommand
                .as_ref()
                .map(|arg| CString::new(arg.as_bytes()))
                .transpose()?,
        })
    }

    #[allow(unsafe_code)]
    pub(crate) fn start(&self) -> io::Result<()> {
        let mut pipe = [0; 2];
        // SAFETY: Called in the pre-exec harness leader. All arguments and
        // storage are ready, and the fork and handshake use only raw system
        // operations with no allocations, locks, or libc atfork handlers.
        unsafe {
            let leader = libc::getpid();
            if libc::pipe2(pipe.as_mut_ptr(), libc::O_CLOEXEC) < 0 {
                return Err(io::Error::from_raw_os_error(errno()));
            }
            let [read, write] = pipe;
            // Kernel fork semantics with no shared memory, stack, or TIDs.
            #[cfg(target_arch = "s390x")]
            let args = (0, libc::SIGCHLD);
            #[cfg(not(target_arch = "s390x"))]
            let args = (libc::SIGCHLD, 0);
            let child = libc::syscall(libc::SYS_clone, args.0, args.1, 0, 0, 0);
            if child < 0 {
                let error = errno();
                libc::close(read);
                libc::close(write);
                return Err(io::Error::from_raw_os_error(error));
            }
            if child == 0 {
                self.exec(leader, write);
            }
            libc::close(write);
            let mut byte = 0u8;
            let result = loop {
                match libc::read(read, (&mut byte as *mut u8).cast(), 1) {
                    1 if byte == 1 => break Ok(()),
                    -1 if errno() == libc::EINTR => continue,
                    -1 => break Err(io::Error::from_raw_os_error(errno())),
                    _ => break Err(rustix::io::Errno::IO.into()),
                }
            };
            libc::close(read);
            result
        }
    }

    #[allow(unsafe_code)]
    fn exec(&self, leader: libc::pid_t, ready: libc::c_int) -> ! {
        let mut digits = [0; 11];
        let mut start = digits.len() - 1;
        let mut number = leader as u32;
        while number != 0 {
            start -= 1;
            digits[start] = b'0' + (number % 10) as u8;
            number /= 10;
        }
        let pid = digits[start..].as_ptr().cast();
        let mut argv = [self.program.as_ptr(), pid, null(), null()];
        if let Some(subcommand) = &self.subcommand {
            argv[1] = subcommand.as_ptr();
            argv[2] = pid;
        }
        let env = [null()];
        // SAFETY: This is the forked supervisor before exec. Each string and
        // vector is NUL-terminated and lives through the call. No destructors
        // run in this image.
        unsafe {
            let moved = if ready == READY {
                libc::fcntl(READY, libc::F_SETFD, 0)
            } else {
                libc::dup2(ready, READY)
            };
            if moved < 0 || !close_inherited_fds() {
                libc::_exit(1);
            }
            libc::execve(self.program.as_ptr(), argv.as_ptr(), env.as_ptr());
            libc::_exit(1);
        }
    }
}

#[allow(unsafe_code)]
fn close_inherited_fds() -> bool {
    // SAFETY: The supervisor has its own descriptor table. Keep only the
    // readiness pipe at fd 3. getrlimit writes to valid stack storage.
    unsafe {
        for fd in 0..READY {
            libc::close(fd);
        }
        if libc::syscall(libc::SYS_close_range, (READY + 1) as u32, u32::MAX, 0u32) == 0 {
            return true;
        }
        if errno() != libc::ENOSYS {
            return false;
        }
        let mut limit = std::mem::MaybeUninit::<libc::rlimit>::uninit();
        if libc::getrlimit(libc::RLIMIT_NOFILE, limit.as_mut_ptr()) < 0 {
            return false;
        }
        let end = limit.assume_init().rlim_max.min(libc::c_int::MAX as _) as libc::c_int;
        for fd in READY + 1..end {
            libc::close(fd);
        }
        true
    }
}

#[allow(unsafe_code)]
pub(crate) fn errno() -> libc::c_int {
    // SAFETY: libc returns this thread's initialized errno location.
    unsafe { *libc::__errno_location() }
}

/// Run the in-group supervisor from a host binary's entry point, before
/// initializing the application. Pass the arguments after its subcommand
/// (or after argv[0] for a standalone helper).
#[allow(unsafe_code)]
pub fn supervisor_main(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> ! {
    let mut args = args.into_iter();
    let leader = args.next().and_then(|arg| {
        let id: libc::pid_t = arg.as_ref().to_str()?.parse().ok()?;
        Pid::from_raw(id).filter(|_| id > 1)
    });
    let Some(leader) = leader.filter(|_| args.next().is_none()) else {
        std::process::exit(2);
    };
    // SAFETY: This is the exec'd program. Validate that it is in the intended
    // group and block the signals before arming the parent-death signal.
    unsafe {
        let group = leader.as_raw_pid();
        if libc::getpgrp() != group || libc::getpid() == group {
            libc::_exit(2);
        }
        let mut signals: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut signals);
        libc::sigaddset(&mut signals, libc::SIGUSR1);
        libc::sigaddset(&mut signals, libc::SIGTERM);
        libc::sigaddset(&mut signals, libc::SIGPIPE);
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigprocmask(libc::SIG_BLOCK, &signals, null_mut()) < 0
            || libc::sigaction(libc::SIGUSR1, &action, null_mut()) < 0
            || set_parent_process_death_signal(Some(Signal::USR1)).is_err()
        {
            libc::_exit(1);
        }
        // Ignore the grace-period SIGTERM and wait only for leader death.
        libc::sigdelset(&mut signals, libc::SIGTERM);
        libc::sigdelset(&mut signals, libc::SIGPIPE);
        if getppid() == Some(leader) {
            let byte = 1u8;
            let count = libc::write(READY, (&byte as *const u8).cast(), 1);
            libc::close(READY);
            if count == 1 {
                while libc::sigwaitinfo(&signals, null_mut()) < 0 && errno() == libc::EINTR {}
            } else if getppid() == Some(leader) {
                libc::_exit(1);
            }
        }
        let _ = kill_process_group(leader, Signal::KILL);
        libc::_exit(1);
    }
}
