//! The mailbox connections live on their own threads. The window never
//! touches SQLite: it sends a closure here and awaits the answer, so a slow
//! query, a checkpoint, or a sync write can delay a result but never a frame.
//!
//! There are two lanes, each with its own connection. The interactive lane
//! runs what the reader is waiting for: opening a conversation, a folder
//! switch, archive, move, undo. The background lane runs folder refreshes
//! that sync asks for and full live queries. SQLite's WAL lets the two read
//! at once, so holding `j` during a first sync never waits behind a refresh.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use fell_agent::{
    MailCitation,
    ai::{AiCancel, AiTaskSpec},
};
use fell_api::ai::{CachedThreadSummary, ThreadSummaryStatus};
pub(crate) use fell_core::ai_policy::AiFeatureSettings;
use fell_core::{
    AccountId, AgentGrant, Error as CoreError, ListKey, MessageId, Result as CoreResult, Store,
    ThreadId,
    ai_ledger::AiLedgerEntry,
    ai_policy::{AiDenial, AiFeature, AiPolicy},
    diagnostic,
    store::context::format_context_hash,
    thread_summary::{
        SummaryPreparation, SummaryRecordOutcome, SummaryTaskInput, summary_output_schema,
    },
};
use futures::channel::{mpsc::UnboundedSender, oneshot};

use crate::agent_config::{Config, Problem};
use crate::thread_summary::{SummaryCancel, SummaryError, SummaryRequest, check_cancel};
use crate::worker::{Restart, Worker, WorkerEvent};

type Job = Box<dyn FnOnce(&Store) + Send>;

#[derive(Debug)]
pub(crate) enum AskHarnessError {
    Storage,
    Configuration(crate::agent_config::Problem),
}

pub(crate) struct AskHarness {
    pub id: String,
    pub panel_default: bool,
}

impl std::fmt::Display for AskHarnessError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Storage => out.write_str("Could not check Ask consent"),
            Self::Configuration(problem) => std::fmt::Display::fmt(problem, out),
        }
    }
}

fn ask_harness_for(
    settings: &AiFeatureSettings,
    config: impl FnOnce() -> Result<crate::agent_config::Config, crate::agent_config::Problem>,
) -> Result<Option<AskHarness>, AskHarnessError> {
    if !settings.enabled {
        return Ok(None);
    }
    let config = config().map_err(AskHarnessError::Configuration)?;
    Ok(
        match settings.policy(config.selected(), |id| config.locality(id)) {
            AiPolicy::Allowed { harness_id, .. } => Some(AskHarness {
                panel_default: settings.harness_override.is_none(),
                id: harness_id,
            }),
            AiPolicy::Denied(_) => None,
        },
    )
}

#[derive(Default)]
struct BackgroundState {
    ready: AtomicBool,
    open_error: OnceLock<Arc<CoreError>>,
}

#[derive(Debug)]
pub(crate) enum MaintenanceError {
    Canceled,
    BackgroundUnavailable(Arc<CoreError>),
}

impl std::fmt::Display for MaintenanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Canceled => f.write_str("mailbox job canceled"),
            Self::BackgroundUnavailable(error) => {
                write!(
                    f,
                    "could not open the mailbox background connection: {error}"
                )
            }
        }
    }
}

impl std::error::Error for MaintenanceError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BackgroundUnavailable(error) => Some(error.as_ref()),
            Self::Canceled => None,
        }
    }
}

#[derive(Clone)]
pub struct StoreClient {
    interactive: mpsc::Sender<Job>,
    /// Set once the second connection is open. Until then, and for an
    /// in-memory mailbox, background jobs run on the interactive lane.
    background_state: Arc<BackgroundState>,
    file_backed: Arc<AtomicBool>,
    background: mpsc::Sender<Job>,
    stopping: Arc<AtomicBool>,
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

impl StoreClient {
    /// Open the store on a new thread with `open`, which also returns
    /// whatever the window needs to know about the mailbox it opened. A
    /// file-backed mailbox then gets its background connection.
    pub fn spawn<T: Send + 'static>(
        open: impl Fn() -> (Store, T) + Send + 'static,
        notices: UnboundedSender<WorkerEvent>,
    ) -> (Self, oneshot::Receiver<T>) {
        Self::spawn_with_background(
            open,
            notices,
            |path| Store::open_existing(path),
            &BACKGROUND_RETRIES,
        )
    }

    fn spawn_with_background<T: Send + 'static>(
        open: impl Fn() -> (Store, T) + Send + 'static,
        notices: UnboundedSender<WorkerEvent>,
        open_background: impl Fn(&Path) -> CoreResult<Store> + Send + 'static,
        retries: &'static [Duration],
    ) -> (Self, oneshot::Receiver<T>) {
        let (jobs, rx) = mpsc::channel::<Job>();
        let (ready_tx, ready) = oneshot::channel();
        let (background, background_jobs) = mpsc::channel();
        let background_state = Arc::new(BackgroundState::default());
        let lane = Arc::clone(&background_state);
        let file_backed = Arc::new(AtomicBool::new(false));
        let has_file = Arc::clone(&file_backed);
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let thread = std::thread::Builder::new()
            .name("fell-store".into())
            .spawn(move || {
                let mut restart = Restart::new(Worker::Store, |worker| {
                    notices.unbounded_send(worker).is_ok()
                });
                let Some((store, info)) = restart.run(|recovered| {
                    let opened = open();
                    recovered();
                    opened
                }) else {
                    return;
                };
                diagnostic!(INFO, "Mailbox worker opened the store");
                // The first connection has finished opening and migrating
                // the file, so the second one never races it for the lock.
                let background_thread =
                    if let Some(path) = store.db_path().map(std::path::Path::to_path_buf) {
                        let thread = spawn_background(
                            path,
                            lane,
                            background_jobs,
                            notices.clone(),
                            stop.clone(),
                            open_background,
                            retries,
                        );
                        has_file.store(true, Ordering::Release);
                        thread
                    } else {
                        drop(background_jobs);
                        None
                    };
                let _ = ready_tx.send(info);
                // Do not replay an interrupted job. Unwinding rolls back its
                // SQLite transaction and drops its sender (an Err to the caller).
                // The channel still owns all jobs we have not started.
                let mut seen_snoozes = store.snooze_revision().ok();
                restart.run(|recovered| {
                    run_interactive(&store, &rx, &notices, &mut seen_snoozes, recovered, &stop);
                });
                drop(store);
                if let Some(background) = background_thread {
                    // On ordinary window close, the background senders drop
                    // with the view. Explicit retirement wakes both lanes.
                    let _ = background.join();
                }
            })
            .expect("spawn store thread");
        (
            Self {
                interactive: jobs,
                background_state,
                file_backed,
                background,
                stopping,
                thread: Arc::new(Mutex::new(Some(thread))),
            },
            ready,
        )
    }

    pub fn stop(&self) -> Option<JoinHandle<()>> {
        self.stopping.store(true, Ordering::Release);
        let _ = self.interactive.send(Box::new(|_| {}));
        let _ = self.background.send(Box::new(|_| {}));
        self.thread.lock().expect("store thread").take()
    }

    /// Run `job` on the interactive lane. An interrupted job or a closed
    /// worker returns `Err(Canceled)` on the receiver.
    pub fn call<R: Send + 'static>(
        &self,
        job: impl FnOnce(&Store) -> R + Send + 'static,
    ) -> oneshot::Receiver<R> {
        send(&self.interactive, job, None)
    }

    /// Answers once both lanes have run every job queued before it.
    #[cfg(test)]
    pub(crate) fn drained(&self) -> [oneshot::Receiver<()>; 2] {
        [
            send(&self.interactive, |_| (), None),
            send(self.background_lane(), |_| (), None),
        ]
    }

    /// Run `job` on the background lane: work nobody is waiting on, such as
    /// rereading a folder because sync wrote to it.
    pub fn call_background<R: Send + 'static>(
        &self,
        job: impl FnOnce(&Store) -> R + Send + 'static,
    ) -> oneshot::Receiver<R> {
        send(self.background_lane(), job, None)
    }

    fn background_lane(&self) -> &mpsc::Sender<Job> {
        if self.background_state.ready.load(Ordering::Acquire) {
            &self.background
        } else {
            &self.interactive
        }
    }

    pub(crate) fn ask_harness(
        &self,
        account: AccountId,
    ) -> impl Future<Output = Result<Option<AskHarness>, AskHarnessError>> + use<> {
        let reply = send(
            self.background_lane(),
            move |store| {
                let settings = store
                    .ai_feature_settings(&account, AiFeature::Ask)
                    .map_err(|_| AskHarnessError::Storage)?;
                ask_harness_for(&settings, crate::agent_config::current)
            },
            None,
        );
        async move { reply.await.unwrap_or(Err(AskHarnessError::Storage)) }
    }

    /// One account's AI feature settings and the harnesses that may read it.
    pub(crate) fn ai_consent(
        &self,
        account: AccountId,
    ) -> oneshot::Receiver<CoreResult<AiConsent>> {
        send(
            &self.interactive,
            move |store| {
                let features = AiFeature::ALL
                    .into_iter()
                    .map(|feature| Ok((feature, store.ai_feature_settings(&account, feature)?)))
                    .collect::<CoreResult<_>>()?;
                let readers = store
                    .list_agent_grants()?
                    .into_iter()
                    .filter(|agent| {
                        agent.account_id == account && agent.grant.enabled && agent.grant.read
                    })
                    .map(|agent| agent.agent_id)
                    .collect();
                Ok(AiConsent { features, readers })
            },
            None,
        )
    }

    /// Save one feature's consent. When the user's confirmation said so,
    /// `allow_read` first gets Read on this account; no other scope is added.
    pub(crate) fn save_ai_consent(
        &self,
        account: AccountId,
        feature: AiFeature,
        settings: AiFeatureSettings,
        allow_read: Option<String>,
    ) -> oneshot::Receiver<CoreResult<()>> {
        send(
            &self.interactive,
            move |store| {
                if let Some(harness) = &allow_read {
                    // A disabled grant brings back no other scope.
                    let stored = store.agent_grant(&account, harness)?;
                    let mut grant = if stored.enabled {
                        stored
                    } else {
                        AgentGrant::DISABLED
                    };
                    grant.enabled = true;
                    grant.read = true;
                    store.set_agent_grant(&account, harness, grant)?;
                }
                store.set_ai_feature_settings(&account, feature, &settings)
            },
            None,
        )
    }

    /// The fixture account, with `reader` allowed to read it.
    #[cfg(test)]
    pub(crate) fn seed_ai_account(
        &self,
        reader: &'static str,
    ) -> oneshot::Receiver<CoreResult<()>> {
        send(
            &self.interactive,
            move |store| {
                let account = crate::fixtures::fixture_account();
                store.upsert_account(&account)?;
                store.set_agent_grant(&account.id, reader, AgentGrant::enabled(true, false, false))
            },
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn agent_grant_for_test(
        &self,
        account: AccountId,
        agent: &'static str,
    ) -> oneshot::Receiver<CoreResult<AgentGrant>> {
        send(
            &self.interactive,
            move |store| store.agent_grant(&account, agent),
            None,
        )
    }

    pub(crate) fn summaries(&self) -> SummaryStore {
        SummaryStore {
            lane: self.background_lane().clone(),
        }
    }

    /// Resolve IDs only in the account that offered them.
    pub(crate) fn resolve_mail_citations(
        &self,
        account: AccountId,
        citations: Vec<MailCitation>,
    ) -> oneshot::Receiver<CoreResult<Vec<(MailCitation, ThreadId)>>> {
        send(
            self.background_lane(),
            move |store| {
                let mut resolved = Vec::new();
                for citation in citations {
                    let target = match &citation {
                        MailCitation::Message(id) => {
                            store.thread_for_message(&account, &MessageId(id.clone()))?
                        }
                        MailCitation::Thread(id) => {
                            let thread = ThreadId(id.clone());
                            store.has_thread(&account, &thread)?.then_some(thread)
                        }
                    };
                    if let Some(thread) = target {
                        resolved.push((citation, thread));
                    }
                }
                Ok(resolved)
            },
            None,
        )
    }

    pub(crate) fn locate_cited_thread(
        &self,
        account: AccountId,
        thread: ThreadId,
        preferred_folder: String,
    ) -> oneshot::Receiver<CoreResult<Option<(String, ListKey)>>> {
        send(
            &self.interactive,
            move |store| {
                if let Some(key) = store.folder_key_of(&account, &preferred_folder, &thread)? {
                    return Ok(Some((preferred_folder, key)));
                }
                for folder in store.folder_names(&account)? {
                    if let Some(key) = store.folder_key_of(&account, &folder, &thread)? {
                        return Ok(Some((folder, key)));
                    }
                }
                Ok(None)
            },
            None,
        )
    }

    #[cfg(test)]
    pub(crate) fn seed_citation_mail(&self) -> oneshot::Receiver<CoreResult<MessageId>> {
        send(
            &self.interactive,
            |store| {
                let account = crate::fixtures::fixture_account();
                store.upsert_account(&account)?;
                crate::fixtures::seed_if_empty(store, &account)?;
                let mut other = account.clone();
                other.id = AccountId("other".into());
                store.testing_seed_legacy_account(&other)?;
                let threads = store.list_threads(&account.id)?;
                let mut message = store
                    .thread_messages(&account.id, &threads[0].thread_id)?
                    .remove(0);
                message.account_id = other.id;
                message.headers.message_id = MessageId("only-other@x".into());
                store.upsert_message(&message)?;
                Ok(message.headers.message_id)
            },
            None,
        )
    }

    /// Run full queries on the background lane once it is ready. Use the
    /// open connection while the second one is starting or unavailable.
    pub fn call_search<R: Send + 'static>(
        &self,
        job: impl FnOnce(&Store) -> R + Send + 'static,
    ) -> oneshot::Receiver<R> {
        if self.background_state.ready.load(Ordering::Acquire) {
            send(&self.background, job, Some(&self.interactive))
        } else {
            self.call(job)
        }
    }

    /// Queue completion while the second connection opens. If it cannot
    /// serve the job, retry the bounded lookup on the interactive lane.
    pub async fn call_search_completion<R: Send + 'static>(
        &self,
        job: impl FnOnce(&Store) -> R + Clone + Send + 'static,
    ) -> Result<R, oneshot::Canceled> {
        if self.file_backed.load(Ordering::Acquire)
            && let Ok(values) = send(&self.background, job.clone(), None).await
        {
            return Ok(values);
        }
        self.call(job).await
    }

    /// Queue maintenance on the file-backed background connection even
    /// while it opens. An in-memory mailbox runs jobs on its only connection.
    pub(crate) fn call_maintenance<R, F>(
        &self,
        job: F,
    ) -> impl Future<Output = Result<R, MaintenanceError>> + use<R, F>
    where
        R: Send + 'static,
        F: FnOnce(&Store) -> R + Send + 'static,
    {
        let (tx, rx) = oneshot::channel();
        let job: Job = Box::new(move |store| {
            let _ = tx.send(job(store));
        });
        if self.file_backed.load(Ordering::Acquire) {
            let _ = self.background.send(job);
        } else {
            // Store startup may still be in progress. Route after it has
            // opened so pre-start maintenance cannot run on a file's UI lane.
            let background = self.background.clone();
            let _ = self.interactive.send(Box::new(move |store| {
                if store.db_path().is_some() {
                    let _ = background.send(job);
                } else {
                    job(store);
                }
            }));
        }
        let background = self.background_state.clone();
        let stopping = self.stopping.clone();
        async move {
            rx.await.map_err(|_| {
                if !stopping.load(Ordering::Acquire)
                    && let Some(error) = background.open_error.get()
                {
                    return MaintenanceError::BackgroundUnavailable(error.clone());
                }
                MaintenanceError::Canceled
            })
        }
    }

    /// A stamped local body read can use the first connection once if the
    /// second one could not open. Interrupted jobs and shutdown stay canceled.
    pub(crate) fn call_body_read<R, F>(
        &self,
        read: F,
    ) -> impl Future<Output = Result<R, MaintenanceError>> + use<R, F>
    where
        R: Send + 'static,
        F: FnOnce(&Store) -> R + Clone + Send + 'static,
    {
        let reply = self.call_maintenance(read.clone());
        let client = self.clone();
        async move {
            match reply.await {
                Err(MaintenanceError::BackgroundUnavailable(_))
                    if !client.stopping.load(Ordering::Acquire) =>
                {
                    client
                        .call(read)
                        .await
                        .map_err(|_| MaintenanceError::Canceled)
                }
                result => result,
            }
        }
    }

    #[cfg(test)]
    fn has_background_lane(&self) -> bool {
        self.background_state.ready.load(Ordering::Acquire)
    }
}

/// The summary operations accepted by the mailbox worker.
#[derive(Clone)]
/// One account's AI consent, as Settings › AI shows it.
#[derive(Debug, Default)]
pub(crate) struct AiConsent {
    pub features: std::collections::HashMap<AiFeature, AiFeatureSettings>,
    /// Harnesses with Read access to this account; tasks need it to read mail.
    pub readers: std::collections::HashSet<String>,
}

pub(crate) struct SummaryStore {
    lane: mpsc::Sender<Job>,
}

pub(crate) struct LaunchNote {
    lane: mpsc::Sender<Job>,
    account: AccountId,
    entry: AiLedgerEntry,
}

impl LaunchNote {
    /// Writes the row unless the task was cancelled or timed out while it waited.
    pub fn record(
        self,
        live: fell_agent::ai::TaskLiveness,
    ) -> oneshot::Receiver<Result<(), SummaryError>> {
        let Self {
            lane,
            account,
            mut entry,
        } = self;
        send(
            &lane,
            move |store| {
                live.check().map_err(SummaryError::Runner)?;
                entry.sent_unix = crate::present::now_unix();
                store
                    .record_ai_task(&account, &entry)
                    .map_err(|_| SummaryError::Storage)
            },
            None,
        )
    }
}

pub(crate) enum PreparedSummary {
    Cached(CachedThreadSummary),
    Generate(SummaryWork),
}

/// Keeps the prepared mailbox context behind the typed worker interface.
pub(crate) struct SummaryWork {
    input: SummaryTaskInput,
    pub path: Option<PathBuf>,
    pub context_hash: String,
}

impl SummaryWork {
    pub fn harness_id(&self) -> &str {
        self.input.harness_id()
    }

    pub fn uses_panel_harness(&self) -> bool {
        self.input.panel_harness().is_some()
    }

    pub fn task(&self, cancel: AiCancel) -> AiTaskSpec {
        AiTaskSpec::thread_summary(
            self.input.account().as_str().to_owned(),
            self.input.thread().as_str().to_owned(),
            summary_output_schema(),
            cancel,
        )
    }
}

impl SummaryStore {
    pub fn status(
        &self,
        account: fell_api::AccountId,
        thread: fell_api::ThreadId,
    ) -> oneshot::Receiver<Result<Option<ThreadSummaryStatus>, SummaryError>> {
        send(
            &self.lane,
            move |store| {
                store
                    .thread_summary_status(
                        &AccountId(account.into_string()),
                        &ThreadId(thread.into_string()),
                    )
                    .map_err(|_| SummaryError::Storage)
            },
            None,
        )
    }

    pub fn prepare(
        &self,
        request: &SummaryRequest,
        config: Result<Config, Problem>,
    ) -> oneshot::Receiver<Result<PreparedSummary, SummaryError>> {
        let account = AccountId(request.account.as_str().to_owned());
        let thread = ThreadId(request.thread.as_str().to_owned());
        let refresh = request.refresh;
        let cancel = request.cancel.clone();
        send(
            &self.lane,
            move |store| {
                check_cancel(&cancel)?;
                let selected = config.as_ref().ok().and_then(Config::selected);
                let prepared = store
                    .prepare_thread_summary(&account, &thread, refresh, selected, |id| {
                        config.as_ref().ok()?.locality(id)
                    })
                    .map_err(|_| SummaryError::Storage)?;
                let input = match prepared {
                    SummaryPreparation::Cached(cached) => {
                        return Ok(PreparedSummary::Cached(cached));
                    }
                    SummaryPreparation::Denied(AiDenial::FeatureDisabled) => {
                        return Err(SummaryError::Disabled);
                    }
                    SummaryPreparation::Denied(_) => {
                        return Err(if config.is_err() {
                            SummaryError::HarnessConfiguration
                        } else {
                            SummaryError::HarnessMissing
                        });
                    }
                    SummaryPreparation::Generate(input) => input,
                };
                let grant = store
                    .agent_grant(input.account(), input.harness_id())
                    .map_err(|_| SummaryError::Storage)?;
                if !grant.enabled || !grant.read {
                    return Err(SummaryError::ReadAccess);
                }
                Ok(PreparedSummary::Generate(SummaryWork {
                    context_hash: format_context_hash(input.context().content_hash()),
                    path: store.db_path().map(ToOwned::to_owned),
                    input,
                }))
            },
            None,
        )
    }

    pub fn authorize(
        &self,
        work: &SummaryWork,
        config: Config,
    ) -> oneshot::Receiver<Result<(), SummaryError>> {
        let account = work.input.account().clone();
        let harness = work.harness_id().to_owned();
        let uses_panel = work.uses_panel_harness();
        send(
            &self.lane,
            move |store| {
                let settings = store
                    .ai_feature_settings(&account, AiFeature::Summary)
                    .map_err(|_| SummaryError::Storage)?;
                if !summary_harness_allowed(&settings, &config, &harness, uses_panel) {
                    return Err(SummaryError::PolicyChanged);
                }
                let grant = store
                    .agent_grant(&account, &harness)
                    .map_err(|_| SummaryError::Storage)?;
                if !grant.enabled || !grant.read {
                    return Err(SummaryError::ReadAccess);
                }
                Ok(())
            },
            None,
        )
    }

    /// The ledger row for a launch, written by [`LaunchNote::record`] once
    /// the harness has started and before the prompt goes out.
    pub fn launch_note(&self, work: &SummaryWork, config: &Config) -> LaunchNote {
        LaunchNote {
            lane: self.lane.clone(),
            account: work.input.account().clone(),
            entry: AiLedgerEntry {
                sent_unix: 0,
                feature: AiFeature::Summary,
                harness_id: work.harness_id().to_owned(),
                locality: config.locality(work.harness_id()).unwrap_or_default(),
                message_count: u32::try_from(work.input.context().items.len()).unwrap_or(u32::MAX),
            },
        }
    }

    pub fn record(
        &self,
        work: SummaryWork,
        value: serde_json::Value,
        config: Config,
        cancel: SummaryCancel,
    ) -> oneshot::Receiver<Result<CachedThreadSummary, SummaryError>> {
        send(
            &self.lane,
            move |store| {
                check_cancel(&cancel)?;
                let settings = store
                    .ai_feature_settings(work.input.account(), AiFeature::Summary)
                    .map_err(|_| SummaryError::Storage)?;
                if !summary_harness_allowed(
                    &settings,
                    &config,
                    work.harness_id(),
                    work.uses_panel_harness(),
                ) {
                    return Err(SummaryError::PolicyChanged);
                }
                check_cancel(&cancel)?;
                match store.record_thread_summary_if_active(
                    &work.input,
                    value,
                    crate::present::now_unix(),
                    || cancel.begin_commit(),
                ) {
                    Ok(SummaryRecordOutcome::Saved(row)) => Ok(*row),
                    Ok(SummaryRecordOutcome::ContextChanged) => Err(SummaryError::ContextChanged),
                    Ok(SummaryRecordOutcome::PolicyChanged) => Err(SummaryError::PolicyChanged),
                    Ok(SummaryRecordOutcome::Purged) => Err(SummaryError::Purged),
                    Ok(SummaryRecordOutcome::Cancelled) => {
                        Err(SummaryError::Runner(fell_agent::ai::AiError::Cancelled))
                    }
                    Err(CoreError::Invalid(_)) => {
                        Err(SummaryError::Runner(fell_agent::ai::AiError::InvalidOutput))
                    }
                    Err(_) => Err(SummaryError::Storage),
                }
            },
            None,
        )
    }
}

fn summary_harness_allowed(
    settings: &AiFeatureSettings,
    config: &Config,
    harness: &str,
    uses_panel: bool,
) -> bool {
    // A task prepared with an override can't fall back to the panel while it waits.
    let panel = config.selected().filter(|_| uses_panel);
    matches!(
        settings.policy(panel, |id| config.locality(id)),
        AiPolicy::Allowed { harness_id, .. } if harness_id == harness
    )
}

/// Recheck wall time on the store thread, including while offline or idle.
fn run_interactive(
    store: &Store,
    jobs: &mpsc::Receiver<Job>,
    notices: &UnboundedSender<WorkerEvent>,
    seen_snoozes: &mut Option<i64>,
    recovered: &mut dyn FnMut(),
    stop: &AtomicBool,
) {
    let mut next_snooze = Instant::now();
    let mut failed = false;
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        if now >= next_snooze {
            next_snooze = now + Duration::from_millis(500);
            match store
                .wake_snoozes(crate::present::now_unix())
                .and_then(|()| store.snooze_revision())
            {
                Ok(revision) => {
                    failed = false;
                    if seen_snoozes.replace(revision) != Some(revision) {
                        let _ = notices.unbounded_send(WorkerEvent::SnoozesChanged);
                    }
                }
                Err(err) if !failed => {
                    failed = true;
                    diagnostic!(
                        WARN,
                        "Could not wake snoozed mail",
                        error = &err as &dyn std::error::Error
                    );
                }
                Err(_) => {}
            }
        }
        match jobs.recv_timeout(next_snooze.saturating_duration_since(Instant::now())) {
            Ok(job) => {
                job(store);
                recovered();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn send<R: Send + 'static>(
    lane: &mpsc::Sender<Job>,
    job: impl FnOnce(&Store) -> R + Send + 'static,
    fallback: Option<&mpsc::Sender<Job>>,
) -> oneshot::Receiver<R> {
    let (tx, rx) = oneshot::channel();
    if let Err(error) = lane.send(Box::new(move |store| {
        let _ = tx.send(job(store));
    })) && let Some(fallback) = fallback
    {
        let _ = fallback.send(error.0);
    }
    rx
}

/// Waits between attempts to open the second connection. Until one
/// succeeds, background jobs run on the interactive lane.
const BACKGROUND_RETRIES: [Duration; 4] = [
    Duration::from_millis(250),
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(30),
];

const PART_CACHE_SWEEP_INTERVAL: Duration = Duration::from_secs(1);
const CORRESPONDENT_RECHECK: Duration = Duration::from_secs(1);
const CORRESPONDENT_BATCH_GAP: Duration = Duration::from_millis(2);

/// Open the second connection on its own thread, retrying a few times.
/// Publish the final open error before dropping the queued jobs.
fn spawn_background(
    path: PathBuf,
    state: Arc<BackgroundState>,
    jobs: mpsc::Receiver<Job>,
    notices: UnboundedSender<WorkerEvent>,
    stop: Arc<AtomicBool>,
    open: impl Fn(&Path) -> CoreResult<Store> + Send + 'static,
    retries: &'static [Duration],
) -> Option<JoinHandle<()>> {
    let lane = state.clone();
    let thread = std::thread::Builder::new()
        .name("fell-store-background".into())
        .spawn(move || {
            let mut restart = Restart::new(Worker::BackgroundStore, |worker| {
                notices.unbounded_send(worker).is_ok()
            });
            let Some(Some(store)) = restart.run(|recovered| {
                let mut waits = retries.iter();
                loop {
                    if stop.load(Ordering::Acquire) {
                        break None;
                    }
                    match open(&path) {
                        Ok(store) => {
                            store.warm_search();
                            recovered();
                            break Some(store);
                        }
                        Err(err) => {
                            diagnostic!(
                                DEBUG,
                                "Mailbox background connection failed",
                                error = &err as &dyn std::error::Error
                            );
                            match waits.next() {
                                // Nobody is left to serve once the window is gone.
                                Some(_) if Arc::strong_count(&lane) == 1 => break None,
                                Some(wait) => std::thread::sleep(*wait),
                                None => {
                                    let _ = lane.open_error.set(Arc::new(err));
                                    break None;
                                }
                            }
                        }
                    }
                }
            }) else {
                return;
            };
            diagnostic!(DEBUG, "Mailbox background connection opened");
            lane.ready.store(true, Ordering::Release);
            drop(lane);
            restart.run(|recovered| run_background(&store, &jobs, recovered, &stop));
        });
    match thread {
        Ok(thread) => Some(thread),
        Err(error) => {
            let _ = state.open_error.set(Arc::new(error.into()));
            None
        }
    }
}

fn run_background(
    store: &Store,
    jobs: &mpsc::Receiver<Job>,
    recovered: &mut dyn FnMut(),
    stop: &AtomicBool,
) {
    // Sweep after startup and between jobs, even while working offline or
    // when nobody has opened an attachment in this window.
    let mut next_sweep = Instant::now();
    let mut next_correspondents = next_sweep;
    let mut next_html_keywords = next_sweep;
    let mut failed = false;
    while !stop.load(Ordering::Acquire) {
        if Instant::now() >= next_sweep {
            match store.clean_default_part_cache() {
                Ok(()) => failed = false,
                Err(err) => {
                    if !failed {
                        diagnostic!(
                            WARN,
                            "Could not remove cached parts",
                            error = &err as &dyn std::error::Error
                        );
                    }
                    failed = true;
                }
            }
            next_sweep = Instant::now() + PART_CACHE_SWEEP_INTERVAL;
        }
        let due = next_sweep.min(next_correspondents).min(next_html_keywords);
        match jobs.recv_timeout(due.saturating_duration_since(Instant::now())) {
            Ok(job) => {
                job(store);
                recovered();
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= next_html_keywords {
                    let wait = match store.maintain_html_keywords() {
                        Ok(true) => CORRESPONDENT_BATCH_GAP,
                        Ok(false) => CORRESPONDENT_RECHECK,
                        Err(err) => {
                            diagnostic!(
                                DEBUG,
                                "Could not refresh HTML search index",
                                error = &err as &dyn std::error::Error
                            );
                            CORRESPONDENT_RECHECK
                        }
                    };
                    next_html_keywords = Instant::now() + wait;
                }
                if Instant::now() >= next_correspondents {
                    // A queued read gets a turn between batches, and a
                    // waiting writer gets time to take SQLite's lock.
                    let more = match store.maintain_correspondents() {
                        Ok(more) => more,
                        Err(err) => {
                            diagnostic!(
                                DEBUG,
                                "Could not refresh correspondents",
                                error = &err as &dyn std::error::Error
                            );
                            false
                        }
                    };
                    let wait = if more {
                        CORRESPONDENT_BATCH_GAP
                    } else {
                        CORRESPONDENT_RECHECK
                    };
                    next_correspondents = Instant::now() + wait;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = store.clean_default_part_cache();
                return;
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use futures::StreamExt as _;

    fn memory_store() -> Store {
        Store::open_in_memory().unwrap()
    }

    fn spawn<T: Send + 'static>(
        open: impl Fn() -> (Store, T) + Send + 'static,
    ) -> (StoreClient, oneshot::Receiver<T>) {
        StoreClient::spawn(open, futures::channel::mpsc::unbounded().0)
    }

    #[test]
    fn enabled_ask_reports_an_invalid_harness_config() {
        let settings = AiFeatureSettings {
            enabled: true,
            harness_override: None,
        };
        let invalid_config = || crate::agent_config::parse("[unfinished");
        assert!(matches!(
            ask_harness_for(&settings, invalid_config),
            Err(AskHarnessError::Configuration(
                crate::agent_config::Problem::Invalid(_)
            ))
        ));
        assert!(
            ask_harness_for(&AiFeatureSettings::default(), invalid_config)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn a_panicked_job_rolls_back_and_answers_with_an_error_on_both_lanes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.db");
        let opened = path.clone();
        let (notices, mut restarts) = futures::channel::mpsc::unbounded();
        let (client, ready) =
            StoreClient::spawn(move || (Store::open(&opened).unwrap(), ()), notices);
        futures::executor::block_on(ready).unwrap();
        futures::executor::block_on(client.call_maintenance(|_| ())).unwrap();
        futures::executor::block_on(async {
            let job = |store: &Store| {
                store.testing_with_uncommitted_write(|| panic!("interrupted write"))
            };
            let complete = |store: &Store| store.testing_with_uncommitted_write(|| ());
            // A concurrent SQLite connection sees neither interrupted write.
            assert!(client.call(job).await.is_err());
            assert_eq!(
                restarts.next().await,
                Some(WorkerEvent::Restarted(Worker::Store))
            );
            assert!(matches!(
                client.call_maintenance(job).await,
                Err(MaintenanceError::Canceled)
            ));
            assert_eq!(
                restarts.next().await,
                Some(WorkerEvent::Restarted(Worker::BackgroundStore))
            );
            client.call(complete).await.unwrap().unwrap();
            let connection = rusqlite::Connection::open(path).unwrap();
            let value: String = connection
                .query_row(
                    "SELECT value FROM meta WHERE key = 'uncommitted-test'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(value, "1");
        });
    }

    #[test]
    fn jobs_run_off_the_calling_thread_in_order() {
        let (client, ready) = spawn(|| (memory_store(), std::thread::current().id()));
        let store_thread = futures::executor::block_on(ready).unwrap();
        assert_ne!(store_thread, std::thread::current().id());
        let first = client.call(|_| 1);
        let second = client.call(|_| 2);
        assert_eq!(futures::executor::block_on(second).unwrap(), 2);
        assert_eq!(futures::executor::block_on(first).unwrap(), 1);
    }

    #[test]
    fn a_mailbox_file_starts_loading_search_when_it_opens() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_path_buf();
        let opened = dir.join("mail.db");
        let (client, ready) = spawn(move || (Store::open(&opened).unwrap(), ()));
        futures::executor::block_on(ready).unwrap();
        let asked = client.call_maintenance(|store| store.testing_search_warm_asked());
        assert!(futures::executor::block_on(asked).unwrap());
        drop(client);
    }

    #[test]
    fn an_in_memory_mailbox_runs_background_jobs_on_its_one_lane() {
        let (client, ready) = spawn(|| (memory_store(), ()));
        futures::executor::block_on(ready).unwrap();
        let answer = client.call_background(|store| store.db_path().is_none());
        assert!(futures::executor::block_on(answer).unwrap());
        let search = client.call_search(|store| store.db_path().is_none());
        assert!(futures::executor::block_on(search).unwrap());
        assert!(!client.has_background_lane());
    }

    #[test]
    fn an_in_memory_mailbox_runs_maintenance_before_and_after_readiness() {
        let (release, start) = mpsc::channel();
        let (client, ready) = spawn(move || {
            start.recv().unwrap();
            (memory_store(), std::thread::current().id())
        });
        let check_lane = |_: &Store| std::thread::current().id();
        let queued = client.call_maintenance(check_lane);
        release.send(()).unwrap();
        let store_thread = futures::executor::block_on(ready).unwrap();
        assert_eq!(futures::executor::block_on(queued).unwrap(), store_thread);
        let queued = client.call_maintenance(check_lane);
        assert_eq!(futures::executor::block_on(queued).unwrap(), store_thread);
        client.stop().unwrap().join().unwrap();
    }

    #[test]
    fn a_failed_background_open_answers_queued_and_later_maintenance() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mail.db");
        let (enter, entered) = mpsc::sync_channel(0);
        let (release, gate) = mpsc::channel();
        let (client, ready) = StoreClient::spawn_with_background(
            move || {
                gate.recv().unwrap();
                (Store::open(&path).unwrap(), std::thread::current().id())
            },
            futures::channel::mpsc::unbounded().0,
            move |_| {
                enter.send(()).unwrap();
                Err(CoreError::Invalid("test background open failed".into()))
            },
            &[Duration::ZERO],
        );
        fn should_not_run(_: &Store) {
            panic!("ran file-backed maintenance");
        }
        let before_ready = client.call_maintenance(should_not_run);
        release.send(()).unwrap();
        let reader = futures::executor::block_on(ready).unwrap();
        let queued = client.call_maintenance(should_not_run);
        let body = client.call_body_read(|_| std::thread::current().id());
        entered.recv().unwrap();
        entered.recv().unwrap();

        futures::executor::block_on(async {
            for result in [
                before_ready.await,
                queued.await,
                client.call_maintenance(should_not_run).await,
            ] {
                assert!(matches!(
                    result,
                    Err(MaintenanceError::BackgroundUnavailable(error))
                        if matches!(&*error, CoreError::Invalid(reason) if reason == "test background open failed")
                ));
            }
            assert_eq!(body.await.unwrap(), reader);
            assert_eq!(
                client
                    .call_body_read(|_| std::thread::current().id())
                    .await
                    .unwrap(),
                reader
            );
        });
        client.stop().unwrap().join().unwrap();
        assert!(matches!(
            futures::executor::block_on(client.call_maintenance(should_not_run)),
            Err(MaintenanceError::Canceled)
        ));
    }

    #[test]
    fn search_uses_the_open_connection_when_the_background_lane_is_unavailable() {
        let (interactive, reader_jobs) = mpsc::channel();
        let (background, background_jobs) = mpsc::channel();
        let client = StoreClient {
            interactive,
            background_state: Arc::new(BackgroundState::default()),
            file_backed: Arc::new(AtomicBool::new(true)),
            background,
            stopping: Arc::new(AtomicBool::new(false)),
            thread: Arc::new(Mutex::new(None)),
        };
        let store = memory_store();

        // The second connection is still opening and cannot take jobs yet.
        let search = client.call_search(|_| 1);
        assert!(matches!(
            background_jobs.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        reader_jobs.try_recv().unwrap()(&store);
        assert_eq!(futures::executor::block_on(search).unwrap(), 1);

        // A disconnected lane must also fall back, even if readiness was set.
        client.background_state.ready.store(true, Ordering::Release);
        drop(background_jobs);
        let search = client.call_search(|_| 2);
        reader_jobs.try_recv().unwrap()(&store);
        assert_eq!(futures::executor::block_on(search).unwrap(), 2);
    }

    fn fixture_mailbox() -> (Store, AccountId) {
        let store = memory_store();
        let account = crate::fixtures::fixture_account();
        crate::fixtures::seed_if_empty(&store, &account).unwrap();
        (store, account.id)
    }

    pub(crate) fn summary_fixture(enabled: bool) -> (SummaryStore, SummaryRequest) {
        let (client, request) = spawn(move || {
            let (store, account) = fixture_mailbox();
            let thread = store.list_threads(&account).unwrap()[0].thread_id.clone();
            store
                .set_ai_feature_settings(
                    &account,
                    AiFeature::Summary,
                    &AiFeatureSettings {
                        enabled,
                        harness_override: None,
                    },
                )
                .unwrap();
            store
                .set_agent_grant(&account, "goose", AgentGrant::enabled(true, false, false))
                .unwrap();
            (
                store,
                SummaryRequest {
                    account: fell_api::AccountId::new(account.as_str()),
                    thread: fell_api::ThreadId::new(thread.as_str()),
                    refresh: false,
                    cancel: SummaryCancel::default(),
                },
            )
        });
        (
            client.summaries(),
            futures::executor::block_on(request).unwrap(),
        )
    }

    #[test]
    fn only_a_launching_summary_is_noted_in_the_ledger() {
        use futures::executor::block_on;
        let config = || crate::agent_config::parse("[panel]\nharness = 'goose'\n").unwrap();
        let (store, request) = summary_fixture(true);
        let account = AccountId(request.account.as_str().into());
        let ledger = |store: &SummaryStore| {
            let account = account.clone();
            block_on(send(
                &store.lane,
                move |store| store.ai_task_ledger(&account, 10).unwrap(),
                None,
            ))
            .unwrap()
        };
        let Ok(PreparedSummary::Generate(work)) =
            block_on(store.prepare(&request, Ok(config()))).unwrap()
        else {
            panic!("the fixture thread has no summary yet");
        };
        let messages = work.input.context().items.len() as u32;
        assert!(messages > 0);

        // Revoking read access stops the launch and leaves no row.
        let revoke = account.clone();
        block_on(send(
            &store.lane,
            move |store| {
                store
                    .set_agent_grant(&revoke, "goose", AgentGrant::DISABLED)
                    .unwrap()
            },
            None,
        ))
        .unwrap();
        assert_eq!(
            block_on(store.authorize(&work, config())).unwrap(),
            Err(SummaryError::ReadAccess)
        );
        assert!(ledger(&store).is_empty());

        let grant = account.clone();
        block_on(send(
            &store.lane,
            move |store| {
                store
                    .set_agent_grant(&grant, "goose", AgentGrant::enabled(true, false, false))
                    .unwrap()
            },
            None,
        ))
        .unwrap();
        assert_eq!(block_on(store.authorize(&work, config())).unwrap(), Ok(()));
        // Authorizing alone records nothing: the harness may still fail to resolve.
        assert!(ledger(&store).is_empty());
        // A task cancelled while its row waited for the lane writes nothing.
        let live = |cancel: &AiCancel| {
            fell_agent::ai::TaskLiveness::new(
                cancel.clone(),
                Instant::now() + Duration::from_secs(60),
            )
        };
        let cancelled = AiCancel::default();
        cancelled.cancel();
        assert_eq!(
            block_on(store.launch_note(&work, &config()).record(live(&cancelled))).unwrap(),
            Err(SummaryError::Runner(fell_agent::ai::AiError::Cancelled))
        );
        assert!(ledger(&store).is_empty());
        assert_eq!(
            block_on(
                store
                    .launch_note(&work, &config())
                    .record(live(&AiCancel::default()))
            )
            .unwrap(),
            Ok(())
        );
        let ledger = ledger(&store);
        assert_eq!(ledger.len(), 1);
        assert_eq!(ledger[0].feature, AiFeature::Summary);
        assert_eq!(ledger[0].harness_id, "goose");
        assert_eq!(ledger[0].message_count, messages);
    }

    #[test]
    fn search_completion_works_with_one_connection() {
        let (client, ready) = spawn(fixture_mailbox);
        let account = futures::executor::block_on(ready).unwrap();
        let reply = client.call_search_completion(move |store| {
            store.search_suggestions(&account, fell_core::SearchField::Folder, "in", 4)
        });
        assert_eq!(
            futures::executor::block_on(reply).unwrap().unwrap(),
            ["INBOX"]
        );
    }

    #[test]
    fn search_completion_waits_for_the_background_lane_and_recovers_if_it_closes() {
        let (interactive, reader_jobs) = mpsc::channel();
        let (background, background_jobs) = mpsc::channel();
        let client = StoreClient {
            interactive,
            background_state: Arc::new(BackgroundState::default()),
            file_backed: Arc::new(AtomicBool::new(true)),
            background,
            stopping: Arc::new(AtomicBool::new(false)),
            thread: Arc::new(Mutex::new(None)),
        };
        let store = memory_store();

        futures::executor::block_on(async {
            let mut completion = std::pin::pin!(client.call_search_completion(|_| 1));
            assert!(futures::poll!(completion.as_mut()).is_pending());
            assert!(matches!(
                reader_jobs.try_recv(),
                Err(mpsc::TryRecvError::Empty)
            ));
            let job = background_jobs.try_recv().unwrap();
            job(&store);
            assert_eq!(completion.await.unwrap(), 1);

            let mut completion = std::pin::pin!(client.call_search_completion(|_| 2));
            assert!(futures::poll!(completion.as_mut()).is_pending());
            drop(background_jobs);
            assert!(futures::poll!(completion.as_mut()).is_pending());
            let job = reader_jobs.try_recv().unwrap();
            job(&store);
            assert_eq!(completion.await.unwrap(), 2);
        });
    }

    #[test]
    fn a_slow_search_does_not_hold_up_the_reader() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_path_buf();
        let path = dir.join("mail.db");
        let opened = path.clone();
        let (client, ready) = spawn(move || (Store::open(&opened).unwrap(), ()));
        futures::executor::block_on(ready).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !client.has_background_lane() {
            assert!(Instant::now() < deadline, "background lane never opened");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Hold the background lane busy until the reader has its answer.
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let slow = client.call_search(move |_| {
            entered_tx.send(()).unwrap();
            let _ = gate.recv();
        });
        entered.recv_timeout(Duration::from_secs(5)).unwrap();
        let (answer_tx, answer) = std::sync::mpsc::channel();
        let quick = client.call(|store| store.list_accounts().map(|accounts| accounts.len()));
        std::thread::spawn(move || {
            let _ = answer_tx.send(futures::executor::block_on(quick));
        });
        let got = answer.recv_timeout(Duration::from_secs(5));
        release.send(()).unwrap();
        futures::executor::block_on(slow).unwrap();
        assert_eq!(
            got.expect("the reader waited behind a background job")
                .unwrap()
                .unwrap(),
            0
        );
        drop(client);
    }

    #[test]
    fn the_background_lane_ends_with_its_clients() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_path_buf();
        let path = dir.join("mail.db");
        let opened = path.clone();
        let (client, ready) = spawn(move || (Store::open(&opened).unwrap(), ()));
        futures::executor::block_on(ready).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !client.has_background_lane() {
            assert!(Instant::now() < deadline, "background lane never opened");
            std::thread::sleep(Duration::from_millis(5));
        }
        let lane = Arc::clone(&client.background_state);
        drop(client);
        let deadline = Instant::now() + Duration::from_secs(5);
        while Arc::strong_count(&lane) > 1 {
            assert!(
                Instant::now() < deadline,
                "the background thread kept the lane"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        // Only this handle is left, so dropping it closes the job channel
        // and the background thread's recv loop ends.
        assert_eq!(Arc::strong_count(&lane), 1);
    }
}
