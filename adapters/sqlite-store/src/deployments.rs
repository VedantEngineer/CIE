//! Records of what ran where (ADR 0023, section 4).

use crate::project::{Project, json};
use crate::revisions::now;
use crate::{Result, SqliteStore, StoreError, events};
use async_trait::async_trait;
use cie_core::{
    Deployment, DeploymentReport, ProducerRef, RevisionRef, Running, TenantScope, deployments_of,
    running_commit,
};
use cie_sync::{Deployments, Recorded, StoreResult};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};

fn read_report(row: &SqliteRow) -> Result<DeploymentReport> {
    let version: String = row.try_get("reporter_version")?;
    Ok(DeploymentReport {
        reporter: ProducerRef::new(row.try_get::<String, _>("reporter")?, version),
        record_id: row.try_get("reporter_id")?,
        environment: row.try_get("environment")?,
        service: row.try_get("service")?,
        commit: row.try_get("commit_sha")?,
        started: row.try_get("started")?,
        ended: row.try_get("ended")?,
        package: row.try_get("package")?,
    })
}

/// All of one environment and service, the newest start first.
async fn records(
    connection: &mut SqliteConnection,
    environment: &str,
    service: &str,
) -> Result<Vec<Deployment>> {
    let sql = "SELECT * FROM deployment WHERE environment = ? AND service = ?";
    let query = sqlx::query(sql).bind(environment).bind(service);
    let rows = query.fetch_all(connection).await?;
    let reports: Result<Vec<_>> = rows.iter().map(read_report).collect();
    Ok(deployments_of(reports?))
}

/// What a deployment reference stands for: the commit, and since when it runs.
pub async fn running(
    connection: &mut SqliteConnection,
    environment: &str,
    service: &str,
) -> Result<Option<(String, i64)>> {
    let found = records(connection, environment, service).await?;
    let commit = running_commit(&found).map(str::to_owned);
    Ok(commit.map(|commit| (commit, found[0].report.started)))
}

/// What runs now, sorted by reference.
pub async fn all_running(connection: &mut SqliteConnection) -> Result<Vec<Running>> {
    let sql = "SELECT DISTINCT environment, service FROM deployment \
               ORDER BY environment, service";
    let mut out = Vec::new();
    let places: Vec<(String, String)> = sqlx::query_as(sql).fetch_all(&mut *connection).await?;
    for (environment, service) in places {
        if let Some((commit, _)) = running(connection, &environment, &service).await? {
            let reference = RevisionRef::Deployment {
                environment,
                service,
            };
            out.push(Running { reference, commit });
        }
    }
    Ok(out)
}

/// Every deployment of these commits.
pub async fn of_commits(
    connection: &mut SqliteConnection,
    commits: &[String],
) -> Result<Vec<Deployment>> {
    let list = json(&commits)?;
    let sql = "SELECT DISTINCT environment, service FROM deployment \
               WHERE commit_sha IN (SELECT value FROM json_each(?1)) \
               ORDER BY environment, service";
    let query = sqlx::query_as(sql).bind(list);
    let places: Vec<(String, String)> = query.fetch_all(&mut *connection).await?;
    let mut out = Vec::new();
    for (environment, service) in places {
        out.extend(records(connection, &environment, &service).await?);
    }
    out.retain(|deployment| commits.contains(&deployment.report.commit));
    Ok(out)
}

async fn insert(connection: &mut SqliteConnection, report: &DeploymentReport) -> Result<()> {
    let sql = "INSERT INTO deployment (environment, service, started, commit_sha, ended, package, \
               reporter, reporter_version, reporter_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)";
    sqlx::query(sql)
        .bind(&report.environment)
        .bind(&report.service)
        .bind(report.started)
        .bind(&report.commit)
        .bind(report.ended)
        .bind(&report.package)
        .bind(&report.reporter.name)
        .bind(&report.reporter.version)
        .bind(&report.record_id)
        .execute(connection)
        .await?;
    Ok(())
}

async fn update(connection: &mut SqliteConnection, report: &DeploymentReport) -> Result<()> {
    let sql = "UPDATE deployment SET ended = ?, package = ? \
               WHERE environment = ? AND service = ? AND started = ?";
    sqlx::query(sql)
        .bind(report.ended)
        .bind(&report.package)
        .bind(&report.environment)
        .bind(&report.service)
        .bind(report.started)
        .execute(connection)
        .await?;
    Ok(())
}

async fn record(project: &Project, report: &DeploymentReport) -> Result<Recorded> {
    let (environment, service) = (&report.environment, &report.service);
    let mut transaction = project.write().await?;
    let before = records(&mut transaction, environment, service).await?;
    let is_same = |known: &&Deployment| known.report.started == report.started;
    let known = before.iter().find(is_same);
    if let Some(known) = known {
        if known.report.commit != report.commit {
            let message = format!(
                "{} already has a deployment of {} with this start",
                report.reference(),
                known.report.commit
            );
            return Err(StoreError::Refused(message));
        }
        // What a repetition leaves out stays, and so does who reported it first.
        let merged = DeploymentReport {
            ended: report.ended.or(known.report.ended),
            package: report.package.clone().or(known.report.package.clone()),
            ..known.report.clone()
        };
        if merged == known.report {
            let deployment = known.clone();
            return Ok(Recorded {
                deployment,
                changed: false,
            });
        }
        update(&mut transaction, &merged).await?;
    } else {
        insert(&mut transaction, report).await?;
    }
    let after = records(&mut transaction, environment, service).await?;
    let deployment = after.iter().find(is_same).cloned();
    let deployment = deployment
        .ok_or_else(|| StoreError::Damaged("a deployment is missing after it was stored".into()))?;
    let running = [&before, &after].map(|all| running_commit(all).map(str::to_owned));
    events::insert_deployment(&mut transaction, &deployment, running).await?;
    transaction.commit().await?;
    Ok(Recorded {
        deployment,
        changed: true,
    })
}

#[async_trait]
impl Deployments for SqliteStore {
    async fn record_deployment(
        &self,
        scope: &TenantScope,
        report: &DeploymentReport,
    ) -> StoreResult<Recorded> {
        let checked = report.check(now());
        checked.map_err(|error| StoreError::Refused(error.to_string()))?;
        let reporter = &report.reporter.name;
        if !self.options.trusted_reporters.contains(reporter) {
            let message = format!("{reporter} is not trusted to report deployments");
            return Err(StoreError::Refused(message).into());
        }
        let project = self.project(scope, true).await?;
        Ok(record(&project, report).await?)
    }

    async fn deployments(
        &self,
        scope: &TenantScope,
        environment: &str,
        service: &str,
    ) -> StoreResult<Vec<Deployment>> {
        let project = self.project(scope, false).await?;
        let mut transaction = project.read().await?;
        Ok(records(&mut transaction, environment, service).await?)
    }
}
