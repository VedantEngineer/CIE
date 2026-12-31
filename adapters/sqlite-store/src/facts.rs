//! Writes fact sets, and publishes finished stages.

use crate::pack::{Packed, Place, pack, pack_span};
use crate::project::{Project, bytes, hex};
use crate::revisions::{now, revision_no};
use crate::{Result, SqliteStore, StoreError};
use async_trait::async_trait;
use cie_core::{ArtifactId, EntityKey, RevisionId, Stage, TenantScope};
use cie_sync::{CheckedFacts, FactSet, StageInput, StageResult, StoreResult, SyncStore};
use sqlx::{Row, SqliteConnection};
use std::collections::HashMap;

impl From<StoreError> for cie_sync::StoreError {
    fn from(error: StoreError) -> Self {
        Self(error.to_string())
    }
}

pub fn stage_no(stage: Stage) -> i64 {
    match stage {
        Stage::Syntax => 0,
        Stage::Semantic => 1,
    }
}

fn json<T: serde::Serialize>(value: &T) -> Result<String> {
    serde_json::to_string(value).map_err(|error| StoreError::Refused(error.to_string()))
}

/// Numbers of entities, kinds and origins that this transaction has seen.
#[derive(Default)]
struct Numbers {
    entities: HashMap<EntityKey, i64>,
    kinds: HashMap<String, i64>,
    origins: HashMap<(String, u8, String, String), i64>,
}

impl Numbers {
    async fn entity(&mut self, connection: &mut SqliteConnection, key: &EntityKey) -> Result<i64> {
        if let Some(number) = self.entities.get(key) {
            return Ok(*number);
        }
        let number: Option<i64> = sqlx::query_scalar("SELECT entity_no FROM entity WHERE key = ?")
            .bind(bytes(key.as_str())?)
            .fetch_optional(connection)
            .await?;
        let number = number.ok_or_else(|| {
            StoreError::Refused(format!("the entity {key} is in no set that was stored"))
        })?;
        self.entities.insert(key.clone(), number);
        Ok(number)
    }

    async fn kind(&mut self, connection: &mut SqliteConnection, name: &str) -> Result<i64> {
        if let Some(number) = self.kinds.get(name) {
            return Ok(*number);
        }
        // The update changes nothing, but makes SQLite return the number of an old row too.
        let sql = "INSERT INTO kind (name) VALUES (?) \
                   ON CONFLICT (name) DO UPDATE SET name = excluded.name RETURNING kind_no";
        let query = sqlx::query_scalar(sql).bind(name);
        let number = query.fetch_one(connection).await?;
        self.kinds.insert(name.to_owned(), number);
        Ok(number)
    }

    async fn origin(
        &mut self,
        connection: &mut SqliteConnection,
        evidence: &cie_sync::SetEvidence,
    ) -> Result<i64> {
        let origin = (
            json(&evidence.method)?,
            evidence.grade.rank(),
            evidence.producer.name.clone(),
            evidence.producer.version.clone(),
        );
        if let Some(number) = self.origins.get(&origin) {
            return Ok(*number);
        }
        let sql = "INSERT INTO origin (method, grade, producer, producer_version) \
                   VALUES (?, ?, ?, ?) ON CONFLICT (method, grade, producer, producer_version) \
                   DO UPDATE SET grade = excluded.grade RETURNING origin_no";
        let number = sqlx::query_scalar(sql)
            .bind(&origin.0)
            .bind(origin.1)
            .bind(&origin.2)
            .bind(&origin.3)
            .fetch_one(connection)
            .await?;
        self.origins.insert(origin, number);
        Ok(number)
    }
}

async fn place_of(connection: &mut SqliteConnection, file: &ArtifactId) -> Result<(i64, Place)> {
    let row = sqlx::query("SELECT artifact_no, path FROM artifact WHERE id = ?")
        .bind(bytes(file.as_str())?)
        .fetch_optional(connection)
        .await?;
    let row = row.ok_or_else(|| StoreError::Refused(format!("the file {file} is not stored")))?;
    let place = Place {
        artifact: file.clone(),
        path: row.try_get(1)?,
    };
    Ok((row.try_get(0)?, place))
}

async fn set_no(connection: &mut SqliteConnection, hash: &str) -> Result<Option<i64>> {
    let query = sqlx::query_scalar("SELECT set_no FROM fact_set WHERE hash = ?");
    Ok(query.bind(bytes(hash)?).fetch_optional(connection).await?)
}

/// Entities must have numbers before any relationship names them.
async fn insert_entities(connection: &mut SqliteConnection, set: &FactSet) -> Result<()> {
    for entity in &set.entities {
        sqlx::query(
            "INSERT INTO entity (key, kind, qualified_name) VALUES (?, ?, ?) \
             ON CONFLICT DO NOTHING",
        )
        .bind(bytes(entity.key.as_str())?)
        .bind(entity.kind.as_str())
        .bind(&entity.qualified_name)
        .execute(&mut *connection)
        .await?;
    }
    Ok(())
}

async fn insert_set(
    connection: &mut SqliteConnection,
    stage: Stage,
    hash: &str,
    set: &FactSet,
    numbers: &mut Numbers,
) -> Result<()> {
    let place = match &set.file {
        Some(file) => Some(place_of(connection, file).await?),
        None => None,
    };
    let sql = "INSERT INTO fact_set (hash, stage, artifact_no) VALUES (?, ?, ?) RETURNING set_no";
    let set_no: i64 = sqlx::query_scalar(sql)
        .bind(bytes(hash)?)
        .bind(stage_no(stage))
        .bind(place.as_ref().map(|(number, _)| number))
        .fetch_one(&mut *connection)
        .await?;
    for entity in &set.entities {
        let number = numbers.entity(connection, &entity.key).await?;
        let body = entity.content_hash.as_deref().map(bytes).transpose()?;
        sqlx::query(
            "INSERT INTO set_entity (set_no, entity_no, name, place, signature, body) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(set_no)
        .bind(number)
        .bind(&entity.name)
        .bind(entity.location.as_ref().map(pack_span))
        .bind(&entity.signature)
        .bind(body)
        .execute(&mut *connection)
        .await?;
    }
    for (key, symbol) in &set.symbols {
        let number = numbers.entity(connection, key).await?;
        sqlx::query("INSERT INTO set_symbol (set_no, entity_no, symbol) VALUES (?, ?, ?)")
            .bind(set_no)
            .bind(number)
            .bind(&symbol.0)
            .execute(&mut *connection)
            .await?;
    }
    for relationship in &set.relationships {
        let Some((_, place)) = &place else {
            let message = "a relationship has evidence in no file";
            return Err(StoreError::Refused(message.into()));
        };
        let mut evidence = Vec::with_capacity(relationship.evidence.len());
        for one in &relationship.evidence {
            evidence.push(Packed {
                origin: numbers.origin(connection, one).await?,
                confidence: one.confidence,
                reference: one.reference.clone(),
            });
        }
        let source = numbers.entity(connection, &relationship.source).await?;
        let target = numbers.entity(connection, &relationship.target).await?;
        let kind = numbers.kind(connection, relationship.kind.as_str()).await?;
        let attributes = &relationship.attrs;
        let qualifier = attributes.get("qualifier").and_then(|value| value.as_str());
        let text = (!attributes.is_empty()).then(|| json(attributes));
        sqlx::query(
            "INSERT INTO set_relationship \
             (set_no, source_no, target_no, kind_no, qualifier, grade, attributes, evidence) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(set_no)
        .bind(source)
        .bind(target)
        .bind(kind)
        .bind(qualifier.unwrap_or_default())
        .bind(relationship.grade().rank())
        .bind(text.transpose()?)
        .bind(pack(&evidence, place)?)
        .execute(&mut *connection)
        .await?;
    }
    Ok(())
}

/// Whether a semantic result may be used together with the syntax result of its revision.
async fn fits(
    connection: &mut SqliteConnection,
    revision: i64,
    stage: Stage,
    code: &[u8],
) -> Result<bool> {
    if stage == Stage::Syntax {
        return Ok(true);
    }
    let sql = "SELECT code FROM result WHERE revision_no = ? AND stage = 0";
    let syntax: Option<Vec<u8>> = sqlx::query_scalar(sql)
        .bind(revision)
        .fetch_optional(connection)
        .await?;
    Ok(syntax.as_deref() == Some(code))
}

async fn insert_result(
    connection: &mut SqliteConnection,
    revision: i64,
    stage: Stage,
    result: &StageResult,
) -> Result<i64> {
    let code = bytes(&result.code)?;
    if !fits(connection, revision, stage, &code).await? {
        let message = "the syntax result that this stage was built on is no longer there";
        return Err(StoreError::Refused(message.into()));
    }
    sqlx::query("DELETE FROM result WHERE revision_no = ? AND stage = ?")
        .bind(revision)
        .bind(stage_no(stage))
        .execute(&mut *connection)
        .await?;
    if stage == Stage::Syntax {
        sqlx::query("DELETE FROM result WHERE revision_no = ? AND code <> ?")
            .bind(revision)
            .bind(&code)
            .execute(&mut *connection)
            .await?;
    }
    let sql = "INSERT INTO result \
               (revision_no, stage, numbers, input, code, reusable, coverage, time) \
               VALUES (?, ?, ?, ?, ?, ?, ?, ?) RETURNING result_no";
    let query = sqlx::query_scalar(sql)
        .bind(revision)
        .bind(stage_no(stage))
        .bind(&result.input.numbers)
        .bind(bytes(&result.input.hash)?)
        .bind(code)
        .bind(result.reusable)
        .bind(json(&result.coverage)?)
        .bind(now());
    Ok(query.fetch_one(connection).await?)
}

async fn known_revision(connection: &mut SqliteConnection, id: &RevisionId) -> Result<i64> {
    let number = revision_no(connection, id).await?;
    number.ok_or_else(|| StoreError::Refused(format!("the revision {id} is not stored")))
}

async fn publish(
    project: &Project,
    revision: &RevisionId,
    result: &StageResult,
    facts: &CheckedFacts,
) -> Result<()> {
    // Each set in a transaction of its own. Nobody sees it, because no list names it.
    let mut new = Vec::new();
    let mut reader = project.read().await?;
    for (hash, set) in facts.sets() {
        if set_no(&mut reader, hash).await?.is_none() {
            new.push((hash, set));
        }
    }
    drop(reader);
    if !new.is_empty() {
        let mut transaction = project.write().await?;
        for (_, set) in &new {
            insert_entities(&mut transaction, set).await?;
        }
        transaction.commit().await?;
    }
    for (hash, set) in new {
        let mut transaction = project.write().await?;
        if set_no(&mut transaction, hash).await?.is_none() {
            let numbers = &mut Numbers::default();
            insert_set(&mut transaction, facts.stage(), hash, set, numbers).await?;
        }
        transaction.commit().await?;
    }

    let mut transaction = project.write().await?;
    let revision = known_revision(&mut transaction, revision).await?;
    let result = insert_result(&mut transaction, revision, facts.stage(), result).await?;
    for hash in facts.sets().keys() {
        let set = set_no(&mut transaction, hash).await?;
        let set = set.ok_or_else(|| StoreError::Refused(format!("the set {hash} is gone")))?;
        sqlx::query("INSERT INTO result_set (result_no, set_no) VALUES (?, ?)")
            .bind(result)
            .bind(set)
            .execute(&mut *transaction)
            .await?;
    }
    Ok(transaction.commit().await?)
}

pub(crate) async fn load_result(
    connection: &mut SqliteConnection,
    revision: i64,
    stage: Stage,
) -> Result<Option<(i64, StageResult)>> {
    let row = sqlx::query(
        "SELECT result_no, numbers, input, code, reusable, coverage FROM result \
         WHERE revision_no = ? AND stage = ?",
    )
    .bind(revision)
    .bind(stage_no(stage))
    .fetch_optional(connection)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let coverage = serde_json::from_str(row.try_get(5)?)
        .map_err(|error| StoreError::Damaged(format!("the coverage of a result: {error}")))?;
    let result = StageResult {
        input: StageInput {
            numbers: row.try_get(1)?,
            hash: hex(row.try_get(2)?),
        },
        code: hex(row.try_get(3)?),
        reusable: row.try_get(4)?,
        coverage,
    };
    Ok(Some((row.try_get(0)?, result)))
}

async fn take_over(
    project: &Project,
    revision: &RevisionId,
    stage: Stage,
    input: &StageInput,
    code: &str,
) -> Result<bool> {
    let mut transaction = project.write().await?;
    let revision = known_revision(&mut transaction, revision).await?;
    let sql = "SELECT revision_no FROM result \
               WHERE input = ? AND stage = ? AND numbers = ? AND code = ? AND reusable = 1 \
               ORDER BY time DESC LIMIT 1";
    let from: Option<i64> = sqlx::query_scalar(sql)
        .bind(bytes(&input.hash)?)
        .bind(stage_no(stage))
        .bind(&input.numbers)
        .bind(bytes(code)?)
        .fetch_optional(&mut *transaction)
        .await?;
    let Some(from) = from else { return Ok(false) };
    let Some((old, result)) = load_result(&mut transaction, from, stage).await? else {
        return Ok(false);
    };
    if from == revision {
        return Ok(true);
    }
    let new = insert_result(&mut transaction, revision, stage, &result).await?;
    let sql = "INSERT INTO result_set (result_no, set_no) \
               SELECT ?, set_no FROM result_set WHERE result_no = ?";
    sqlx::query(sql)
        .bind(new)
        .bind(old)
        .execute(&mut *transaction)
        .await?;
    transaction.commit().await?;
    Ok(true)
}

#[async_trait]
impl SyncStore for SqliteStore {
    async fn result(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
    ) -> StoreResult<Option<StageResult>> {
        let load = async {
            let project = self.project(scope, false).await?;
            let mut transaction = project.read().await?;
            let Some(number) = revision_no(&mut transaction, revision).await? else {
                return Ok(None);
            };
            let found = load_result(&mut transaction, number, stage).await?;
            Ok::<_, StoreError>(found.map(|(_, result)| result))
        };
        Ok(load.await?)
    }

    async fn publish(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        result: &StageResult,
        facts: &CheckedFacts,
    ) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(publish(&project, revision, result, facts).await?)
    }

    async fn take_over(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
        input: &StageInput,
        code: &str,
    ) -> StoreResult<bool> {
        let project = self.project(scope, false).await?;
        Ok(take_over(&project, revision, stage, input, code).await?)
    }
}
