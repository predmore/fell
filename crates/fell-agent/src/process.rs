use std::collections::VecDeque;
use std::ffi::{CString, c_char};
use std::fs::File;
use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::pin::pin;
use std::process::{Child, Command as ProcessCommand, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;
use std::time::Duration;

use agent_client_protocol as sdk;
use async_io::{Async, Timer};
use futures::channel::{mpsc, oneshot};
use futures::future::{Either, select};
use futures::{AsyncReadExt, FutureExt};
use rustix::fd::OwnedFd;
use rustix::process::{
    Pid, PidfdFlags, Signal, WaitId, WaitIdOptions, getpid, getppid, kill_process_group,
    pidfd_open, set_parent_process_death_signal, waitid,
};

use crate::acp::{self, ConnectionState};
use crate::harness::{Environment, check_program, child_environment};
use crate::workspace::Workspace;
use crate::{Command, ExitInfo, HostError, HostEvent, LaunchSpec, SessionSpec, TurnEndReason};

const STDIN_GRACE: Duration = Duration::from_secs(1);
const TERM_GRACE: Duration = Duration::from_secs(2);
const DRAIN_GRACE: Duration = Duration::from_millis(250);
const STDERR_LIMIT: usize = 64 * 1024;

pub(crate) async fn run(
    launch: LaunchSpec,
    session: SessionSpec,
    environment: Environment,
    commands: mpsc::UnboundedReceiver<Command>,
    events: &mpsc::UnboundedSender<HostEvent>,
    mut stop: oneshot::Receiver<()>,
    active_turn: Arc<AtomicU64>,
) -> Result<(), HostError> {
    require_absolute("the harness", &launch.program)?;
    check_program(&launch.program)?;
    require_absolute("fell-mcp", &session.fell_mcp)?;

    let program_dir = launch
        .program
        .parent()
        .expect("an executable has a directory");
    let (env, ignored) =
        child_environment(&environment, program_dir, &launch.pass_env).map_err(HostError::Spawn)?;
    for name in ignored {
        let _ = events.unbounded_send(HostEvent::IgnoredEnvironment { name });
    }

    let workspace = Workspace::prepare(launch.cwd.as_deref(), &session.rules, &environment)
        .map_err(HostError::Workspace)?;
    drop(environment);
    if !matches!(stop.try_recv(), Ok(None)) {
        return Ok(());
    }
    let mut process = ChildProcess::spawn(&launch, &workspace.path, env)?;
    let stdin = pipe(process.child.stdin.take().expect("piped stdin"))?;
    let stdout = pipe(process.child.stdout.take().expect("piped stdout"))?;
    let stderr = pipe(process.child.stderr.take().expect("piped stderr"))?;

    let state = ConnectionState::new(events.clone(), active_turn);
    let mut tail = VecDeque::with_capacity(STDERR_LIMIT);
    let status = {
        let supervise = pin!(async {
            let end = supervise(
                &process,
                acp::connect(
                    stdin,
                    stdout,
                    &workspace.path,
                    session,
                    commands,
                    state.clone(),
                ),
                stop,
            )
            .await;
            let reason = match end {
                ConnectionEnd::Shutdown => TurnEndReason::Cancelled,
                ConnectionEnd::Closed => TurnEndReason::Crashed,
                ConnectionEnd::Protocol(error) => {
                    let _ =
                        events.unbounded_send(HostEvent::Error(HostError::Protocol(error.clone())));
                    TurnEndReason::Error(error)
                }
                ConnectionEnd::Process(error) => {
                    let message = error.to_string();
                    let _ = events.unbounded_send(HostEvent::Error(HostError::Process(error)));
                    TurnEndReason::Error(message)
                }
            };
            state.finish_turn(reason);
            process.shutdown().await
        });
        let drain = pin!(drain_stderr(stderr, &mut tail));
        match select(supervise, drain).await {
            Either::Left((status, drain)) => {
                // Group members that inherited this pipe may have escaped the group.
                let _ = select(drain, Timer::after(DRAIN_GRACE)).await;
                status
            }
            Either::Right(((), supervise)) => supervise.await,
        }
    };

    // The private workspace belongs to the process until it has been reaped.
    drop(process);
    if let Err(error) = workspace.close() {
        let _ = events.unbounded_send(HostEvent::Error(HostError::Workspace(error)));
    }
    let status = status.map_err(HostError::Process)?;
    let status = if let Some(code) = status.code() {
        ExitInfo::Code(code)
    } else if let Some(signal) = status.signal() {
        ExitInfo::Signal(signal)
    } else {
        ExitInfo::Unknown
    };
    let stderr = String::from_utf8_lossy(tail.make_contiguous());
    let start = stderr.ceil_char_boundary(stderr.len().saturating_sub(STDERR_LIMIT));
    let stderr_tail = stderr[start..].to_owned();
    let _ = events.unbounded_send(HostEvent::Exited {
        status,
        stderr_tail,
    });
    Ok(())
}

fn require_absolute(component: &'static str, path: &Path) -> Result<(), HostError> {
    if path.is_absolute() {
        Ok(())
    } else {
        Err(HostError::InvalidPath {
            component,
            path: path.to_owned(),
        })
    }
}

fn pipe(fd: impl Into<OwnedFd>) -> Result<Async<File>, HostError> {
    Async::new(File::from(fd.into())).map_err(HostError::Process)
}

enum ConnectionEnd {
    Shutdown,
    Closed,
    Protocol(String),
    Process(io::Error),
}

impl From<sdk::Result<()>> for ConnectionEnd {
    fn from(result: sdk::Result<()>) -> Self {
        match result {
            Ok(()) => Self::Closed,
            Err(error) if sdk::is_incoming_transport_closed(&error) => Self::Closed,
            Err(error) => Self::Protocol(acp::error_text(error)),
        }
    }
}

async fn supervise(
    process: &ChildProcess,
    connection: impl Future<Output = sdk::Result<()>>,
    stop: oneshot::Receiver<()>,
) -> ConnectionEnd {
    let mut stop = stop.fuse();
    let mut connection = pin!(connection.fuse());
    let mut exited = pin!(process.exited().fuse());
    futures::select_biased! {
        _ = stop => ConnectionEnd::Shutdown,
        result = connection => result.into(),
        status = exited => {
            if let Err(error) = status.and_then(|()| process.signal(Signal::KILL)) {
                return ConnectionEnd::Process(error);
            }
            // The leader has exited. Consume its buffered stdout before ending
            // the turn. Killing group members closes any inherited pipe ends.
            futures::select_biased! {
                _ = stop => ConnectionEnd::Shutdown,
                result = connection => result.into(),
                _ = Timer::after(DRAIN_GRACE).fuse() => ConnectionEnd::Closed,
            }
        }
    }
}

async fn drain_stderr(mut stderr: Async<File>, tail: &mut VecDeque<u8>) {
    let mut bytes = [0; 8192];
    loop {
        let count = match stderr.read(&mut bytes).await {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
        let overflow = (tail.len() + count).saturating_sub(STDERR_LIMIT);
        tail.drain(..overflow);
        tail.extend(&bytes[..count]);
        futures_lite::future::yield_now().await;
    }
}

struct ChildProcess {
    child: Child,
    pid: Pid,
    pidfd: Option<Async<OwnedFd>>,
    reaped: bool,
}

struct ExecVector {
    // The strings stay alive across fork and exec. Addresses are used to
    // carry the null-terminated vector through Command's Send + Sync hook.
    _strings: Vec<CString>,
    addresses: Vec<usize>,
}

impl ExecVector {
    fn new(strings: Vec<CString>) -> Self {
        let addresses = strings
            .iter()
            .map(|string| string.as_ptr().expose_provenance())
            .chain(std::iter::once(0))
            .collect();
        Self {
            _strings: strings,
            addresses,
        }
    }

    fn as_ptr(&self) -> *const *const c_char {
        self.addresses.as_ptr().cast()
    }
}

impl ChildProcess {
    #[allow(unsafe_code)]
    fn spawn(launch: &LaunchSpec, cwd: &Path, env: Environment) -> Result<Self, HostError> {
        let mut command = ProcessCommand::new(&launch.program);
        command
            .args(&launch.args)
            .current_dir(cwd)
            .env_clear()
            .envs(env)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let bad_nul = |_| HostError::Spawn(io::ErrorKind::InvalidInput.into());
        let program = CString::new(command.get_program().as_encoded_bytes()).map_err(bad_nul)?;
        let argv = std::iter::once(command.get_program())
            .chain(command.get_args())
            .map(|arg| CString::new(arg.as_encoded_bytes()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(bad_nul)?;
        let envp = command
            .get_envs()
            .filter_map(|(name, value)| value.map(|value| (name, value)))
            .map(|(name, value)| {
                let mut var = name.as_encoded_bytes().to_vec();
                var.push(b'=');
                var.extend_from_slice(value.as_encoded_bytes());
                CString::new(var)
            })
            .collect::<Result<Vec<_>, _>>()
            .map_err(bad_nul)?;
        let argv = ExecVector::new(argv);
        let envp = ExecVector::new(envp);

        // Linux sends PDEATHSIG when the thread that forked exits. The host's
        // dedicated worker spawns here and stays alive through child reaping.
        let parent = getpid();
        // SAFETY: after fork the callback only calls async-signal-safe kernel
        // operations and constructs an errno-backed error without allocating.
        // Both vectors and their C strings are kept alive and null terminated.
        unsafe {
            command.pre_exec(move || {
                set_parent_process_death_signal(Some(Signal::KILL))?;
                if getppid() != Some(parent) {
                    return Err(rustix::io::Errno::SRCH.into());
                }
                // On Linux, Command's execvp falls back to /bin/sh on ENOEXEC.
                // execve keeps a file without an executable format from running.
                libc::execve(program.as_ptr(), argv.as_ptr(), envp.as_ptr());
                Err(io::Error::last_os_error())
            });
        }

        let child = command.spawn().map_err(|error| {
            if error.raw_os_error() == Some(libc::ENOEXEC) {
                HostError::NotExecutable(launch.program.clone())
            } else {
                HostError::Spawn(error)
            }
        })?;
        let pid = Pid::from_child(&child);
        let pidfd = pidfd_open(pid, PidfdFlags::empty())
            .ok()
            .and_then(|fd| Async::new(fd).ok());
        Ok(Self {
            child,
            pid,
            pidfd,
            reaped: false,
        })
    }

    // Observe exit without reaping: the leader's PID reserves the group ID
    // until the final signal, even if a descendant has closed all its pipes.
    async fn exited(&self) -> io::Result<()> {
        if let Some(pidfd) = &self.pidfd {
            return pidfd.readable().await;
        }
        loop {
            match waitid(
                WaitId::Pid(self.pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG,
            ) {
                Ok(Some(_)) => return Ok(()),
                Ok(None) => Timer::after(Duration::from_millis(50)).await,
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            };
        }
    }

    fn signal(&self, signal: Signal) -> io::Result<()> {
        match kill_process_group(self.pid, signal) {
            Ok(()) | Err(rustix::io::Errno::SRCH) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    async fn shutdown(&mut self) -> io::Result<ExitStatus> {
        if let Either::Right(_) = select(pin!(self.exited()), Timer::after(STDIN_GRACE)).await {
            self.signal(Signal::TERM)?;
            let _ = select(pin!(self.exited()), Timer::after(TERM_GRACE)).await;
        }
        self.signal(Signal::KILL)?;
        self.reap()
    }

    fn reap(&mut self) -> io::Result<ExitStatus> {
        let status = self.child.wait();
        if status.is_ok()
            || matches!(status, Err(ref e) if e.raw_os_error() == Some(rustix::io::Errno::CHILD.raw_os_error()))
        {
            self.reaped = true;
        }
        status
    }
}

impl Drop for ChildProcess {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.signal(Signal::KILL);
            let _ = self.child.kill();
            let _ = self.reap();
        }
    }
}
