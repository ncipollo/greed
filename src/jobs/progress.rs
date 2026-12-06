use crate::progress::{Phase, ProgressReporter};
use std::sync::{Arc, Mutex};

/// Where a running job's latest phase is kept so status polls can show it.
pub(super) type PhaseSlot = Arc<Mutex<Option<String>>>;

/// Records the job's phases instead of printing them: there is no terminal behind a queued job.
pub(super) struct PhaseRecorder(pub PhaseSlot);

impl ProgressReporter for PhaseRecorder {
    fn phase(&self, phase: Phase) {
        *self.0.lock().unwrap() = Some(phase.to_string());
    }
}
