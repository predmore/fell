use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::net::Shutdown;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{self, Child, Command, Stdio};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};

use rustix::io::{Errno, FdFlags, fcntl_setfd, retry_on_intr};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use rustix::process::{
    Pid, PidfdFlags, Signal, WaitOptions, WaitStatus, getpid, getppid, kill_process, pidfd_open,
    pidfd_send_signal, set_child_subreaper, set_parent_process_death_signal, wait,
};

use crate::harness::{Environment, LaunchSpec};
use crate::process::spawn_harness;

const TERM_GRACE: Duration = Duration::from_secs(2);
const SWEEP_INTERVAL: Duration = Duration::from_millis(10);

/// Run [supervisor_main] in a new instance of the current host executable.
#[derive(Debug, Clone)]
pub struct SupervisorSpec {
    /// The host's dispatch argument, such as `agent-supervisor`.
    pub subcommand: Option<String>,
}

#[allow(unsafe_code)]
pub(crate) fn spawn_supervisor(
    spec: &SupervisorSpec,
    launch: &LaunchSpec,
    cwd: &Path,
    env: Environment,
) -> io::Result<(Child, OwnedFd)> {
    // Bootstrap on fd 0 so the supervisor inherits only stdio. The socket
    // carries the real stdin pipe, the harness environment, and the exec errno.
    // An explicitly passed loader variable must affect only the harness.
    let (mut host, supervisor) = UnixStream::pair()?;
    let (stdin, writer) = io::pipe()?;
    let mut command = Command::new("/proc/self/exe");
    command
        .args(spec.subcommand.iter())
        .arg(getpid().as_raw_pid().to_string())
        .arg(&launch.program)
        .args(&launch.args)
        .current_dir(cwd)
        .env_clear()
        .process_group(0)
        .stdin(OwnedFd::from(supervisor))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // SAFETY: This operation is async-signal-safe and touches only the
    // forked child's descriptor table. Rust's exec-error pipe stays open
    // until exec, and even non-CLOEXEC descriptors cannot enter the supervisor.
    unsafe {
        command.pre_exec(|| {
            if libc::syscall(
                libc::SYS_close_range,
                3u32,
                u32::MAX,
                libc::CLOSE_RANGE_CLOEXEC,
            ) == 0
            {
                return Ok(());
            }
            // Before Linux 5.11, or under a seccomp profile that predates
            // close_range: mark each descriptor close-on-exec instead.
            let mut limit = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) < 0 {
                return Err(io::Error::last_os_error());
            }
            let end = limit.rlim_cur.min(65_536) as libc::c_int;
            for fd in 3..end {
                let flags = libc::fcntl(fd, libc::F_GETFD);
                if flags >= 0 {
                    libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
                }
            }
            Ok(())
        });
    }
    let mut child = command.spawn()?;
    // The Command owns a duplicate of the child-side socket.
    drop(command);
    match start_harness(&mut host, stdin.into(), env) {
        Ok(()) => Ok((child, writer.into())),
        Err(error) => {
            drop(host);
            drop(writer);
            // Leave cleanup to the supervisor even if the reply was interrupted.
            let _ = kill_process(Pid::from_child(&child), Signal::TERM);
            let _ = child.wait();
            Err(error)
        }
    }
}

fn start_harness(socket: &mut UnixStream, stdin: OwnedFd, env: Environment) -> io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    let fd = [stdin.as_fd()];
    assert!(control.push(SendAncillaryMessage::ScmRights(&fd)));
    let sent = retry_on_intr(|| {
        sendmsg(
            &*socket,
            &[IoSlice::new(&[0])],
            &mut control,
            SendFlags::NOSIGNAL,
        )
    })?;
    if sent != 1 {
        return Err(Errno::IO.into());
    }
    drop(stdin);
    for (name, value) in env {
        socket.write_all(name.as_encoded_bytes())?;
        socket.write_all(b"=")?;
        socket.write_all(value.as_encoded_bytes())?;
        socket.write_all(b"\0")?;
    }
    socket.shutdown(Shutdown::Write)?;
    let mut reply = [0; size_of::<i32>()];
    socket.read_exact(&mut reply)?;
    match i32::from_ne_bytes(reply) {
        0 => Ok(()),
        errno => Err(io::Error::from_raw_os_error(errno)),
    }
}

fn receive_launch(socket: &mut UnixStream) -> io::Result<(OwnedFd, Environment)> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut byte = [0];
    let message = retry_on_intr(|| {
        recvmsg(
            &*socket,
            &mut [IoSliceMut::new(&mut byte)],
            &mut control,
            RecvFlags::CMSG_CLOEXEC,
        )
    })?;
    if message.bytes != 1 {
        return Err(Errno::IO.into());
    }
    let stdin = control
        .drain()
        .find_map(|message| match message {
            RecvAncillaryMessage::ScmRights(mut fds) => fds.next(),
            _ => None,
        })
        .ok_or(Errno::INVAL)?;
    let mut bytes = Vec::new();
    socket.read_to_end(&mut bytes)?;
    let env = bytes
        .split(|byte| *byte == 0)
        .filter(|var| !var.is_empty())
        .map(|var| {
            let split = var
                .iter()
                .position(|byte| *byte == b'=')
                .ok_or(Errno::INVAL)?;
            Ok((
                OsStr::from_bytes(&var[..split]).to_owned(),
                OsStr::from_bytes(&var[split + 1..]).to_owned(),
            ))
        })
        .collect::<Result<Environment, Errno>>()?;
    Ok((stdin, env))
}

/// Run the harness's parent and subreaper before initializing the host app.
/// Pass the arguments after the subcommand (or after argv[0] for a standalone helper).
pub fn supervisor_main(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> ! {
    let mut args = args.into_iter();
    let parent = args
        .next()
        .and_then(|arg| parse_pid(arg.as_ref().as_encoded_bytes()));
    let program = args.next().map(|arg| arg.as_ref().to_owned());
    let (Some(parent), Some(program)) = (parent, program) else {
        process::exit(2);
    };
    if !Path::new(&program).is_absolute() {
        process::exit(2);
    }
    let args = args.map(|arg| arg.as_ref().to_owned());
    match run(parent, program, args) {
        Ok(status) => mirror_status(status),
        Err(_) => process::exit(1),
    }
}

#[allow(unsafe_code)]
fn run(
    parent: Pid,
    program: OsString,
    args: impl Iterator<Item = OsString>,
) -> io::Result<Option<WaitStatus>> {
    let signals = Signals::block()?;
    set_child_subreaper(Some(getpid()))?;
    set_parent_process_death_signal(Some(Signal::USR1))?;
    if getppid() != Some(parent) {
        return Ok(None);
    }
    // SAFETY: The supervisor starts with the bootstrap socket at fd 0.
    // Take sole ownership of it and make the supervisor non-dumpable.
    let mut socket = unsafe {
        if libc::prctl(libc::PR_SET_DUMPABLE, 0usize, 0usize, 0usize, 0usize) < 0 {
            return Err(io::Error::last_os_error());
        }
        UnixStream::from_raw_fd(libc::STDIN_FILENO)
    };
    fcntl_setfd(&socket, FdFlags::CLOEXEC)?;
    let started = receive_launch(&mut socket).and_then(|(stdin, env)| {
        if getppid() != Some(parent) {
            return Err(Errno::SRCH.into());
        }
        spawn_harness(
            Command::new(program)
                .args(args)
                .env_clear()
                .envs(env)
                .stdin(stdin),
            Some(signals.previous),
        )
    });
    let errno = started
        .as_ref()
        .err()
        .map_or(0, |e| e.raw_os_error().unwrap_or(libc::EINVAL));
    let reply = socket.write_all(&errno.to_ne_bytes());
    drop(socket);
    let harness = Pid::from_child(&started?);
    // SAFETY: No Rust object owns either descriptor in the supervisor.
    // Only the harness and its children should hold the ACP pipe ends now.
    unsafe {
        libc::close(libc::STDOUT_FILENO);
        libc::close(libc::STDERR_FILENO);
    }

    let mut descendants = Descendants {
        harness,
        status: None,
    };
    if reply.is_ok() {
        descendants.watch(parent, &signals);
    }
    descendants.kill_and_reap(&signals);
    Ok(descendants.status)
}

struct Descendants {
    harness: Pid,
    status: Option<WaitStatus>,
}

enum Reap {
    Empty,
    Live,
    More,
}

impl Descendants {
    // Reap clone children that ask to notify their parent with a signal
    // other than SIGCHLD, too.
    fn reap(&mut self) -> Reap {
        let options = WaitOptions::NOHANG | WaitOptions::from_bits_retain(libc::__WALL as u32);
        // Recheck the parent and deadlines during sustained child exits.
        for _ in 0..128 {
            match wait(options) {
                Ok(Some((pid, status))) => {
                    if pid == self.harness && (status.exited() || status.signaled()) {
                        self.status = Some(status);
                    }
                }
                Err(Errno::INTR) => continue,
                Err(Errno::CHILD) => return Reap::Empty,
                _ => return Reap::Live,
            }
        }
        Reap::More
    }

    fn watch(&mut self, parent: Pid, signals: &Signals) {
        let mut deadline: Option<Instant> = None;
        loop {
            // PDEATHSIG also fires when Fell's spawning thread exits. Linux
            // keeps the same PPID and rearms the notification on reparenting
            // to a surviving thread of Fell.
            if getppid() != Some(parent) {
                return;
            }
            let remaining = deadline.map(|end| end.saturating_duration_since(Instant::now()));
            if remaining == Some(Duration::ZERO) {
                return;
            }
            let reaped = self.reap();
            if matches!(reaped, Reap::Empty) || (deadline.is_none() && self.status.is_some()) {
                return;
            }
            if matches!(reaped, Reap::More) {
                continue;
            }
            match signals.wait(remaining) {
                Ok(Some(libc::SIGTERM)) if deadline.is_none() => {
                    deadline = Some(Instant::now() + TERM_GRACE);
                    signal_descendants(Signal::TERM);
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => return,
            }
        }
    }

    fn kill_and_reap(&mut self, signals: &Signals) {
        // Stop the tree first: a stopped process can't fork, so nothing new
        // appears between the /proc snapshot and the kill.
        signal_descendants(Signal::STOP);
        signal_descendants(Signal::KILL);
        loop {
            let direct = direct_children();
            for &pid in &direct {
                // A direct child keeps its PID until we reap it, even if it
                // exits between the proc read and the signal.
                let _ = kill_process(pid, Signal::KILL);
            }
            // Killing direct children reparents escapees to this subreaper.
            // Rescan until there are no children left, including late forks.
            match self.reap() {
                Reap::Empty if direct.is_empty() => return,
                Reap::More => continue,
                _ => {}
            }
            let _ = signals.wait(Some(SWEEP_INTERVAL));
        }
    }
}

fn parse_pid(bytes: &[u8]) -> Option<Pid> {
    Pid::from_raw(std::str::from_utf8(bytes).ok()?.parse().ok()?)
}

fn proc_parent(pid: Pid) -> Option<Pid> {
    let stat = fs::read(format!("/proc/{}/stat", pid.as_raw_pid())).ok()?;
    // comm is parenthesized and may itself contain spaces or closing parens.
    let end = stat.iter().rposition(|&byte| byte == b')')?;
    let ppid = stat.get(end + 4..)?.split(|byte| *byte == b' ').next()?;
    parse_pid(ppid)
}

fn process_tree() -> HashMap<Pid, Vec<Pid>> {
    let mut tree: HashMap<Pid, Vec<Pid>> = HashMap::new();
    if let Ok(entries) = fs::read_dir("/proc") {
        for entry in entries.flatten() {
            if let Some(pid) = parse_pid(entry.file_name().as_encoded_bytes())
                && let Some(parent) = proc_parent(pid)
            {
                tree.entry(parent).or_default().push(pid);
            }
        }
    }
    tree
}

fn direct_children() -> Vec<Pid> {
    match fs::read("/proc/thread-self/children") {
        Ok(children) => children
            .split(|byte| byte.is_ascii_whitespace())
            .filter_map(parse_pid)
            .collect(),
        // The kernel can be built without the children proc file.
        Err(_) => process_tree().remove(&getpid()).unwrap_or_default(),
    }
}

fn signal_descendants(signal: Signal) {
    let own_pid = getpid();
    let mut tree = process_tree();
    let mut parents = vec![(own_pid, None)];
    while let Some((parent, parent_fd)) = parents.pop() {
        let Some(children) = tree.remove(&parent) else {
            if let Some(fd) = parent_fd {
                let _ = pidfd_send_signal(fd, signal);
            }
            continue;
        };
        let mut verified = Vec::new();
        for child in children {
            if let Ok(fd) = pidfd_open(child, PidfdFlags::empty()) {
                let actual_parent = proc_parent(child);
                if actual_parent == Some(own_pid)
                    || (actual_parent == Some(parent)
                        && parent_fd.as_ref().is_some_and(pidfd_exists))
                {
                    verified.push((child, Some(fd)));
                }
            }
        }
        // Notify children before their parent can exit and reparent them.
        parents.push((parent, parent_fd));
        parents.extend(verified);
    }
}

#[allow(unsafe_code)]
fn pidfd_exists(fd: &OwnedFd) -> bool {
    // Check the parent after reading the child's PPID. A reaped parent can
    // have its numeric PID reused, but its pidfd can never name the new task.
    // SAFETY: The valid pidfd remains owned here. Signal 0 sends nothing.
    unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            fd.as_raw_fd(),
            0,
            null::<libc::siginfo_t>(),
            0,
        ) == 0
            || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
}

struct Signals {
    watched: libc::sigset_t,
    previous: libc::sigset_t,
}

impl Signals {
    #[allow(unsafe_code)]
    fn block() -> io::Result<Self> {
        // SAFETY: This process is single-threaded. libc initializes the mask
        // and action before either is used to change signal handling.
        unsafe {
            let mut watched = std::mem::zeroed::<libc::sigset_t>();
            libc::sigemptyset(&mut watched);
            for signal in [libc::SIGUSR1, libc::SIGTERM, libc::SIGCHLD] {
                libc::sigaddset(&mut watched, signal);
            }
            // Block every catchable signal, not just the watched ones, so a
            // stray SIGQUIT or SIGALRM from a descendant can't end the
            // supervisor before its sweep. It waits only on the watched set.
            let mut blocked = std::mem::zeroed::<libc::sigset_t>();
            libc::sigfillset(&mut blocked);
            let mut previous = std::mem::zeroed();
            if libc::sigprocmask(libc::SIG_BLOCK, &blocked, &mut previous) < 0 {
                return Err(io::Error::last_os_error());
            }
            let mut action = std::mem::zeroed::<libc::sigaction>();
            action.sa_sigaction = libc::SIG_DFL;
            libc::sigemptyset(&mut action.sa_mask);
            for signal in [libc::SIGUSR1, libc::SIGTERM, libc::SIGCHLD] {
                if libc::sigaction(signal, &action, null_mut()) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(Self { watched, previous })
        }
    }

    #[allow(unsafe_code)]
    fn wait(&self, timeout: Option<Duration>) -> io::Result<Option<i32>> {
        // SAFETY: The signal set is initialized and the optional timeout
        // remains valid through the syscall. No siginfo payload is needed.
        let signal = unsafe {
            if let Some(timeout) = timeout {
                let timeout = libc::timespec {
                    tv_sec: timeout.as_secs() as _,
                    tv_nsec: timeout.subsec_nanos().into(),
                };
                libc::sigtimedwait(&self.watched, null_mut(), &timeout)
            } else {
                libc::sigwaitinfo(&self.watched, null_mut())
            }
        };
        if signal >= 0 {
            return Ok(Some(signal));
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::WouldBlock => Ok(None),
            io::ErrorKind::Interrupted => Ok(Some(0)),
            _ => Err(error),
        }
    }
}

#[allow(unsafe_code)]
fn mirror_status(status: Option<WaitStatus>) -> ! {
    if let Some(code) = status.and_then(WaitStatus::exit_status) {
        process::exit(code);
    }
    if let Some(signal) = status.and_then(WaitStatus::terminating_signal) {
        // SAFETY: waitpid supplied a valid signal number. Restore its default
        // action and unblock it so Fell observes the original exit signal.
        unsafe {
            libc::signal(signal, libc::SIG_DFL);
            let mut mask = std::mem::zeroed::<libc::sigset_t>();
            libc::sigemptyset(&mut mask);
            libc::sigaddset(&mut mask, signal);
            libc::sigprocmask(libc::SIG_UNBLOCK, &mask, null_mut());
            libc::raise(signal);
        }
        process::exit(128 + signal);
    }
    process::exit(0)
}
