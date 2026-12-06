use crate::backfill::BackfillReport;
use crate::backtest::BacktestResult;
use crate::error::GreedError;
use serde::{Serialize, Serializer};
use std::fmt::{Display, Formatter};
use std::str::FromStr;
use uuid::Uuid;

/// Identifies one queued job. Serializes as a plain string so it can sit in a URL.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct JobId(Uuid);

impl JobId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for JobId {
    fn default() -> Self {
        Self::new()
    }
}

impl Display for JobId {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for JobId {
    type Err = GreedError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(value)
            .map(Self)
            .map_err(|_| GreedError::new(&format!("'{value}' is not a valid job id")))
    }
}

impl Serialize for JobId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// What a finished job produced.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum JobOutput {
    Backfill(BackfillReport),
    Backtest(BacktestResult),
}

/// Where a job is right now. Serializes with a `status` tag so an endpoint can return it as is.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum JobStatus {
    /// Waiting its turn; `position` 1 is next to run.
    Pending {
        position: usize,
    },
    /// Executing; `phase` is the latest stage it announced, if any.
    Running {
        phase: Option<String>,
    },
    Complete {
        result: JobOutput,
    },
    Failed {
        message: String,
    },
}

#[cfg(test)]
mod test {
    use super::*;
    use serde_json::json;

    #[test]
    fn job_ids_round_trip_through_strings() {
        let id = JobId::new();

        assert_eq!(id.to_string().parse::<JobId>().unwrap(), id);
        assert_eq!(serde_json::to_value(id).unwrap(), json!(id.to_string()));
        assert!("not-an-id".parse::<JobId>().is_err());
    }

    #[test]
    fn statuses_serialize_with_a_status_tag() {
        let value = |status: JobStatus| serde_json::to_value(status).unwrap();

        assert_eq!(
            value(JobStatus::Pending { position: 2 }),
            json!({"status": "pending", "position": 2})
        );
        assert_eq!(
            value(JobStatus::Running {
                phase: Some("Simulating".to_string())
            }),
            json!({"status": "running", "phase": "Simulating"})
        );
        assert_eq!(
            value(JobStatus::Failed {
                message: "boom".to_string()
            }),
            json!({"status": "failed", "message": "boom"})
        );
    }
}
