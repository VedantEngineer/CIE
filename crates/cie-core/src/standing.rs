//! What an answer says about the state it describes (ADR 0021, section 9).

use crate::ids::RevisionId;
use crate::revision::Stage;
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

/// The newest state of a reference, if another one answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Newer {
    pub revision: RevisionId,
    /// The first stage that the question needs and that is missing there.
    pub missing: Stage,
    pub state: StageState,
}

/// How the revision behind an answer stands to its reference.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    /// Milliseconds since the reference moved to this revision.
    pub age_ms: u64,
    /// Sorted.
    pub finished: Vec<Stage>,
    /// Stages that the answer used, although another run would find other facts, because
    /// something on the computer has changed.
    pub outdated: Vec<Stage>,
    pub newer: Option<Newer>,
}
