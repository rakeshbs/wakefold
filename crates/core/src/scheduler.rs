//! Resume durable runs when their saved waits resolve.

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::pin::pin;
use std::time::{Duration, SystemTime};

use futures_timer::Delay;
use futures_util::future::{Either, FutureExt, select};
use futures_util::stream::{FuturesUnordered, StreamExt};
use thiserror::Error;

use crate::journal::{DriverJournal, PAUSE_INTERVAL, WorkspaceReader, WorkspaceWriter};
use crate::wait::current_millis;
use crate::{
    AgentId, CancellationToken, ChatId, JournalError, ModelUpdate, Provider, RunError, RunId,
    RunOptions, RunOutcome, Skill, WorkspaceError, WorkspaceStore,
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
    ///
    /// # Errors
    ///
    /// A storage or driver failure stops the scheduler. Ready runs stay in the
    /// database until they finish or suspend again.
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
    /// Returns [`SchedulerError::MissingAgent`] for an unknown run configuration.
    pub async fn run_scheduler_with_agent_lookup<'a>(
        self,
        max_concurrent: NonZeroUsize,
        cancellation: &CancellationToken,
        configure: impl FnMut(&ScheduledRun) -> Option<ScheduledRunConfig<'a>>,
        on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
    ) -> Result<(), SchedulerError> {
        self.drive_scheduler(
            false,
            max_concurrent,
            cancellation,
            configure,
            on_outcome,
            Some(Err),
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
        configure: impl FnMut(&ScheduledRun) -> Option<ScheduledRunConfig<'a>>,
        on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
    ) -> Result<(), SchedulerError> {
        self.run_admitted_agents_with_failure_handler(
            max_concurrent,
            cancellation,
            configure,
            on_outcome,
            Err,
        )
        .await
    }

    /// Drive admitted agents and let the host handle individual run failures.
    ///
    /// `on_failure` receives [`SchedulerError::MissingAgent`] and [`SchedulerError::Resume`].
    /// A handler that continues should resolve the failed run before returning
    /// so it is no longer selected by the scheduler.
    ///
    /// # Errors
    /// Returns a scheduler infrastructure error or an error from `on_failure`.
    pub async fn run_admitted_agents_with_failure_handler<'a>(
        self,
        max_concurrent: NonZeroUsize,
        cancellation: &CancellationToken,
        configure: impl FnMut(&ScheduledRun) -> Option<ScheduledRunConfig<'a>>,
        on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
        on_failure: impl FnMut(SchedulerError) -> Result<(), SchedulerError>,
    ) -> Result<(), SchedulerError> {
        self.drive_scheduler(
            true,
            max_concurrent,
            cancellation,
            configure,
            on_outcome,
            Some(on_failure),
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
        configure: impl FnMut(&ScheduledRun) -> Option<ScheduledRunConfig<'a>>,
        on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
    ) -> Result<(), SchedulerError> {
        self.drive_scheduler(
            true,
            max_concurrent,
            cancellation,
            configure,
            on_outcome,
            None::<fn(SchedulerError) -> Result<(), SchedulerError>>,
        )
        .await
    }

    async fn drive_scheduler<'a>(
        self,
        admitted_only: bool,
        max_concurrent: NonZeroUsize,
        cancellation: &CancellationToken,
        mut configure: impl FnMut(&ScheduledRun) -> Option<ScheduledRunConfig<'a>>,
        mut on_outcome: impl FnMut(&ScheduledRun, &RunOutcome),
        mut on_failure: Option<impl FnMut(SchedulerError) -> Result<(), SchedulerError>>,
    ) -> Result<(), SchedulerError> {
        let signals = self.signals.clone();
        let writer = WorkspaceWriter::open(&self.state)?;
        let record_failures = on_failure.is_none();
        let reader = WorkspaceReader::start(self)?;
        let mut pause_tick = Delay::new(PAUSE_INTERVAL);
        let mut running = FuturesUnordered::new();
        let mut timer_pending = false;
        let mut active = HashMap::new();
        let mut delay = MIN_IDLE_DELAY;
        while !cancellation.is_cancelled() {
            // notify_waiters reaches this future from construction. A commit racing
            // the schedule read is either visible to the query or triggers a rescan.
            let notified = signals.ready.notified();
            let pause_requested = signals.pause.notified();
            if active.len() < max_concurrent.get() {
                let response =
                    reader.control(move |store| store.read_schedule(max_concurrent, admitted_only));
                let Either::Left((schedule, _)) =
                    select(pin!(response), pin!(cancellation.cancelled())).await
                else {
                    break;
                };
                let schedule = schedule?;
                delay = schedule.delay;
                // A due timer competes for the same writer as runs, but consumes
                // no agent slot. Keep polling drivers while its commit is pending.
                if schedule.timers_due && !timer_pending {
                    timer_pending = true;
                    let wake = writer.submit(move |store| {
                        store.wake_due_timers(SystemTime::now(), max_concurrent)
                    });
                    running.push(Either::Left(wake.map(|count| count.map(|_| None))));
                }
                for ready in schedule.ready {
                    if active.contains_key(&ready.run.agent_id) {
                        continue;
                    }
                    let config = configure(&ready.run);
                    if config.is_none()
                        && let Some(on_failure) = &mut on_failure
                    {
                        on_failure(SchedulerError::MissingAgent(ready.run))?;
                        continue;
                    }
                    let pause = CancellationToken::new();
                    active.insert(ready.run.agent_id, (ready.run.run_id, pause.clone()));
                    crate::trace_resume(ready.run.run_id, "driver_queued");
                    let driver = drive_run(&reader, &writer, ready, config, record_failures, pause);
                    running.push(Either::Right(driver.map(|result| Ok(Some(result)))));
                    if active.len() == max_concurrent.get() {
                        break;
                    }
                }
            }
            let full = active.len() == max_concurrent.get();
            let next = async {
                if full {
                    return running.next().await;
                }
                let notified = pin!(notified);
                let rescan = select(notified, Delay::new(delay));
                if running.is_empty() {
                    rescan.await;
                    return None;
                }
                match select(running.next(), rescan).await {
                    Either::Left((result, _)) => result,
                    Either::Right(_) => None,
                }
            };
            let next = pin!(next);
            let pause_requested = pin!(pause_requested);
            let watch = select(&mut pause_tick, pause_requested);
            let Either::Left((completed, _)) =
                select(select(watch, next), pin!(cancellation.cancelled())).await
            else {
                break;
            };
            let completed = match completed {
                Either::Right((completed, _)) => completed,
                Either::Left(_) => {
                    // One workspace query replaces a poll per in-flight model. This also
                    // observes updates from other processes when all slots are occupied.
                    if !active.is_empty() {
                        let paused = reader.control(|store| store.paused_runs()).await?;
                        for (agent, run) in paused {
                            if let Some((current, token)) = active.get(&agent)
                                && *current == run
                            {
                                token.cancel();
                            }
                        }
                    }
                    pause_tick.reset(PAUSE_INTERVAL);
                    continue;
                }
            };
            if let Some(completed) = completed {
                let Some((run, result)) = completed? else {
                    timer_pending = false;
                    continue;
                };
                active.remove(&run.agent_id);
                match (result, &mut on_failure) {
                    (Ok(Some(outcome)), _) => on_outcome(&run, &outcome),
                    (Ok(None), _) => {}
                    (Err(error @ SchedulerError::Resume { .. }), Some(on_failure)) => {
                        on_failure(error)?;
                    }
                    (Err(error), _) => return Err(error),
                }
            }
        }
        // Complete any transactions already submitted by drivers dropped on shutdown.
        drop(running);
        writer.submit(|_| Ok::<_, JournalError>(())).await?;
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
        admitted_only: bool,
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
        let mut query = self.connection.prepare_cached(
            "SELECT r.agent_id, r.chat_id, r.run_key,
                    (SELECT event_json FROM run_events WHERE run_id=r.run_id ORDER BY sequence LIMIT 1),
                    s.settings_json, s.parent_agent_id, r.run_id, r.model_override
             FROM agent_runs r JOIN agent_sessions s USING(agent_id)
             WHERE r.status='runnable' AND NOT r.paused AND (NOT ?2 OR s.settings_json IS NOT NULL)
             ORDER BY r.run_id LIMIT ?1",
        )?;
        let limit = i64::try_from(limit.get()).unwrap_or(i64::MAX);
        let mut rows = query.query(rusqlite::params![limit, admitted_only])?;
        let mut ready = Vec::new();
        while let Some(row) = rows.next()? {
            let first: String = row.get(3)?;
            let crate::RunEvent::RunStarted(prompt) =
                crate::journal::files::decode(&self.state, &first)?
            else {
                return Err(JournalError::InvalidWait(
                    "scheduled run is missing its original prompt",
                ));
            };
            let run_id = row.get(6)?;
            ready.push(ReadyRun {
                run: ScheduledRun {
                    agent_id: row.get(0)?,
                    run_id,
                    chat_id: row.get(1)?,
                    run_key: row.get(2)?,
                    parent_agent_id: row.get(5)?,
                    model_override: row.get(7)?,
                    settings: row
                        .get::<_, Option<String>>(4)?
                        .map(|json| serde_json::from_str(&json))
                        .transpose()?,
                },
                prompt,
            });
            crate::trace_resume(run_id, "runnable_seen");
        }
        Ok(Schedule {
            ready,
            delay,
            timers_due,
        })
    }
}

async fn drive_run(
    reader: &WorkspaceReader,
    writer: &WorkspaceWriter,
    ready: ReadyRun,
    config: Option<ScheduledRunConfig<'_>>,
    record_failures: bool,
    pause: CancellationToken,
) -> (ScheduledRun, Result<Option<RunOutcome>, SchedulerError>) {
    let (run, result) = match config {
        Some(config) => resume(reader, writer, ready, config, pause).await,
        None => {
            let error = SchedulerError::MissingAgent(ready.run.clone());
            (ready.run, Err(error))
        }
    };
    let result = match result {
        Err(error @ (SchedulerError::MissingAgent(_) | SchedulerError::Resume { .. }))
            if record_failures =>
        {
            record_run_failure(writer, error).await.map(|()| None)
        }
        result => result,
    };
    (run, result)
}

async fn record_run_failure(
    writer: &WorkspaceWriter,
    error: SchedulerError,
) -> Result<(), SchedulerError> {
    let (run, message) = match error {
        SchedulerError::Resume { run, source }
            if !matches!(
                source.as_ref(),
                RunError::Journal(
                    JournalError::Database(_)
                        | JournalError::PayloadIo(_)
                        | JournalError::InvalidPayload
                )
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
    writer
        .submit(move |store| {
            if let Some(mut journal) =
                WorkspaceStore::open_scheduled_journal(&mut store.connection, &store.state, &run)?
            {
                journal.record_failure(message)?;
            }
            Ok(())
        })
        .await
}

async fn resume(
    reader: &WorkspaceReader,
    writer: &WorkspaceWriter,
    ready: ReadyRun,
    mut config: ScheduledRunConfig<'_>,
    pause: CancellationToken,
) -> (ScheduledRun, Result<Option<RunOutcome>, SchedulerError>) {
    let ReadyRun { run, prompt } = ready;
    let result = async {
        crate::trace_resume(run.run_id, "driver_started");
        let identity = run.clone();
        let target = reader
            .submit(move |store| {
                Ok::<_, SchedulerError>(
                    WorkspaceStore::open_scheduled_journal(
                        &mut store.connection,
                        &store.state,
                        &identity,
                    )?
                    .map(|journal| journal.target),
                )
            })
            .await?;
        let Some(target) = target else {
            return Ok(None);
        };
        let mut journal = match DriverJournal::scheduled(target, reader, writer, pause) {
            Ok(journal) => journal,
            Err(JournalError::AlreadyRunning { .. }) => {
                // A previous driver may still hold the lock after committing a wait.
                Delay::new(MAX_IDLE_DELAY).await;
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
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
    }

    #[async_trait]
    impl Provider for GatedModel {
        async fn complete_response(
            &self,
            _: ModelRequest<'_>,
        ) -> Result<ModelResponse, ProviderError> {
            self.started.notify_one();
            self.release.notified().await;
            self.returned.notify_one();
            Ok(ModelResponse::Final("done".into()))
        }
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
            loop {
                let journal = controls.open_journal(chats[0], "turn").unwrap();
                match journal.target.lock_driver() {
                    Ok(_) => break,
                    Err(JournalError::AlreadyRunning { .. }) => {
                        tokio::time::sleep(Duration::from_millis(10)).await
                    }
                    Err(error) => panic!("driver lock: {error}"),
                }
            }
            assert!(matches!(
                controls
                    .open_journal(chats[1], "turn")
                    .unwrap()
                    .target
                    .lock_driver(),
                Err(JournalError::AlreadyRunning { .. })
            ));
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
    fn committed_result_wakes_sleepers_and_survives_the_read_to_sleep_race() {
        let dir = tempfile::tempdir().unwrap();
        let scheduler = WorkspaceStore::open(dir.path()).unwrap();
        let mut writer = WorkspaceStore::open(dir.path().join(".")).unwrap();
        let other = WorkspaceStore::open(dir.path().join("other")).unwrap();
        let mut journal = writer.open_journal(ChatId::from_u128(1), "run").unwrap();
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

        let signals = scheduler.signals.clone();
        let signal = &signals.ready;
        let mut sleeping = pin!(signal.notified());
        assert!(sleeping.as_mut().now_or_never().is_none());
        let between_read_and_sleep = signal.notified();
        let unrelated = other.signals.ready.notified();
        assert!(
            scheduler
                .read_schedule(NonZeroUsize::MIN, false)
                .unwrap()
                .ready
                .is_empty()
        );

        let event = WakeEvent::Webhook(json!(42));
        assert!(writer.resolve_wait("result", event.clone()).unwrap());
        assert!(sleeping.now_or_never().is_some());
        assert!(between_read_and_sleep.now_or_never().is_some());
        assert!(unrelated.now_or_never().is_none());
        assert_eq!(
            scheduler
                .read_schedule(NonZeroUsize::MIN, false)
                .unwrap()
                .ready
                .len(),
            1
        );

        let duplicate = signal.notified();
        assert!(!writer.resolve_wait("result", event).unwrap());
        assert!(duplicate.now_or_never().is_none());
    }
}
