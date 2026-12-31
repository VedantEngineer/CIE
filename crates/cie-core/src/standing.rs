//! What an answer says about the state it describes (ADR 0021, section 9).

use serde::{Deserialize, Serialize};
use std::fmt;

/// Why a stage of a revision has no up-to-date result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StageState {
    /// The state is not saved, or nobody asked for this commit.
    NotPlanned,
    Waiting,
    Running,
    Failed {
        reason: String,
    },
}

impl fmt::Display for StageState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotPlanned => f.write_str("is not planned"),
            Self::Waiting => f.write_str("is waiting"),
            Self::Running => f.write_str("is running"),
            Self::Failed { reason } => write!(f, "has failed: {reason}"),
        }
    }
}
