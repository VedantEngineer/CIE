//! Which commit ran where, as somebody outside of CIE reported it (ADR 0023, section 4).

use crate::error::{CieError, Result};
use crate::model::ProducerRef;
use crate::revision::RevisionRef;
use serde::{Deserialize, Serialize};

/// The clock of a reporter may be ahead by this many milliseconds.
const AHEAD: i64 = 5 * 60 * 1000;

/// What was reported. Times are milliseconds since 1970, in UTC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeploymentReport {
    pub reporter: ProducerRef,
    /// The name of the record at its reporter.
    pub record_id: String,
    pub environment: String,
    pub service: String,
    /// The full identifier.
    pub commit: String,
    pub started: i64,
    pub ended: Option<i64>,
    /// If not the whole repository was deployed.
    pub package: Option<String>,
}

impl DeploymentReport {
    pub fn reference(&self) -> RevisionRef {
        RevisionRef::Deployment {
            environment: self.environment.clone(),
            service: self.service.clone(),
        }
    }

    /// Whether the report can be true at the time `now`. If it could tell of the future,
    /// what a reference stands for would change without anybody hearing of it.
    pub fn check(&self, now: i64) -> Result<()> {
        let refused = |message: String| Err(CieError::InvalidDeployment(message));
        let texts = [
            ("reporter", Some(&self.reporter.name)),
            ("identifier", Some(&self.record_id)),
            ("environment", Some(&self.environment)),
            ("service", Some(&self.service)),
            ("package", self.package.as_ref()),
        ];
        for (name, text) in texts {
            if text.is_some_and(|text| text.is_empty()) {
                return refused(format!("the {name} is empty"));
            }
        }
        if self.environment.contains('/') {
            return refused(format!(
                "the environment {} has a `/` in its name",
                self.environment
            ));
        }
        let is_digit = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        if !matches!(self.commit.len(), 40 | 64) || !self.commit.bytes().all(is_digit) {
            return refused(format!(
                "{} is not the full identifier of a commit in lower case",
                self.commit
            ));
        }
        if self.ended.is_some_and(|ended| ended < self.started) {
            return refused("it ended before it started".into());
        }
        let latest = self.ended.unwrap_or(self.started);
        if self.started < 0 || latest > now.saturating_add(AHEAD) {
            return refused("its times are not in the past".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deployment {
    pub report: DeploymentReport,
    /// When it really ended: when that was reported, or when the next one started, whatever
    /// came first. `None` while it runs.
    pub ended: Option<i64>,
}

/// Works out the ends of all records of one environment and service. The newest start comes
/// first.
pub fn deployments_of(mut reports: Vec<DeploymentReport>) -> Vec<Deployment> {
    reports.sort_by_key(|report| std::cmp::Reverse(report.started));
    let mut next = None;
    let work_out = |report: DeploymentReport| {
        let ended = report.ended.into_iter().chain(next).min();
        next = Some(report.started);
        Deployment { report, ended }
    };
    reports.into_iter().map(work_out).collect()
}

/// The commit that a list made by `deployments_of` leaves running.
pub fn running_commit(deployments: &[Deployment]) -> Option<&str> {
    let newest = deployments.first().filter(|newest| newest.ended.is_none());
    newest.map(|newest| newest.report.commit.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(started: i64, ended: Option<i64>) -> DeploymentReport {
        DeploymentReport {
            reporter: ProducerRef::new("ci", "1"),
            record_id: "7".into(),
            environment: "production".into(),
            service: "api/v2".into(),
            commit: "a".repeat(40),
            started,
            ended,
            package: None,
        }
    }

    #[test]
    fn the_end_is_the_earlier_one() {
        let all = [
            report(10, Some(15)),
            report(30, None),
            report(20, Some(99)),
            report(5, None),
        ];
        let found = deployments_of(all.to_vec());
        let times: Vec<_> = found.iter().map(|d| (d.report.started, d.ended)).collect();
        let expected = [(30, None), (20, Some(30)), (10, Some(15)), (5, Some(10))];
        assert_eq!(times, expected);
        assert!(running_commit(&found).is_some());
        assert_eq!(running_commit(&found[1..]), None);
        assert_eq!(running_commit(&[]), None);
    }

    #[test]
    fn what_cannot_be_true_is_refused() {
        let now = 1_000;
        report(1_000, Some(1_000)).check(now).unwrap();
        let reference = report(1, None).reference();
        assert_eq!(reference.to_string().parse(), Ok(reference));
        let mut wrong = vec![
            report(5, Some(4)),
            report(-1, None),
            report(now + AHEAD + 1, None),
            report(1, Some(now + AHEAD + 1)),
        ];
        for commit in ["a".repeat(39), "A".repeat(40), "g".repeat(40), "".into()] {
            wrong.push(DeploymentReport {
                commit,
                ..report(1, None)
            });
        }
        type Change = fn(&mut DeploymentReport);
        let changes: [Change; 6] = [
            |r| r.environment = "a/b".into(),
            |r| r.environment.clear(),
            |r| r.service.clear(),
            |r| r.record_id.clear(),
            |r| r.reporter.name.clear(),
            |r| r.package = Some(String::new()),
        ];
        for change in changes {
            let mut one = report(1, None);
            change(&mut one);
            wrong.push(one);
        }
        for one in wrong {
            assert!(one.check(now).is_err(), "{one:?}");
        }
    }
}
