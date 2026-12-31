use crate::ids::{ProjectId, TenantId};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

use crate::error::CieError;

/// Tenant scope is required by every storage-facing operation. It is a type, not
/// an optional filter, so callers cannot forget it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TenantScope {
    pub tenant_id: TenantId,
    pub project_id: ProjectId,
}

impl TenantScope {
    pub fn new(tenant_id: TenantId, project_id: ProjectId) -> Self {
        Self {
            tenant_id,
            project_id,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevisionKind {
    Workspace,
    Git,
    Deployment,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessLevel {
    Pending,
    SyntaxReady,
    SemanticReady,
    IndexReady,
}

/// A step of indexing with a result of its own (ADR 0021).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// Structure, imports, dependencies and documents.
    Syntax,
    /// What a semantic index knows, such as calls.
    Semantic,
    /// One vector for each text, from one embedding model.
    Vectors,
}

impl Stage {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Syntax => "syntax",
            Self::Semantic => "semantic",
            Self::Vectors => "vectors",
        }
    }
}

/// A revision reference as supplied by callers. It is resolved to a concrete
/// `RevisionId` once at query start.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RevisionRef {
    Workspace {
        id: String,
    },
    Git {
        sha: String,
    },
    Deployment {
        environment: String,
        service: String,
    },
}

impl RevisionRef {
    pub fn kind(&self) -> RevisionKind {
        match self {
            Self::Workspace { .. } => RevisionKind::Workspace,
            Self::Git { .. } => RevisionKind::Git,
            Self::Deployment { .. } => RevisionKind::Deployment,
        }
    }
}

impl fmt::Display for RevisionRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Workspace { id } => write!(f, "workspace:{id}"),
            Self::Git { sha } => write!(f, "git:{sha}"),
            Self::Deployment {
                environment,
                service,
            } => write!(f, "deployment:{environment}/{service}"),
        }
    }
}

impl FromStr for RevisionRef {
    type Err = CieError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        if let Some(rest) = s.strip_prefix("workspace:") {
            if rest.is_empty() {
                return Err(CieError::InvalidRevisionRef(s.to_owned()));
            }
            return Ok(Self::Workspace {
                id: rest.to_owned(),
            });
        }
        if let Some(rest) = s.strip_prefix("git:") {
            if rest.is_empty() {
                return Err(CieError::InvalidRevisionRef(s.to_owned()));
            }
            return Ok(Self::Git {
                sha: rest.to_owned(),
            });
        }
        if let Some(rest) = s.strip_prefix("deployment:") {
            let Some((env, svc)) = rest.split_once('/') else {
                return Err(CieError::InvalidRevisionRef(s.to_owned()));
            };
            if env.is_empty() || svc.is_empty() {
                return Err(CieError::InvalidRevisionRef(s.to_owned()));
            }
            return Ok(Self::Deployment {
                environment: env.to_owned(),
                service: svc.to_owned(),
            });
        }
        Err(CieError::InvalidRevisionRef(s.to_owned()))
    }
}
