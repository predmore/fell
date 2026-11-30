use std::collections::VecDeque;
use std::ffi::{CString, c_char};
use std::fs::File;
use std::io;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::pin::pin;
use std::process::{Child, Command as ProcessCommand, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol as sdk;
use async_io::{Async, Timer};
use futures::channel::oneshot;
use futures::future::{Either, select};
use futures::{AsyncReadExt, FutureExt};
use rustix::fd::OwnedFd;
use rustix::process::{
    Pid, PidfdFlags, Signal, WaitId, WaitIdOptions, getpid, getppid, kill_process_group,
    pidfd_open, set_parent_process_death_signal, waitid,
};

use crate::acp::{self, Commands, ConnectionOutcome, ConnectionState};
use crate::events::EventSender;
use crate::harness::{Environment, child_environment};
use crate::launch_path::{require_absolute, validate_program};
use crate::supervisor::{PreparedSupervisor, errno};
use crate::workspace::Workspace;
use crate::{ExitInfo, HostError, HostEvent, LaunchSpec, SessionSpec, TurnEndReason};

const STDIN_GRACE: Duration = Duration::from_secs(1);
const TERM_GRACE: Duration = Duration::from_secs(2);
const DRAIN_GRACE: Duration = Duration::from_millis(250);
const STDERR_LIMIT: usize = 64 * 1024;

#[derive(Clone, Default)]
pub(crate) struct StderrTail(Arc<Mutex<VecDeque<u8>>>);

impl StderrTail {
    pub(crate) fn snapshot(&self) -> String {
        let mut tail = self.0.lock().unwrap();
        let stderr = String::from_utf8_lossy(tail.make_contiguous());
        let start = stderr.ceil_char_boundary(stderr.len().saturating_sub(STDERR_LIMIT));
        stderr[start..].to_owned()
    }

    fn extend(&self, bytes: &[u8]) {
        let mut tail = self.0.lock().unwrap();
        let overflow = (tail.len() + bytes.len()).saturating_sub(STDERR_LIMIT);
        tail.drain(..overflow);
        tail.extend(bytes);
    }
}

pub(crate) async fn run(
    launch: LaunchSpec,
    session: SessionSpec,
    environment: Environment,
    commands: &mut Commands,
    events: &EventSender,
    mut stop: oneshot::Receiver<()>,
    tail: &StderrTail,
) -> Result<(), HostError> {
    validate_program(&launch.program)?;
    require_absolute("fell-mcp", &session.fell_mcp)?;
    let supervisor = session
        .supervisor
        .as_ref()
        .map(PreparedSupervisor::new)
        .transpose()
        .map_err(HostError::Spawn)?;

    let program_dir = launch
        .program
        .parent()
        .expect("an executable has a directory");
    let (env, ignored) =
        child_environment(&environment, program_dir, &launch.pass_env).map_err(HostError::Spawn)?;
    for name in ignored {
        events.send(HostEvent::IgnoredEnvironment { name });
    }

    let workspace = Workspace::prepare(launch.cwd.as_deref(), &session.rules, &environment)
        .map_err(HostError::Workspace)?;
    drop(environment);
    if !matches!(stop.try_recv(), Ok(None)) {
        commands.finish(events, TurnEndReason::Cancelled).await;
        return Ok(());
    }
    let mut process = ChildProcess::spawn(&launch, &workspace.path, env, supervisor)?;
    let stdin = pipe(process.child.stdin.take().expect("piped stdin"))?;
    let stdout = pipe(process.child.stdout.take().expect("piped stdout"))?;
    let stderr = pipe(process.child.stderr.take().expect("piped stderr"))?;

    let state = ConnectionState::new(events.clone());
    let transport_failed = Arc::new(AtomicBool::new(false));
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
                    transport_failed.clone(),
                ),
                stop,
                &transport_failed,
            )
            .await;
            let reason = match end {
                ConnectionEnd::Shutdown | ConnectionEnd::NeedsAuth => TurnEndReason::Cancelled,
                ConnectionEnd::Closed => TurnEndReason::Crashed,
                ConnectionEnd::Protocol(error) => {
                    events.send_terminal(HostEvent::Error(HostError::Protocol(error.clone())));
                    TurnEndReason::Error(error)
                }
                ConnectionEnd::Process(error) => {
                    let message = error.to_string();
                    events.send_terminal(HostEvent::Error(HostError::Process(error)));
                    TurnEndReason::Error(message)
                }
            };
            state.finish_turn(reason.clone());
            commands.finish(events, reason).await;
            process.shutdown().await
        });
        let drain = pin!(drain_stderr(stderr, tail));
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
        events.send_terminal(HostEvent::Error(HostError::Workspace(error)));
    }
    let status = status.map_err(HostError::Process)?;
    let status = if let Some(code) = status.code() {
        ExitInfo::Code(code)
    } else if let Some(signal) = status.signal() {
        ExitInfo::Signal(signal)
    } else {
        ExitInfo::Unknown
    };
    events.send_terminal(HostEvent::Exited {
        status,
        stderr_tail: tail.snapshot(),
    });
    Ok(())
}

fn pipe(fd: impl Into<OwnedFd>) -> Result<Async<File>, HostError> {
    Async::new(File::from(fd.into())).map_err(HostError::Process)
}

enum ConnectionEnd {
    Shutdown,
    NeedsAuth,
    Closed,
    Protocol(String),
    Process(io::Error),
}

impl ConnectionEnd {
    fn classify(
        result: sdk::Result<ConnectionOutcome>,
        process: &ChildProcess,
        transport_failed: &AtomicBool,
    ) -> Self {
        match result {
            Ok(ConnectionOutcome::Closed) => Self::Closed,
            Ok(ConnectionOutcome::NeedsAuth) => Self::NeedsAuth,
            Err(error) if sdk::is_incoming_transport_closed(&error) => Self::Closed,
            Err(error)
                if transport_failed.load(Relaxed) || sdk::is_connection_terminated(&error) =>
            {
                match process.has_exited() {
                    Ok(true) => Self::Closed,
                    Ok(false) => Self::Protocol(acp::error_text(error)),
                    Err(error) => Self::Process(error),
                }
            }
            Err(error) => Self::Protocol(acp::error_text(error)),
        }
    }
}

async fn supervise(
    process: &ChildProcess,
    connection: impl Future<Output = sdk::Result<ConnectionOutcome>>,
    stop: oneshot::Receiver<()>,
    transport_failed: &AtomicBool,
) -> ConnectionEnd {
    let mut stop = stop.fuse();
    let mut connection = pin!(connection.fuse());
    let mut exited = pin!(process.exited().fuse());
    futures::select_biased! {
        _ = stop => ConnectionEnd::Shutdown,
        result = connection => ConnectionEnd::classify(result, process, transport_failed),
        status = exited => {
            if let Err(error) = status.and_then(|()| process.signal(Signal::KILL)) {
                return ConnectionEnd::Process(error);
            }
            // The leader has exited. Consume its buffered stdout before ending
            // the turn. Killing group members closes any inherited pipe ends.
            futures::select_biased! {
                _ = stop => ConnectionEnd::Shutdown,
                result = connection => ConnectionEnd::classify(result, process, transport_failed),
                _ = Timer::after(DRAIN_GRACE).fuse() => ConnectionEnd::Closed,
            }
        }
    }
}

async fn drain_stderr(mut stderr: Async<File>, tail: &StderrTail) {
    let mut bytes = [0; 8192];
    loop {
        let count = match stderr.read(&mut bytes).await {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Ok(0) | Err(_) => break,
            Ok(count) => count,
        };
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
    strings: Vec<CString>,
    addresses: Vec<usize>,
}

impl ExecVector {
    fn new(strings: Vec<CString>) -> Self {
        let addresses = strings
            .iter()
            .map(|string| string.as_ptr().expose_provenance())
            .chain(std::iter::once(0))
            .collect();
        Self { strings, addresses }
    }

    fn as_ptr(&self) -> *const *const c_char {
        self.addresses.as_ptr().cast()
    }
}

impl ChildProcess {
    #[allow(unsafe_code)]
    fn spawn(
        launch: &LaunchSpec,
        cwd: &Path,
        env: Environment,
        supervisor: Option<PreparedSupervisor>,
    ) -> Result<Self, HostError> {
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
                if let Some(supervisor) = &supervisor {
                    supervisor.start()?;
                }

                // Invoke the resolved path directly, including for shebang
                // scripts. Returning ENOEXEC here avoids the execvp shell fallback.
                libc::execve(argv.strings[0].as_ptr(), argv.as_ptr(), envp.as_ptr());
                Err(io::Error::from_raw_os_error(errno()))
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
    fn has_exited(&self) -> io::Result<bool> {
        loop {
            match waitid(
                WaitId::Pid(self.pid),
                WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG,
            ) {
                Ok(status) => return Ok(status.is_some()),
                Err(rustix::io::Errno::INTR) => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }

    async fn exited(&self) -> io::Result<()> {
        if let Some(pidfd) = &self.pidfd {
            return pidfd.readable().await;
        }
        while !self.has_exited()? {
            Timer::after(Duration::from_millis(50)).await;
        }
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_error_after_leader_exit_is_a_crash() {
        let child = ProcessCommand::new("/bin/false")
            .process_group(0)
            .spawn()
            .unwrap();
        let mut process = ChildProcess {
            pid: Pid::from_child(&child),
            child,
            pidfd: None,
            reaped: false,
        };
        async_io::block_on(process.exited()).unwrap();
        let result = Err(sdk::Error::into_internal_error(io::Error::from(
            io::ErrorKind::BrokenPipe,
        )));
        let end = ConnectionEnd::classify(result, &process, &AtomicBool::new(true));
        assert!(matches!(end, ConnectionEnd::Closed));
        assert_eq!(
            async_io::block_on(process.shutdown()).unwrap().code(),
            Some(1)
        );
    }
}
