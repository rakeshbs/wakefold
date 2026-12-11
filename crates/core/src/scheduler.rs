//! Resume durable runs when their saved waits resolve.

use std::collections::{HashMap, HashSet, VecDeque};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use futures_timer::Delay;
use futures_util::future::{BoxFuture, Fuse, FusedFuture, FutureExt};
use futures_util::stream::{FuturesUnordered, StreamExt};
use rusqlite::OptionalExtension;
use thiserror::Error;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinSet;

use crate::execution::SchedulerClaim;
use crate::journal::{DriverJournal, PAUSE_INTERVAL, WorkspaceReader, WorkspaceWriter};
use crate::wait::current_millis;
use crate::{
    AgentId, CancellationToken, ChatId, JournalError, ModelUpdate, Provider, RunError, RunId,
    RunOptions, RunOutcome, SharedSkill, Skill, WorkspaceError, WorkspaceExecution, WorkspaceStore,
};

// Polling also discovers writes from other processes and changes to the wall clock.
const MAX_IDLE_DELAY: Duration = Duration::from_millis(250);
const MIN_IDLE_DELAY: Duration = Duration::from_millis(1);

/// Identity of a durable run ready to start or resume.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ScheduledRun {
    /// Identity of the particular request being scheduled.
    pub run_id: RunId,
    /// ID assigned by the workspace store.
    pub agent_id: AgentId,
    /// Chat UUID used to open the journal.
    pub chat_id: ChatId,
    /// Run key used to open the journal.
    pub run_key: String,
    /// The root that spawned this child, if any.
    pub parent_agent_id: Option<AgentId>,
    /// Settings saved at admission. Direct SDK runs supply their configuration through the host.
    pub settings: Option<Box<crate::AgentSettings>>,
    /// Model selected for this turn, inherited by children it spawns.
    pub model_override: Option<String>,
}

type ModelObserver<'a> = Box<dyn FnMut(u64, ModelUpdate<'_>) + Send + 'a>;

/// Configuration the host supplies when the scheduler resumes a run.
#[non_exhaustive]
pub struct ScheduledRunConfig<'a> {
    provider: &'a dyn Provider,
    skills: &'a [Skill<'a>],
    options: RunOptions,
    on_model_update: Option<ModelObserver<'a>>,
}

impl<'a> ScheduledRunConfig<'a> {
    /// Use this provider and skill catalog to resume the scheduled run.
    pub fn new(provider: &'a dyn Provider, skills: &'a [Skill<'a>], options: RunOptions) -> Self {
        Self {
            provider,
            skills,
            options,
            on_model_update: None,
        }
    }

    /// Observe visible output from each in-flight model turn in this run.
    #[must_use]
    pub fn with_model_updates(
        mut self,
        observe: impl FnMut(u64, ModelUpdate<'_>) + Send + 'a,
    ) -> Self {
        self.on_model_update = Some(Box::new(observe));
        self
    }
}

impl std::fmt::Debug for ScheduledRunConfig<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScheduledRunConfig")
            .field("skill_count", &self.skills.len())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// Shared provider and skills for a run dispatched as its own Tokio task.
pub struct ScheduledTaskConfig {
    provider: Arc<dyn Provider>,
    skills: Arc<[SharedSkill]>,
    options: RunOptions,
    on_model_update: Option<ModelObserver<'static>>,
}

impl ScheduledTaskConfig {
    /// Use the same provider and skill catalog across independently scheduled runs.
    pub fn new(
        provider: Arc<dyn Provider>,
        skills: Arc<[SharedSkill]>,
        options: RunOptions,
    ) -> Self {
        Self {
            provider,
            skills,
            options,
            on_model_update: None,
        }
    }

    /// Observe visible output from each in-flight model turn in this run.
    #[must_use]
    pub fn with_model_updates(
        mut self,
        observe: impl FnMut(u64, ModelUpdate<'_>) + Send + 'static,
    ) -> Self {
        self.on_model_update = Some(Box::new(observe));
        self
    }
}

impl std::fmt::Debug for ScheduledTaskConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ScheduledTaskConfig")
            .field("skill_count", &self.skills.len())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// A failure to find or resume a run ready to wake.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum SchedulerError {
    /// A database operation on the wait queue failed.
    #[error(transparent)]
    Journal(#[from] JournalError),
    /// The scheduler could not start a SQLite worker.
    #[error("could not start a scheduler storage worker")]
    StartWorker(#[source] std::io::Error),
    /// The storage worker exited without returning a response.
    #[error("scheduler storage worker stopped")]
    WorkerStopped,
    /// An independently scheduled agent task did not exit normally.
    #[error("scheduled agent task failed")]
    TaskFailed(#[from] tokio::task::JoinError),
    /// A scheduled run's workspace could not be opened.
    #[error(transparent)]
    Workspace(#[from] WorkspaceError),
    /// The host has no configuration for a ready run.
    #[error("no agent configuration for run {} in chat {}", .0.run_key, .0.chat_id)]
    MissingAgent(ScheduledRun),
    /// A driver returned an error while resuming a scheduled run.
    #[error("could not resume run {} in chat {}", run.run_key, run.chat_id)]
    Resume {
        /// Run whose driver failed.
        run: ScheduledRun,
        /// Error from the driver.
        #[source]
        source: Box<RunError>,
    },
}

struct ReadyRun {
    run: ScheduledRun,
    prompt: String,
}

struct Schedule {
    ready: Vec<ReadyRun>,
    delay: Duration,
    timers_due: bool,
}

enum RunDriverConfig<'a> {
    Borrowed(ScheduledRunConfig<'a>),
    Owned(ScheduledTaskConfig),
}

type DriverResult = (ScheduledRun, Result<Option<RunOutcome>, SchedulerError>);

#[derive(Default)]
struct Drivers<'a> {
    borrowed: FuturesUnordered<BoxFuture<'a, DriverResult>>,
    spawned: JoinSet<DriverResult>,
}

struct SchedulerStorage {
    reader: Arc<WorkspaceReader>,
    writer: WorkspaceWriter,
    execution: Arc<SchedulerClaim>,
}

impl<'a> Drivers<'a> {
    fn start(
        &mut self,
        storage: Arc<SchedulerStorage>,
        ready: ReadyRun,
        config: Option<RunDriverConfig<'a>>,
        record_failures: bool,
        pause: CancellationToken,
    ) {
        match config {
            Some(RunDriverConfig::Owned(config)) => {
                self.spawned.spawn(async move {
                    let skills: Vec<_> = config.skills.iter().map(SharedSkill::as_skill).collect();
                    let config = ScheduledRunConfig {
                        provider: config.provider.as_ref(),
                        skills: &skills,
                        options: config.options,
                        on_model_update: config.on_model_update,
                    };
                    drive_run(&storage, ready, Some(config), record_failures, pause).await
                });
            }
            config => {
                let config = match config {
                    Some(RunDriverConfig::Borrowed(config)) => Some(config),
                    _ => None,
                };
                self.borrowed.push(Box::pin(async move {
                    drive_run(&storage, ready, config, record_failures, pause).await
                }));
            }
        }
    }

    async fn next(&mut self) -> Result<DriverResult, SchedulerError> {
        tokio::select! {
            result = self.borrowed.next(), if !self.borrowed.is_empty() => {
                result.ok_or(SchedulerError::WorkerStopped)
            }
            result = self.spawned.join_next(), if !self.spawned.is_empty() => {
                Ok(result.ok_or(SchedulerError::WorkerStopped)??)
            }
        }
    }

    async fn shutdown(&mut self) {
        self.borrowed.clear();
        self.spawned.shutdown().await;
    }
}

#[derive(Clone, Copy)]
enum RunSelection {
    AllRunnable,
    AdmittedOnly,
}

enum FailurePolicy<F> {
    Propagate,
    Handle(F),
    Record,
}

type BuiltInFailurePolicy = FailurePolicy<fn(SchedulerError) -> Result<(), SchedulerError>>;

impl<F: FnMut(SchedulerError) -> Result<(), SchedulerError>> FailurePolicy<F> {
    fn report(&mut self, error: SchedulerError) -> Result<(), SchedulerError> {
        match self {
            Self::Handle(handler) => handler(error),
            // Errors that escape a recording driver must reach the caller.
            Self::Propagate | Self::Record => Err(error),
        }
    }
}

struct ActiveRun {
    id: RunId,
    pause: CancellationToken,
    // A committed wake can arrive just before this driver reports suspension.
    ready_after_exit: Option<RunId>,
}

#[derive(Default)]
struct ActiveRuns {
    by_agent: HashMap<AgentId, ActiveRun>,
    recheck: VecDeque<RunId>,
}

impl ActiveRuns {
    fn defer_if_running(&mut self, agent: AgentId, run: RunId) -> bool {
        if let Some(active) = self.by_agent.get_mut(&agent) {
            active.ready_after_exit = Some(run);
            return true;
        }
        false
    }

    fn started(&mut self, agent: AgentId, run: RunId, pause: CancellationToken) {
        self.by_agent.insert(
            agent,
            ActiveRun {
                id: run,
                pause,
                ready_after_exit: None,
            },
        );
    }

    fn finished(&mut self, agent: AgentId) {
        if let Some(run) = self
            .by_agent
            .remove(&agent)
            .and_then(|active| active.ready_after_exit)
        {
            self.recheck.push_back(run);
        }
    }

    fn pause(&self, agent: AgentId, run: RunId) {
        if let Some(active) = self.by_agent.get(&agent)
            && active.id == run
        {
            active.pause.cancel();
        }
    }
}

enum DispatchRead {
    Schedule(Schedule),
    Ready(Option<ReadyRun>),
    Paused(Vec<(AgentId, RunId)>),
}

impl WorkspaceStore {
    /// Drive queued runs and resolved waits until cancelled or a run fails.
    ///
    /// Startup finds overdue timers and wakes already committed before a restart.
    /// Supply the original provider, skill catalog and limits for each run from
    /// `configure`. The scheduler reads the original prompt from its journal.
    /// `on_outcome` receives each finished or newly suspended run.
    ///
    /// At most `max_concurrent` runs are active at once. Cancelling the scheduler
    /// drops its active drivers, which can be recovered from the journal. A
    /// suspended run holds no driver and uses no slot. A wait delivery committed
    /// in this process wakes the scheduler. While idle it also polls for work
    /// at least every 250 ms, including writes from other processes.
    /// Scheduled agents share a bounded reader and writer. No driver holds a database
    /// connection while a model or tool is running. Pauses are signalled after commit
    /// and checked periodically for changes from other processes.
    /// The scheduler owns workspace execution until its accepted writes finish.
    ///
    /// # Errors
    ///
    /// Returns [`JournalError::WorkspaceInUse`] inside [`SchedulerError::Journal`]
    /// if the workspace already has an execution owner. A storage or driver failure
    /// stops the scheduler. Ready runs stay in the database until they finish or
    /// suspend again.
    pub async fn run_scheduler<'a>(
        self,
        max_concurrent: NonZeroUsize,
        cancellation: &CancellationToken,
        mut configure: impl FnMut(&ScheduledRun) -> ScheduledRunConfig<'a>,
        on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
    ) -> Result<(), SchedulerError> {
        self.run_scheduler_with_agent_lookup(
            max_concurrent,
            cancellation,
            |run| Some(configure(run)),
            on_outcome,
        )
        .await
    }

    /// Drive runnable SDK and daemon runs, looking up each provider in the host.
    ///
    /// # Errors
    ///
    /// Returns [`SchedulerError::MissingAgent`] for an unknown run configuration or
    /// any failure reported by [`Self::run_scheduler`].
    pub async fn run_scheduler_with_agent_lookup<'a>(
        self,
        max_concurrent: NonZeroUsize,
        cancellation: &CancellationToken,
        mut configure: impl FnMut(&ScheduledRun) -> Option<ScheduledRunConfig<'a>>,
        on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
    ) -> Result<(), SchedulerError> {
        self.drive_scheduler(
            RunSelection::AllRunnable,
            max_concurrent,
            cancellation,
            |run| configure(run).map(RunDriverConfig::Borrowed),
            on_outcome,
            BuiltInFailurePolicy::Propagate,
        )
        .await
    }

    /// Drive admitted agents using their saved settings and the host's provider lookup.
    /// Direct SDK runs use the host-supplied configuration in [`Self::run_scheduler`].
    ///
    /// # Errors
    ///
    /// Returns [`SchedulerError::MissingAgent`] when the lookup returns `None`, or
    /// any failure reported by [`Self::run_scheduler`].
    pub async fn run_admitted_agents<'a>(
        self,
        max_concurrent: NonZeroUsize,
        cancellation: &CancellationToken,
        mut configure: impl FnMut(&ScheduledRun) -> Option<ScheduledRunConfig<'a>>,
        on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
    ) -> Result<(), SchedulerError> {
        self.drive_scheduler(
            RunSelection::AdmittedOnly,
            max_concurrent,
            cancellation,
            |run| configure(run).map(RunDriverConfig::Borrowed),
            on_outcome,
            BuiltInFailurePolicy::Propagate,
        )
        .await
    }

    /// Drive admitted agents and let the host handle individual run failures.
    ///
    /// `on_failure` receives [`SchedulerError::MissingAgent`] and [`SchedulerError::Resume`].
    /// A handler that continues should pause or otherwise retire the failed run
    /// so it is no longer selected by the scheduler. To record terminal failures
    /// during execution, use [`Self::run_admitted_agents_recording_failures`].
    ///
    /// # Errors
    /// Returns a scheduler infrastructure error or an error from `on_failure`.
    pub async fn run_admitted_agents_with_failure_handler<'a>(
        self,
        max_concurrent: NonZeroUsize,
        cancellation: &CancellationToken,
        mut configure: impl FnMut(&ScheduledRun) -> Option<ScheduledRunConfig<'a>>,
        on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
        on_failure: impl FnMut(SchedulerError) -> Result<(), SchedulerError>,
    ) -> Result<(), SchedulerError> {
        self.drive_scheduler(
            RunSelection::AdmittedOnly,
            max_concurrent,
            cancellation,
            |run| configure(run).map(RunDriverConfig::Borrowed),
            on_outcome,
            FailurePolicy::Handle(on_failure),
        )
        .await
    }

    /// Drive admitted agents and record individual run failures in their journals.
    ///
    /// Failure records use the same workspace writer as other journal commits.
    ///
    /// # Errors
    /// Returns an error if the scheduler cannot access storage or record a failure.
    pub async fn run_admitted_agents_recording_failures<'a>(
        self,
        max_concurrent: NonZeroUsize,
        cancellation: &CancellationToken,
        mut configure: impl FnMut(&ScheduledRun) -> Option<ScheduledRunConfig<'a>>,
        on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
    ) -> Result<(), SchedulerError> {
        self.drive_scheduler(
            RunSelection::AdmittedOnly,
            max_concurrent,
            cancellation,
            |run| configure(run).map(RunDriverConfig::Borrowed),
            on_outcome,
            BuiltInFailurePolicy::Record,
        )
        .await
    }

    /// Drive admitted runs in independent Tokio tasks, recording individual failures.
    ///
    /// This entry point requires a Tokio runtime. Each active agent has one task
    /// and suspended runs release their slots. Configuration is shared with the
    /// tasks so their execution does not borrow the dispatcher.
    ///
    /// # Errors
    ///
    /// Returns an error if storage, task execution, or recording a failure fails.
    pub async fn run_admitted_agent_tasks(
        self,
        max_concurrent: NonZeroUsize,
        cancellation: &CancellationToken,
        mut configure: impl FnMut(&ScheduledRun) -> Option<ScheduledTaskConfig>,
        on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
    ) -> Result<(), SchedulerError> {
        self.drive_scheduler(
            RunSelection::AdmittedOnly,
            max_concurrent,
            cancellation,
            |run| configure(run).map(RunDriverConfig::Owned),
            on_outcome,
            BuiltInFailurePolicy::Record,
        )
        .await
    }

    async fn drive_scheduler<'a>(
        mut self,
        selection: RunSelection,
        max_concurrent: NonZeroUsize,
        cancellation: &CancellationToken,
        mut configure: impl FnMut(&ScheduledRun) -> Option<RunDriverConfig<'a>>,
        mut on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
        mut failures: FailurePolicy<impl FnMut(SchedulerError) -> Result<(), SchedulerError>>,
    ) -> Result<(), SchedulerError> {
        let signals = self.signals.clone();
        // Subscribe before startup discovery so a concurrent commit cannot disappear.
        let mut ready_events = signals.ready.subscribe();
        let execution = match self.scheduler_claim.take() {
            Some(claim) => claim,
            None => WorkspaceExecution::lock(self.state.clone())?.claim_scheduler()?,
        };
        let storage = Arc::new(SchedulerStorage {
            writer: WorkspaceWriter::open(&self.state)?,
            reader: Arc::new(WorkspaceReader::start(self)?),
            execution,
        });
        let reader = &storage.reader;
        let writer = &storage.writer;
        let record_failures = matches!(failures, FailurePolicy::Record);
        let mut drivers = Drivers::default();
        let mut active = ActiveRuns::default();
        let mut read = Fuse::<BoxFuture<'static, Result<DispatchRead, JournalError>>>::terminated();
        let mut timers = Fuse::<BoxFuture<'static, Result<usize, JournalError>>>::terminated();
        let mut recovery_tick = Fuse::<Delay>::terminated();
        let mut pause_tick = Delay::new(PAUSE_INTERVAL);
        let mut recover = true;
        let mut check_pauses = false;

        let result = async {
            while !cancellation.is_cancelled() {
                let full = active.by_agent.len() >= max_concurrent.get();
                if read.is_terminated() {
                    if check_pauses {
                        check_pauses = false;
                        if !active.by_agent.is_empty() {
                            let reader = reader.clone();
                            read = async move {
                                reader.control(|store| store.paused_runs().map(DispatchRead::Paused)).await
                            }.boxed().fuse();
                        }
                    }
                    if !full && read.is_terminated() {
                        let reader = reader.clone();
                        if let Some(run) = active.recheck.pop_front() {
                            read = lookup_ready(reader, run, selection).boxed().fuse();
                        } else if recover {
                            recover = false;
                            recovery_tick = Fuse::terminated();
                            let running = active.by_agent.keys().copied().collect();
                            read = async move {
                                reader.control(move |store| {
                                    store.read_schedule(max_concurrent, selection, &running)
                                        .map(DispatchRead::Schedule)
                                }).await
                            }.boxed().fuse();
                        }
                    }
                }

                // Control reads are polled alongside completions. Even SDK callers
                // with borrowed resources can drive agents while discovery is in flight.
                let candidates = tokio::select! {
                    _ = cancellation.cancelled() => break,
                    completion = drivers.next(), if !active.by_agent.is_empty() => {
                        let (run, outcome) = completion?;
                        active.finished(run.agent_id);
                        if let Ok(Some(RunOutcome::Suspended(wait))) = &outcome
                            && matches!(wait.on, crate::WaitOn::Timer { .. })
                        {
                            recover = true;
                        }
                        match outcome {
                            Ok(Some(outcome)) => on_outcome(&run, &outcome),
                            Ok(None) => {}
                            Err(error @ SchedulerError::Resume { .. }) => failures.report(error)?,
                            Err(error) => return Err(error),
                        }
                        continue;
                    }
                    signal = ready_events.recv(), if !full && read.is_terminated() => {
                        match signal {
                            Ok(run) => read = lookup_ready(reader.clone(), run, selection).boxed().fuse(),
                            Err(RecvError::Lagged(_)) => recover = true,
                            Err(RecvError::Closed) => return Err(SchedulerError::WorkerStopped),
                        }
                        continue;
                    }
                    result = &mut read, if !read.is_terminated() => {
                        match result? {
                            DispatchRead::Ready(ready) => ready.into_iter().collect(),
                            DispatchRead::Schedule(schedule) => {
                                recovery_tick = Delay::new(schedule.delay).fuse();
                                if schedule.timers_due && timers.is_terminated() {
                                    let writer = writer.clone();
                                    timers = async move {
                                        writer.submit(move |store| {
                                            store.wake_due_timers(SystemTime::now(), max_concurrent)
                                        }).await
                                    }.boxed().fuse();
                                }
                                schedule.ready
                            }
                            DispatchRead::Paused(paused) => {
                                for (agent, run) in paused {
                                    active.pause(agent, run);
                                }
                                continue;
                            }
                        }
                    }
                    _ = &mut recovery_tick, if !recovery_tick.is_terminated() => {
                        recover = true;
                        continue;
                    }
                    _ = &mut pause_tick => {
                        check_pauses = true;
                        pause_tick.reset(PAUSE_INTERVAL);
                        continue;
                    }
                    _ = signals.pause.notified() => {
                        check_pauses = true;
                        continue;
                    }
                    woke = &mut timers, if !timers.is_terminated() => {
                        recover |= woke? > 0;
                        continue;
                    }
                };
                for ready in candidates {
                    let run = &ready.run;
                    if active.defer_if_running(run.agent_id, run.run_id) {
                        continue;
                    }
                    if active.by_agent.len() >= max_concurrent.get() || cancellation.is_cancelled() {
                        break;
                    }
                    let config = configure(run);
                    if config.is_none() && !record_failures {
                        failures.report(SchedulerError::MissingAgent(ready.run))?;
                        continue;
                    }
                    let pause = cancellation.child_token();
                    active.started(run.agent_id, run.run_id, pause.clone());
                    crate::trace_resume(run.run_id, "driver_queued");
                    drivers.start(storage.clone(), ready, config, record_failures, pause);
                }
            }
            Ok(())
        }.await;

        drivers.shutdown().await;
        // Join aborted tasks before draining accepted transactions. An externally
        // dropped scheduler also aborts all its spawned tasks through JoinSet.
        let drained = writer.submit(|_| Ok::<_, JournalError>(())).await;
        result?;
        drained?;
        Ok(())
    }

    fn paused_runs(&self) -> Result<Vec<(AgentId, RunId)>, JournalError> {
        let mut query = self
            .connection
            .prepare_cached("SELECT agent_id, run_id FROM agent_runs WHERE paused=1")?;
        Ok(query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?)
    }

    fn read_schedule(
        &self,
        limit: NonZeroUsize,
        selection: RunSelection,
        running: &HashSet<AgentId>,
    ) -> Result<Schedule, JournalError> {
        let now = SystemTime::now();
        let now_millis = current_millis(now);
        let next_timer: Option<i64> = self.connection.query_row(
            "SELECT MIN(wake_at_ms) FROM agent_runs
             WHERE wake_at_ms IS NOT NULL",
            [],
            |row| row.get(0),
        )?;
        let timers_due = next_timer.is_some_and(|deadline| deadline <= now_millis);
        // Pending timer work triggers its own rescan. Avoid a tight polling
        // loop while an overdue timer is waiting for the writer.
        let delay = match next_timer {
            Some(deadline) if deadline > now_millis => {
                Duration::from_millis((deadline - now_millis) as u64)
                    .clamp(MIN_IDLE_DELAY, MAX_IDLE_DELAY)
            }
            _ => MAX_IDLE_DELAY,
        };
        let available = limit.get().saturating_sub(running.len());
        let mut query = self.connection.prepare_cached(
            "SELECT r.run_id, r.agent_id FROM agent_runs r JOIN agent_sessions s USING(agent_id)
             WHERE r.status='runnable' AND NOT r.paused AND (NOT ?2 OR s.settings_json IS NOT NULL)
             ORDER BY r.run_id LIMIT ?1",
        )?;
        let mut rows = query.query(rusqlite::params![
            i64::try_from(limit.get()).unwrap_or(i64::MAX),
            matches!(selection, RunSelection::AdmittedOnly)
        ])?;
        let mut ready = Vec::new();
        while ready.len() < available {
            let Some(row) = rows.next()? else { break };
            if !running.contains(&row.get(1)?)
                && let Some(run) = self.ready_run(row.get(0)?, selection)?
            {
                ready.push(run);
            }
        }
        Ok(Schedule {
            ready,
            delay,
            timers_due,
        })
    }

    fn ready_run(
        &self,
        run_id: RunId,
        selection: RunSelection,
    ) -> Result<Option<ReadyRun>, JournalError> {
        let mut query = self.connection.prepare_cached(
            "SELECT r.agent_id, r.chat_id, r.run_key,
                    (SELECT event_json FROM run_events WHERE run_id=r.run_id ORDER BY sequence LIMIT 1),
                    s.settings_json, s.parent_agent_id, r.model_override
             FROM agent_runs r JOIN agent_sessions s USING(agent_id)
             WHERE r.run_id=?1 AND r.status='runnable' AND NOT r.paused
               AND (NOT ?2 OR s.settings_json IS NOT NULL)"
        )?;
        let Some((agent_id, chat_id, run_key, first, settings, parent_agent_id, model_override)) =
            query
                .query_row(
                    rusqlite::params![run_id, matches!(selection, RunSelection::AdmittedOnly)],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get::<_, String>(3)?,
                            row.get::<_, Option<String>>(4)?,
                            row.get(5)?,
                            row.get(6)?,
                        ))
                    },
                )
                .optional()?
        else {
            return Ok(None);
        };
        let crate::RunEvent::RunStarted(prompt) = serde_json::from_str(&first)? else {
            return Err(JournalError::InvalidWait(
                "scheduled run is missing its original prompt",
            ));
        };
        crate::trace_resume(run_id, "runnable_seen");
        Ok(Some(ReadyRun {
            run: ScheduledRun {
                run_id,
                agent_id,
                chat_id,
                run_key,
                parent_agent_id,
                settings: settings.as_deref().map(serde_json::from_str).transpose()?,
                model_override,
            },
            prompt,
        }))
    }
}

async fn lookup_ready(
    reader: Arc<WorkspaceReader>,
    run_id: RunId,
    selection: RunSelection,
) -> Result<DispatchRead, JournalError> {
    reader
        .control(move |store| store.ready_run(run_id, selection).map(DispatchRead::Ready))
        .await
}

async fn drive_run(
    storage: &SchedulerStorage,
    ready: ReadyRun,
    config: Option<ScheduledRunConfig<'_>>,
    record_failures: bool,
    pause: CancellationToken,
) -> (ScheduledRun, Result<Option<RunOutcome>, SchedulerError>) {
    let (run, result) = match config {
        Some(config) => resume(storage, ready, config, pause).await,
        None => {
            let error = SchedulerError::MissingAgent(ready.run.clone());
            (ready.run, Err(error))
        }
    };
    let result = match result {
        Err(error @ (SchedulerError::MissingAgent(_) | SchedulerError::Resume { .. }))
            if record_failures =>
        {
            record_run_failure(storage, error).await.map(|()| None)
        }
        result => result,
    };
    (run, result)
}

async fn record_run_failure(
    storage: &SchedulerStorage,
    error: SchedulerError,
) -> Result<(), SchedulerError> {
    let (run, message) = match error {
        SchedulerError::Resume { run, source }
            if !matches!(
                source.as_ref(),
                RunError::Journal(JournalError::Database(_))
            ) =>
        {
            (run, source.to_string())
        }
        SchedulerError::MissingAgent(run) => {
            let message = format!("no agent configuration for run {}", run.run_key);
            (run, message)
        }
        error => return Err(error),
    };
    tracing::warn!(
        agent_id = %run.agent_id,
        run_id = %run.run_id,
        chat_id = %run.chat_id,
        run_key = run.run_key.as_str(),
        "run execution failed"
    );
    let execution = storage.execution.clone();
    storage
        .writer
        .submit(move |store| {
            let _execution = execution;
            if let Some(mut journal) = store.open_scheduled_journal(&run)? {
                journal.record_idle_failure(message)?;
            }
            Ok(())
        })
        .await
}

async fn resume(
    storage: &SchedulerStorage,
    ready: ReadyRun,
    mut config: ScheduledRunConfig<'_>,
    pause: CancellationToken,
) -> (ScheduledRun, Result<Option<RunOutcome>, SchedulerError>) {
    let ReadyRun { run, prompt } = ready;
    let result = async {
        crate::trace_resume(run.run_id, "driver_started");
        let identity = run.clone();
        let target = storage
            .reader
            .submit(move |store| {
                Ok::<_, SchedulerError>(
                    store
                        .open_scheduled_journal(&identity)?
                        .map(|journal| journal.target),
                )
            })
            .await?;
        let Some(target) = target else {
            return Ok(None);
        };
        let mut journal = DriverJournal::scheduled(
            target,
            &storage.reader,
            &storage.writer,
            &storage.execution,
            pause,
        );
        crate::trace_resume(run.run_id, "journal_opened");
        let outcome = journal
            .run(
                prompt,
                config.provider,
                config.skills,
                config.options,
                |sequence, update| {
                    if let Some(observe) = &mut config.on_model_update {
                        observe(sequence, update);
                    }
                },
            )
            .await;
        crate::trace_resume(run.run_id, "driver_finished");
        match outcome {
            Ok(outcome) => Ok(Some(outcome)),
            Err(
                RunError::Stopped
                | RunError::Journal(JournalError::Paused | JournalError::RunEnded { .. }),
            ) => Ok(None),
            Err(RunError::Journal(
                error @ (JournalError::WriterStopped | JournalError::ReaderStopped),
            )) => Err(error.into()),
            // An already-dispatched tool can fail after a new message retired its run.
            Err(_) if journal.read(|journal| journal.ended()).await? => Ok(None),
            Err(source) => Err(SchedulerError::Resume {
                run: run.clone(),
                source: Box::new(source),
            }),
        }
    }
    .await;
    (run, result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ModelRequest, ModelResponse, PendingWait, ProviderError, RunEvent, WaitOn, WakeEvent,
    };
    use async_trait::async_trait;
    use serde_json::json;
    use std::sync::mpsc;
    use tokio::sync::Notify;

    #[derive(Default)]
    struct GatedModel {
        started: Notify,
        release: Notify,
        returned: Notify,
        dropped: Notify,
    }

    #[async_trait]
    impl Provider for GatedModel {
        async fn complete_response(
            &self,
            _: ModelRequest<'_>,
        ) -> Result<ModelResponse, ProviderError> {
            struct OnDrop<'a>(&'a Notify);
            impl Drop for OnDrop<'_> {
                fn drop(&mut self) {
                    self.0.notify_one();
                }
            }
            let _on_drop = OnDrop(&self.dropped);
            self.started.notify_one();
            self.release.notified().await;
            self.returned.notify_one();
            Ok(ModelResponse::Final("done".into()))
        }
    }

    #[test]
    fn readiness_before_driver_exit_is_rechecked_once_for_the_same_agent() {
        let agent = AgentId::from(1);
        let first = RunId::from(1);
        // A wake of this run and admission of a subsequent turn have the same race with exit.
        for ready in [first, RunId::from(2)] {
            let mut active = ActiveRuns::default();
            let pause = CancellationToken::new();
            active.started(agent, first, pause.clone());
            assert!(active.defer_if_running(agent, ready));
            assert!(active.defer_if_running(agent, ready));
            assert!(active.recheck.is_empty());
            active.pause(agent, RunId::from(2));
            assert!(!pause.is_cancelled());
            active.finished(agent);
            assert_eq!(active.recheck.pop_front(), Some(ready));
            assert!(active.recheck.is_empty());
            assert!(!active.defer_if_running(agent, ready));
        }
    }

    #[tokio::test]
    async fn a_replacement_turn_waits_for_the_same_agents_driver() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(dir.path()).unwrap();
        let chat = ChatId::new_v4();
        let settings =
            serde_json::from_value(json!({"model":"test","max_model_turns":2,"token_budget":100}))
                .unwrap();
        let (agent, first) = store
            .queue_chat_turn(chat, "first", "one", &settings, None)
            .unwrap();
        let models = [GatedModel::default(), GatedModel::default()];
        let stop = CancellationToken::new();
        let scheduler = WorkspaceStore::open_read_only(dir.path())
            .unwrap()
            .run_admitted_agents(
                NonZeroUsize::new(2).unwrap(),
                &stop,
                |run| {
                    assert_eq!(run.agent_id, agent);
                    Some(ScheduledRunConfig::new(
                        &models[usize::from(run.run_id != first)],
                        &[],
                        RunOptions::new(2),
                    ))
                },
                |run, _| {
                    assert_ne!(run.run_id, first);
                    stop.cancel();
                },
            );
        let replace = async {
            models[0].started.notified().await;
            assert!(matches!(
                store.queue_chat_turn(chat, "second", "two", &settings, None),
                Err(crate::QueueRunError::Busy)
            ));
            store.set_chat_turn_paused(chat, first, true).unwrap();
            let (next_agent, second) = store
                .queue_chat_turn_with_options(
                    chat,
                    "second",
                    "two",
                    &settings,
                    None,
                    crate::ChatTurnOptions {
                        replace_paused: Some(first),
                        ..Default::default()
                    },
                )
                .unwrap();
            assert_eq!(next_agent, agent);
            assert_ne!(second, first);
            models[0].release.notify_one();
            models[1].started.notified().await;
            assert!(models[0].dropped.notified().now_or_never().is_some());
            models[1].release.notify_one();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(scheduler, replace)
        })
        .await
        .unwrap();
        result.unwrap();
        let runs = store.chat_runs(chat).unwrap();
        assert_eq!(runs[0]["status"], "stopped");
        assert_eq!(runs[1]["status"], "completed");
    }

    #[tokio::test]
    async fn a_full_scheduler_interrupts_only_the_paused_model_and_can_resume_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut controls = WorkspaceStore::open(dir.path()).unwrap();
        let chats = [ChatId::from_u128(1), ChatId::from_u128(2)];
        let settings = serde_json::from_value(json!({
            "model": "test", "max_model_turns": 2, "token_budget": 100
        }))
        .unwrap();
        let runs = chats.map(|chat| {
            controls
                .queue_chat_turn(chat, "turn", "run", &settings, None)
                .unwrap()
                .1
        });
        let models = [GatedModel::default(), GatedModel::default()];
        let stop = CancellationToken::new();
        let mut completed = Vec::new();
        let scheduler = WorkspaceStore::open_read_only(dir.path())
            .unwrap()
            .run_scheduler(
                NonZeroUsize::new(2).unwrap(),
                &stop,
                |run| {
                    ScheduledRunConfig::new(
                        &models[usize::from(run.chat_id == chats[1])],
                        &[],
                        RunOptions::new(2),
                    )
                },
                |run, _| {
                    completed.push(run.run_id);
                    if completed.len() == 2 {
                        stop.cancel();
                    }
                },
            );
        let exercise = async {
            for model in &models {
                model.started.notified().await;
            }
            // Change SQLite directly to exercise the fallback for another process.
            controls
                .connection
                .execute("UPDATE agent_runs SET paused=1 WHERE run_id=?1", [runs[0]])
                .unwrap();
            models[0].dropped.notified().await;
            assert!(models[1].dropped.notified().now_or_never().is_none());
            assert!(
                controls
                    .set_chat_turn_paused(chats[0], runs[0], false)
                    .unwrap()
            );
            models[0].started.notified().await;
            for model in &models {
                model.release.notify_one();
            }
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(scheduler, exercise)
        })
        .await
        .expect("paused model should release its slot and restart");
        result.unwrap();
        completed.sort();
        assert_eq!(completed, runs);
        for run in runs {
            let page = controls
                .run_event_page(run, 0, NonZeroUsize::new(16).unwrap())
                .unwrap()
                .unwrap();
            assert!(page.complete);
            assert_eq!(
                page.entries
                    .iter()
                    .filter(|entry| matches!(entry.event, RunEvent::ModelCallRequested))
                    .count(),
                1
            );
        }
    }

    #[tokio::test]
    async fn another_agent_advances_while_a_journal_commit_waits_for_sqlite() {
        let dir = tempfile::tempdir().unwrap();
        let mut locker = WorkspaceStore::open(dir.path()).unwrap();
        let scheduler = WorkspaceStore::open(dir.path()).unwrap();
        let results = WorkspaceStore::open(dir.path()).unwrap();
        let chats = [ChatId::from_u128(1), ChatId::from_u128(2)];
        let runs = chats.map(|chat| {
            let mut journal = locker.open_journal(chat, "turn").unwrap();
            journal
                .append(0, &[RunEvent::RunStarted("run".into())])
                .unwrap();
            journal.target.run_id
        });
        let first = GatedModel::default();
        let second = GatedModel::default();
        let stop = CancellationToken::new();
        let mut finished = 0;
        let scheduler = scheduler.run_scheduler(
            NonZeroUsize::new(2).unwrap(),
            &stop,
            |run| {
                let provider = if run.chat_id == chats[0] {
                    &first
                } else {
                    &second
                };
                ScheduledRunConfig::new(provider, &[], RunOptions::new(1))
            },
            |_, outcome| {
                assert!(matches!(outcome, RunOutcome::Finished(_)));
                finished += 1;
                if finished == 2 {
                    stop.cancel();
                }
            },
        );
        let exercise = async {
            first.started.notified().await;
            second.started.notified().await;
            let blocking_write = locker
                .connection
                .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                .unwrap();
            first.release.notify_one();
            first.returned.notified().await;
            second.release.notify_one();
            second.returned.notified().await;
            for run in runs {
                let page = results
                    .run_event_page(run, 0, NonZeroUsize::new(8).unwrap())
                    .unwrap()
                    .unwrap();
                assert!(matches!(
                    page.entries.last().unwrap().event,
                    RunEvent::ModelCallRequested
                ));
            }
            blocking_write.rollback().unwrap();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(scheduler, exercise)
        })
        .await
        .expect("both agents should continue while the database writer is held");
        result.unwrap();
        assert_eq!(finished, 2);
    }

    #[tokio::test]
    async fn an_overdue_timer_uses_the_writer_without_blocking_model_progress() {
        let dir = tempfile::tempdir().unwrap();
        let mut seed = WorkspaceStore::open(dir.path()).unwrap();
        let mut timer = seed.open_journal(ChatId::from_u128(1), "timer").unwrap();
        timer
            .append(
                0,
                &[
                    RunEvent::RunStarted("timer".into()),
                    RunEvent::WaitStarted(PendingWait {
                        id: "overdue".into(),
                        on: WaitOn::Timer {
                            wake_at: SystemTime::UNIX_EPOCH,
                        },
                    }),
                ],
            )
            .unwrap();
        let timer_id = timer.target.run_id;
        seed.open_journal(ChatId::from_u128(2), "model")
            .unwrap()
            .append(
                0,
                &[
                    RunEvent::RunStarted("ready".into()),
                    RunEvent::ModelCallRequested,
                ],
            )
            .unwrap();
        drop(seed);

        let writer = WorkspaceWriter::open(dir.path()).unwrap();
        let reader = WorkspaceStore::open_read_only(dir.path()).unwrap();
        let scheduler = WorkspaceStore::open_read_only(dir.path()).unwrap();
        let model = GatedModel::default();
        let stop = CancellationToken::new();
        let (release, gate) = mpsc::channel();
        let blocked = writer.submit(move |_| {
            gate.recv().unwrap();
            Ok::<_, JournalError>(())
        });
        let scheduler = scheduler.run_scheduler(
            NonZeroUsize::new(2).unwrap(),
            &stop,
            |_| ScheduledRunConfig::new(&model, &[], RunOptions::new(1)),
            |_, _| panic!("the scheduler should be cancelled before a run finishes"),
        );
        let events = || {
            reader
                .run_event_page(timer_id, 2, NonZeroUsize::MIN)
                .unwrap()
                .unwrap()
                .entries
        };
        let exercise = async {
            model.started.notified().await;
            model.release.notify_one();
            model.returned.notified().await;
            assert!(events().is_empty());
            stop.cancel();
            release.send(()).unwrap();
        };
        let (gate, result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(biased; blocked, scheduler, exercise)
        })
        .await
        .unwrap();
        gate.unwrap();
        result.unwrap();
        assert!(
            matches!(&events()[0].event, RunEvent::Woken { wait_id, .. } if wait_id == "overdue")
        );
    }

    #[test]
    fn committed_result_notifies_both_schedulers_of_the_exact_run() {
        let dir = tempfile::tempdir().unwrap();
        let scheduler = WorkspaceStore::open(dir.path()).unwrap();
        let mut writer = WorkspaceStore::open(dir.path().join(".")).unwrap();
        let other = WorkspaceStore::open(dir.path().join("other")).unwrap();
        let mut journal = writer.open_journal(ChatId::from_u128(1), "run").unwrap();
        let run_id = journal.target.run_id;
        journal
            .append(
                0,
                &[
                    RunEvent::RunStarted("wait".into()),
                    RunEvent::WaitStarted(PendingWait {
                        id: "result".into(),
                        on: WaitOn::Webhook,
                    }),
                ],
            )
            .unwrap();

        let mut first = scheduler.signals.ready.subscribe();
        let mut second = writer.signals.ready.subscribe();
        let mut unrelated = other.signals.ready.subscribe();
        assert!(
            scheduler
                .ready_run(run_id, RunSelection::AllRunnable)
                .unwrap()
                .is_none()
        );
        let event = WakeEvent::Webhook(json!(42));
        assert!(writer.resolve_wait("result", event.clone()).unwrap());
        assert_eq!(first.try_recv().unwrap(), run_id);
        assert_eq!(second.try_recv().unwrap(), run_id);
        assert!(unrelated.try_recv().is_err());
        assert!(
            scheduler
                .ready_run(run_id, RunSelection::AllRunnable)
                .unwrap()
                .is_some()
        );

        assert!(!writer.resolve_wait("result", event).unwrap());
        assert!(first.try_recv().is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_spawned_agent_finishes_while_the_dispatcher_is_busy() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = WorkspaceStore::open(dir.path()).unwrap();
        let first_chat = ChatId::from_u128(1);
        let second_chat = ChatId::from_u128(2);
        let settings = crate::AgentSettings {
            model: "test".into(),
            instructions: String::new(),
            max_model_turns: NonZeroUsize::MIN,
            token_budget: 1_000,
            context_byte_budget: None,
            catalog: Default::default(),
            tool_grants: Default::default(),
        };
        let (_, first_run) = store
            .queue_chat_turn(first_chat, "first", "finish first", &settings, None)
            .unwrap();
        let dispatcher = WorkspaceStore::open_read_only(dir.path()).unwrap();
        let reader = WorkspaceStore::open_read_only(dir.path()).unwrap();
        let model = Arc::new(GatedModel::default());
        let provider = model.clone();
        let stop = CancellationToken::new();
        let cancel = stop.clone();
        let (release_lookup, hold_lookup) = mpsc::channel();
        let lookup_started = Arc::new(tokio::sync::Notify::new());
        let lookup_signal = lookup_started.clone();
        // std's Receiver is Send but not Sync. The mutable closure owns it
        // exclusively on the dispatcher's task.
        let task = tokio::spawn(async move {
            dispatcher
                .run_admitted_agent_tasks(
                    NonZeroUsize::new(2).unwrap(),
                    &cancel,
                    move |run| {
                        if run.chat_id == second_chat {
                            lookup_signal.notify_one();
                            hold_lookup.recv_timeout(Duration::from_secs(5)).unwrap();
                        }
                        Some(ScheduledTaskConfig::new(
                            provider.clone(),
                            Arc::default(),
                            RunOptions::new(1),
                        ))
                    },
                    |_, _| {},
                )
                .await
        });
        tokio::time::timeout(Duration::from_secs(4), async {
            model.started.notified().await;
            store
                .queue_chat_turn(second_chat, "second", "hold lookup", &settings, None)
                .unwrap();
            lookup_started.notified().await;
            model.release.notify_one();
            loop {
                if reader
                    .run_event_page(first_run, 0, NonZeroUsize::MAX)
                    .unwrap()
                    .unwrap()
                    .complete
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the first run should finish before the second run's lookup returns");
        stop.cancel();
        release_lookup.send(()).unwrap();
        task.await.unwrap().unwrap();
    }
}
