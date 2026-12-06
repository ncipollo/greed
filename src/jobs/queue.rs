use super::progress::{PhaseRecorder, PhaseSlot};
use super::status::{JobId, JobOutput, JobStatus};
use crate::error::GreedError;
use crate::progress::Progress;
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::time::Instant;

/// How long a finished job's result stays available.
pub const DEFAULT_RESULT_TTL: Duration = Duration::from_secs(24 * 60 * 60);

pub type JobFuture = Pin<Box<dyn Future<Output = Result<JobOutput, GreedError>> + Send>>;

/// A unit of work. It receives a [`Progress`] whose phases show up in the job's status.
pub type Job = Box<dyn FnOnce(Progress) -> JobFuture + Send>;

enum State {
    Pending,
    Running,
    Complete(JobOutput),
    Failed(String),
}

struct Entry {
    state: State,
    phase: PhaseSlot,
    finished_at: Option<Instant>,
}

struct Queued {
    id: JobId,
    job: Job,
    /// Set for steps enqueued together: when one fails, the rest never run.
    chain: Option<u64>,
}

struct Inner {
    pending: VecDeque<Queued>,
    entries: HashMap<JobId, Entry>,
    worker_running: bool,
    next_chain: u64,
    ttl: Duration,
}

impl Inner {
    fn purge_expired(&mut self) {
        let ttl = self.ttl;
        self.entries
            .retain(|_, entry| entry.finished_at.is_none_or(|at| at.elapsed() < ttl));
    }

    fn push(&mut self, job: Job, chain: Option<u64>) -> JobId {
        let id = JobId::new();
        self.entries.insert(
            id,
            Entry {
                state: State::Pending,
                phase: PhaseSlot::default(),
                finished_at: None,
            },
        );
        self.pending.push_back(Queued { id, job, chain });
        id
    }

    fn finish(&mut self, id: JobId, state: State) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.state = state;
            entry.finished_at = Some(Instant::now());
        }
    }

    /// Drops every waiting step of `chain`, marking each as skipped because `failed` failed.
    fn skip_chain(&mut self, chain: u64, failed: JobId) {
        let (skipped, kept): (VecDeque<_>, VecDeque<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|queued| queued.chain == Some(chain));
        self.pending = kept;
        for queued in skipped {
            self.finish(
                queued.id,
                State::Failed(format!("skipped: job {failed} failed")),
            );
        }
    }
}

/// Runs jobs one at a time, in the order they were enqueued, and remembers how each one went.
///
/// Cloning gives another handle to the same queue. The worker starts on the first enqueue and
/// exits when the queue drains, so creating a queue needs no async runtime; enqueueing does.
#[derive(Clone)]
pub struct JobQueue {
    inner: Arc<Mutex<Inner>>,
}

impl Default for JobQueue {
    fn default() -> Self {
        Self::with_ttl(DEFAULT_RESULT_TTL)
    }
}

impl JobQueue {
    /// A queue that keeps finished results for `ttl`.
    pub fn with_ttl(ttl: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                pending: VecDeque::new(),
                entries: HashMap::new(),
                worker_running: false,
                next_chain: 0,
                ttl,
            })),
        }
    }

    /// Queues one job and returns its id.
    pub fn enqueue(&self, job: Job) -> JobId {
        let mut inner = self.lock();
        inner.purge_expired();
        let id = inner.push(job, None);
        self.ensure_worker(&mut inner);
        id
    }

    /// Queues `jobs` as one unit: they run back to back with nothing in between, and if one
    /// fails the rest are skipped. Each step gets its own id, returned in order.
    pub fn enqueue_chain(&self, jobs: Vec<Job>) -> Vec<JobId> {
        let mut inner = self.lock();
        inner.purge_expired();
        let chain = inner.next_chain;
        inner.next_chain += 1;
        let ids = jobs
            .into_iter()
            .map(|job| inner.push(job, Some(chain)))
            .collect();
        self.ensure_worker(&mut inner);
        ids
    }

    /// The job's current status, or `None` if it is unknown or its result has expired.
    pub fn status(&self, id: JobId) -> Option<JobStatus> {
        let mut inner = self.lock();
        inner.purge_expired();
        let entry = inner.entries.get(&id)?;
        Some(match &entry.state {
            State::Pending => JobStatus::Pending {
                position: inner.pending.iter().position(|q| q.id == id)? + 1,
            },
            State::Running => JobStatus::Running {
                phase: entry.phase.lock().unwrap().clone(),
            },
            State::Complete(result) => JobStatus::Complete {
                result: result.clone(),
            },
            State::Failed(message) => JobStatus::Failed {
                message: message.clone(),
            },
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A poisoned lock only means a holder panicked; the bookkeeping is still consistent.
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn ensure_worker(&self, inner: &mut Inner) {
        if inner.worker_running {
            return;
        }
        inner.worker_running = true;
        let queue = self.clone();
        tokio::spawn(async move { queue.work().await });
    }

    async fn work(self) {
        loop {
            let (queued, phase) = {
                let mut inner = self.lock();
                let Some(queued) = inner.pending.pop_front() else {
                    inner.worker_running = false;
                    return;
                };
                let entry = inner.entries.get_mut(&queued.id).expect("queued job");
                entry.state = State::Running;
                (queued, entry.phase.clone())
            };
            let progress = Progress::new(Arc::new(PhaseRecorder(phase)), false);
            let Queued { id, job, chain } = queued;
            // Its own task, so a panicking job fails instead of taking the worker down.
            let outcome = tokio::spawn(async move { job(progress).await }).await;
            let state = match outcome {
                Ok(Ok(output)) => State::Complete(output),
                Ok(Err(error)) => State::Failed(error.to_string()),
                Err(_) => State::Failed("the job panicked".to_string()),
            };
            let failed = matches!(state, State::Failed(_));
            let mut inner = self.lock();
            inner.finish(id, state);
            if let (true, Some(chain)) = (failed, chain) {
                inner.skip_chain(chain, id);
            }
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use crate::backtest::{BacktestResult, TradingCosts};
    use crate::progress::Phase;
    use chrono::{TimeZone, Utc};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::oneshot;

    fn output() -> JobOutput {
        let start = Utc.with_ymd_and_hms(2026, 1, 5, 0, 0, 0).unwrap();
        JobOutput::Backtest(BacktestResult::new(
            start..start,
            100.0,
            110.0,
            1,
            0,
            TradingCosts::default(),
        ))
    }

    fn ok_job() -> Job {
        Box::new(|_| Box::pin(async { Ok(output()) }))
    }

    fn failing_job(message: &'static str) -> Job {
        Box::new(move |_| Box::pin(async move { Err(GreedError::new(message)) }))
    }

    /// Finishes only once the returned sender is used or dropped.
    fn gated_job() -> (Job, oneshot::Sender<()>) {
        let (open, wait) = oneshot::channel::<()>();
        let job: Job = Box::new(move |_| {
            Box::pin(async move {
                wait.await.ok();
                Ok(output())
            })
        });
        (job, open)
    }

    async fn settle() {
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn jobs_run_one_at_a_time_in_order() {
        let queue = JobQueue::default();
        let running = Arc::new(AtomicUsize::new(0));
        let order = Arc::new(Mutex::new(Vec::new()));
        let ids: Vec<JobId> = (0..4)
            .map(|n| {
                let running = running.clone();
                let order = order.clone();
                queue.enqueue(Box::new(move |_| {
                    Box::pin(async move {
                        assert_eq!(running.fetch_add(1, Ordering::SeqCst), 0, "overlap");
                        tokio::task::yield_now().await;
                        order.lock().unwrap().push(n);
                        running.fetch_sub(1, Ordering::SeqCst);
                        Ok(output())
                    })
                }))
            })
            .collect();

        settle().await;

        assert_eq!(*order.lock().unwrap(), vec![0, 1, 2, 3]);
        for id in ids {
            assert!(matches!(queue.status(id), Some(JobStatus::Complete { .. })));
        }
    }

    #[tokio::test]
    async fn pending_positions_count_down_as_jobs_finish() {
        let queue = JobQueue::default();
        let (first, open_first) = gated_job();
        let (second, open_second) = gated_job();
        let (third, open_third) = gated_job();
        let ids = [
            queue.enqueue(first),
            queue.enqueue(second),
            queue.enqueue(third),
        ];
        settle().await;

        assert_eq!(
            queue.status(ids[0]),
            Some(JobStatus::Running { phase: None })
        );
        assert_eq!(
            queue.status(ids[1]),
            Some(JobStatus::Pending { position: 1 })
        );
        assert_eq!(
            queue.status(ids[2]),
            Some(JobStatus::Pending { position: 2 })
        );

        open_first.send(()).unwrap();
        settle().await;
        assert!(matches!(
            queue.status(ids[0]),
            Some(JobStatus::Complete { .. })
        ));
        assert_eq!(
            queue.status(ids[1]),
            Some(JobStatus::Running { phase: None })
        );
        assert_eq!(
            queue.status(ids[2]),
            Some(JobStatus::Pending { position: 1 })
        );

        open_second.send(()).unwrap();
        open_third.send(()).unwrap();
        settle().await;
        assert!(matches!(
            queue.status(ids[2]),
            Some(JobStatus::Complete { .. })
        ));
    }

    #[tokio::test]
    async fn a_finished_job_keeps_its_output_or_its_error() {
        let queue = JobQueue::default();
        let good = queue.enqueue(ok_job());
        let bad = queue.enqueue(failing_job("no data"));
        settle().await;

        assert_eq!(
            queue.status(good),
            Some(JobStatus::Complete { result: output() })
        );
        let Some(JobStatus::Failed { message }) = queue.status(bad) else {
            panic!("the job should have failed");
        };
        assert!(message.contains("no data"), "{message}");
        assert_eq!(queue.status(JobId::new()), None);
    }

    #[tokio::test]
    async fn a_panicking_job_fails_without_stopping_the_queue() {
        let queue = JobQueue::default();
        let panics = queue.enqueue(Box::new(|_| Box::pin(async { panic!("boom") })));
        let after = queue.enqueue(ok_job());
        settle().await;

        assert!(matches!(
            queue.status(panics),
            Some(JobStatus::Failed { .. })
        ));
        assert!(matches!(
            queue.status(after),
            Some(JobStatus::Complete { .. })
        ));
    }

    #[tokio::test]
    async fn a_chain_stays_together_and_returns_an_id_per_step() {
        let queue = JobQueue::default();
        let (blocker, open) = gated_job();
        queue.enqueue(blocker);
        let chain = queue.enqueue_chain(vec![ok_job(), ok_job()]);
        let later = queue.enqueue(ok_job());
        settle().await;

        assert_eq!(chain.len(), 2);
        assert_eq!(
            queue.status(chain[0]),
            Some(JobStatus::Pending { position: 1 })
        );
        assert_eq!(
            queue.status(chain[1]),
            Some(JobStatus::Pending { position: 2 })
        );
        assert_eq!(
            queue.status(later),
            Some(JobStatus::Pending { position: 3 })
        );
        open.send(()).unwrap();
        settle().await;
        assert!(matches!(
            queue.status(later),
            Some(JobStatus::Complete { .. })
        ));
    }

    #[tokio::test]
    async fn a_failed_step_skips_the_rest_of_its_chain_only() {
        let queue = JobQueue::default();
        let chain = queue.enqueue_chain(vec![failing_job("backfill failed"), ok_job()]);
        let unrelated = queue.enqueue(ok_job());
        settle().await;

        assert!(matches!(
            queue.status(chain[0]),
            Some(JobStatus::Failed { .. })
        ));
        let Some(JobStatus::Failed { message }) = queue.status(chain[1]) else {
            panic!("the second step should have been skipped");
        };
        assert!(message.contains("skipped"), "{message}");
        assert!(message.contains(&chain[0].to_string()), "{message}");
        assert!(matches!(
            queue.status(unrelated),
            Some(JobStatus::Complete { .. })
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn finished_results_expire_but_waiting_and_running_jobs_do_not() {
        let queue = JobQueue::with_ttl(Duration::from_secs(60));
        let done = queue.enqueue(ok_job());
        let (running, open) = gated_job();
        let running = queue.enqueue(running);
        let (waiting, _keep_closed) = gated_job();
        let waiting = queue.enqueue(waiting);
        settle().await;
        assert!(matches!(
            queue.status(done),
            Some(JobStatus::Complete { .. })
        ));

        tokio::time::advance(Duration::from_secs(59)).await;
        assert!(queue.status(done).is_some());
        tokio::time::advance(Duration::from_secs(2)).await;

        assert_eq!(queue.status(done), None);
        assert!(matches!(
            queue.status(running),
            Some(JobStatus::Running { .. })
        ));
        assert!(matches!(
            queue.status(waiting),
            Some(JobStatus::Pending { .. })
        ));
        drop(open);
    }

    #[tokio::test]
    async fn the_latest_phase_shows_in_the_running_status() {
        let queue = JobQueue::default();
        let (open, wait) = oneshot::channel::<()>();
        let id = queue.enqueue(Box::new(move |progress| {
            Box::pin(async move {
                progress.phase(Phase::LoadingData);
                wait.await.ok();
                Ok(output())
            })
        }));
        settle().await;

        assert_eq!(
            queue.status(id),
            Some(JobStatus::Running {
                phase: Some("Loading data".to_string())
            })
        );
        open.send(()).unwrap();
    }
}
