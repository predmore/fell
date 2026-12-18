//! Run a summary outside the window and mailbox workers. Only the prepared
//! identifiers and output schema go in the prompt. The harness reads the
//! pinned context through its scoped Fell MCP server.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use fell_agent::ai::{
    AcpRunner, AiCancel, AiContextMcp, AiError, AiLaunch, AiRunner, AiTaskOutput, AiTaskSpec,
};
use fell_api::{AccountId, ThreadId, ai::CachedThreadSummary};
use futures::{channel::oneshot, executor::block_on};

use crate::agent_config::{self, Config, Problem};
use crate::store_actor::{PreparedSummary, SummaryStore, SummaryWork};

pub(crate) struct SummaryRequest {
    pub account: AccountId,
    pub thread: ThreadId,
    pub refresh: bool,
    pub cancel: SummaryCancel,
}

/// The reader can cancel a running task or its uncommitted cache write.
#[derive(Clone, Default)]
pub(crate) struct SummaryCancel {
    runner: AiCancel,
    state: Arc<AtomicU8>,
}

impl SummaryCancel {
    const RUNNING: u8 = 0;
    const CANCELLED: u8 = 1;
    const COMMITTING: u8 = 2;

    pub fn cancel(&self) -> bool {
        if self
            .state
            .compare_exchange(
                Self::RUNNING,
                Self::CANCELLED,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_err()
        {
            return false;
        }
        self.runner.cancel();
        true
    }

    pub fn is_cancelled(&self) -> bool {
        self.state.load(Ordering::Acquire) == Self::CANCELLED || self.runner.is_cancelled()
    }

    /// Give cancellation and the final commit a single decision point.
    pub fn begin_commit(&self) -> bool {
        !self.is_cancelled()
            && self
                .state
                .compare_exchange(
                    Self::RUNNING,
                    Self::COMMITTING,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SummaryError {
    Disabled,
    HarnessMissing,
    HarnessConfiguration,
    ReadAccess,
    Runner(AiError),
    ContextChanged,
    PolicyChanged,
    Purged,
    Storage,
}

impl fmt::Display for SummaryError {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => out.write_str("Enable Summary in AI settings"),
            Self::HarnessMissing => out.write_str("Choose a harness for Summary in AI settings"),
            Self::HarnessConfiguration => {
                out.write_str("Check agents.toml for the summary harness")
            }
            Self::ReadAccess => {
                out.write_str("Enable Read for the summary harness in Agent mail access")
            }
            Self::Runner(error) => fmt::Display::fmt(error, out),
            Self::ContextChanged => out.write_str("The conversation changed while summarizing"),
            Self::PolicyChanged => out.write_str("Summary settings changed while summarizing"),
            Self::Purged => out.write_str("Saved summaries were cleared"),
            Self::Storage => out.write_str("Couldn't read or save the summary"),
        }
    }
}

pub(crate) fn summarize_thread(
    store: SummaryStore,
    request: SummaryRequest,
) -> oneshot::Receiver<Result<CachedThreadSummary, SummaryError>> {
    let (send, recv) = oneshot::channel();
    let _ = std::thread::Builder::new()
        .name("fell-summary".into())
        .spawn(move || {
            let _ = send.send(summarize(&store, request, agent_config::current, run_acp));
        });
    recv
}

fn summarize(
    store: &SummaryStore,
    request: SummaryRequest,
    config: impl Fn() -> Result<Config, Problem>,
    run: impl FnOnce(&SummaryStore, &SummaryWork, AiTaskSpec) -> Result<AiTaskOutput, AiError>,
) -> Result<CachedThreadSummary, SummaryError> {
    check_cancel(&request.cancel)?;
    let work =
        match block_on(store.prepare(&request, config())).map_err(|_| SummaryError::Storage)?? {
            PreparedSummary::Cached(cached) => return Ok(cached),
            PreparedSummary::Generate(work) => work,
        };
    check_cancel(&request.cancel)?;
    let result = run(store, &work, work.task(request.cancel.runner.clone()))
        .map_err(SummaryError::Runner)?;
    check_cancel(&request.cancel)?;
    let config = config().map_err(|_| SummaryError::PolicyChanged)?;
    block_on(store.record(work, result.into_json(), config, request.cancel))
        .map_err(|_| SummaryError::Storage)?
}

pub(crate) fn check_cancel(cancel: &SummaryCancel) -> Result<(), SummaryError> {
    if cancel.is_cancelled() {
        Err(SummaryError::Runner(AiError::Cancelled))
    } else {
        Ok(())
    }
}

fn run_acp(
    store: &SummaryStore,
    work: &SummaryWork,
    task: AiTaskSpec,
) -> Result<AiTaskOutput, AiError> {
    let path = work.path.as_ref().ok_or(AiError::RunnerFailed)?;
    let runner = AcpRunner::new(|_: &AiTaskSpec| {
        // AcpRunner calls this after taking its queue slot.
        let config = agent_config::current().map_err(|_| AiError::HarnessMissing)?;
        block_on(store.authorize(work, config.clone()))
            .map_err(|_| AiError::RunnerFailed)?
            .map_err(|error| match error {
                SummaryError::PolicyChanged => AiError::PolicyDenied,
                SummaryError::ReadAccess => AiError::PermissionDenied,
                _ => AiError::RunnerFailed,
            })?;
        let launch = agent_config::resolve(&config, Some(work.harness_id()))
            .map_err(|_| AiError::HarnessMissing)?;
        let command = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("fell-mcp")))
            .filter(|path| path.is_file())
            .ok_or(AiError::RunnerFailed)?;
        let note = store.launch_note(work, &config);
        Ok(AiLaunch {
            launch,
            supervisor: Some(fell_agent::SupervisorSpec {
                subcommand: Some("agent-supervisor".into()),
            }),
            context_mcp: Some(AiContextMcp {
                command,
                store: Some(path.clone()),
                harness_id: work.harness_id().to_owned(),
                context_hash: work.context_hash.clone(),
                uses_panel_harness: work.uses_panel_harness(),
            }),
            // The harness is running, so the thread text goes out next.
            on_start: Some(Box::new(move |live| {
                block_on(note.record(live))
                    .map_err(|_| AiError::RunnerFailed)?
                    .map_err(|error| match error {
                        SummaryError::Runner(error) => error,
                        _ => AiError::RunnerFailed,
                    })
            })),
        })
    });
    runner.run(task)
}

#[cfg(test)]
mod tests {
    use fell_agent::ai::{AiInputId, ScriptedResponse, ScriptedRunner};
    use serde_json::json;

    use super::*;

    use crate::store_actor::tests::summary_fixture as fixture;

    fn config() -> Result<Config, Problem> {
        agent_config::parse("[panel]\nharness = 'goose'\n")
    }

    fn reply(work: &SummaryWork, task: AiTaskSpec) -> Result<AiTaskOutput, AiError> {
        assert_eq!(task.account, "local");
        assert!(matches!(&task.input_ids[..], [AiInputId::Thread(thread)] if !thread.is_empty()));
        ScriptedRunner::new([ScriptedResponse::json(json!({
            "context_hash": work.context_hash,
            "headline": "Plans for the week",
            "bullets": [{"text": "A delivery is expected.", "citations": ["m1", "forged"]}],
            "open_questions": [],
            "action_items": [],
            "background": null,
        }))])
        .run(task)
    }

    #[test]
    fn scripted_summary_is_cited_and_a_failed_refresh_keeps_it() {
        let (store, request) = fixture(true);
        let account = request.account.clone();
        let thread = request.thread.clone();
        let saved = summarize(&store, request, config, |_, work, task| reply(work, task)).unwrap();
        assert_eq!(saved.summary.bullets[0].citations.len(), 1);
        assert_eq!(
            saved.summary.bullets[0].citations[0].thread_id.as_str(),
            thread.as_str()
        );

        let request = |refresh| SummaryRequest {
            account: account.clone(),
            thread: thread.clone(),
            refresh,
            cancel: SummaryCancel::default(),
        };
        assert_eq!(
            summarize(&store, request(false), config, |_, _, _| {
                panic!("a current summary should be reused")
            }),
            Ok(saved.clone())
        );
        let failed = ScriptedRunner::new([ScriptedResponse::error(AiError::TimedOut)]);
        assert_eq!(
            summarize(&store, request(true), config, |_, _, task| failed.run(task)),
            Err(SummaryError::Runner(AiError::TimedOut))
        );
        let cached = block_on(store.status(account, thread)).unwrap().unwrap();
        assert_eq!(cached.map(|status| status.cached), Some(saved));
    }

    #[test]
    fn cancel_and_commit_cannot_both_start() {
        let cancelled = SummaryCancel::default();
        assert!(cancelled.cancel());
        assert!(!cancelled.begin_commit());
        assert!(cancelled.runner.is_cancelled());

        let committing = SummaryCancel::default();
        assert!(committing.begin_commit());
        assert!(!committing.cancel());
        assert!(!committing.is_cancelled());
    }

    #[test]
    fn a_broken_harness_config_has_its_own_error() {
        let (store, request) = fixture(true);
        assert_eq!(
            summarize(
                &store,
                request,
                || agent_config::parse("[panel]\nharness = 42"),
                |_, _, _| { panic!("broken configuration must prevent a launch") }
            ),
            Err(SummaryError::HarnessConfiguration)
        );
    }

    #[test]
    fn summary_denial_and_cancellation_keep_the_runner_from_writing() {
        let (store, request) = fixture(false);
        assert_eq!(
            summarize(&store, request, config, |_, _, _| {
                panic!("summary consent is off")
            }),
            Err(SummaryError::Disabled)
        );

        let (store, request) = fixture(true);
        let account = request.account.clone();
        let thread = request.thread.clone();
        assert_eq!(
            summarize(&store, request, config, |_, work, task| {
                let cancel = task.cancel.clone();
                let answer = reply(work, task);
                cancel.cancel();
                answer
            }),
            Err(SummaryError::Runner(AiError::Cancelled))
        );
        let cached = block_on(store.status(account, thread)).unwrap().unwrap();
        assert_eq!(cached, None);
    }
}

#[cfg(test)]
#[path = "../../../tests/agent/summary.rs"]
mod agent_e2e;
