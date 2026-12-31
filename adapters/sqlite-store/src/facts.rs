//! Writes fact sets, and publishes finished stages.

use crate::events::{Change, Concerned, change};
use crate::pack::{Packed, Place, pack, pack_span};
use crate::project::{Project, bytes, hex, json};
use crate::revisions::{now, revision_no};
use crate::runs::{self, forget_attempt};
use crate::{Result, SqliteStore, StoreError, settings, vectors};
use async_trait::async_trait;
use cie_core::{ArtifactId, ChunkId, EntityKey, RevisionId, RevisionRef, Stage, TenantScope};
use cie_indexing::{EmbeddingProvider, SpaceId, SpaceStatus, words_of_text};
use cie_sync::{
    Attempt, CheckedFacts, Due, FactSet, Lead, Log, SET_FORMAT, SetChunk, Settings, StageInput,
    StageResult, StoreResult, SyncStore, Watch,
};
use sqlx::{Row, Sqlite, SqliteConnection, Transaction};
use std::collections::{BTreeMap, HashMap};
use std::time::Duration;

impl From<StoreError> for cie_sync::StoreError {
    fn from(error: StoreError) -> Self {
        Self(error.to_string())
    }
}

pub fn stage_no(stage: Stage) -> i64 {
    match stage {
        Stage::Syntax => 0,
        Stage::Semantic => 1,
        Stage::Vectors => 2,
    }
}

/// Numbers that this transaction has seen.
#[derive(Default)]
struct Numbers {
    entities: HashMap<EntityKey, i64>,
    kinds: HashMap<String, i64>,
    origins: HashMap<(String, u8, [String; 4]), i64>,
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
        let producer = evidence.producer.clone();
        let verifier = evidence.verifier.clone().map(|v| (v.name, v.version));
        let verifier = verifier.unwrap_or_default();
        let origin = (
            json(&evidence.method)?,
            evidence.grade.rank(),
            [producer.name, producer.version, verifier.0, verifier.1],
        );
        if let Some(number) = self.origins.get(&origin) {
            return Ok(*number);
        }
        let sql = "INSERT INTO origin (method, grade, producer, producer_version, verifier, \
                   verifier_version) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT \
                   DO UPDATE SET grade = excluded.grade RETURNING origin_no";
        let mut query = sqlx::query_scalar(sql).bind(&origin.0).bind(origin.1);
        for name in &origin.2 {
            query = query.bind(name);
        }
        let number = query.fetch_one(connection).await?;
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

/// The number of a text, which is stored with its words if it is new.
async fn text_no(
    connection: &mut SqliteConnection,
    chunk: &SetChunk,
    texts: &BTreeMap<String, String>,
) -> Result<i64> {
    let hash = bytes(&chunk.text)?;
    let sql = "SELECT text_no FROM text WHERE hash = ? AND splitter = ?";
    let known = sqlx::query_scalar(sql).bind(&hash).bind(&chunk.splitter);
    if let Some(number) = known.fetch_optional(&mut *connection).await? {
        return Ok(number);
    }
    let text = texts.get(&chunk.text);
    let text = text.ok_or_else(|| StoreError::Refused("a chunk without its text".into()))?;
    let words = words_of_text(text).0;
    let sql = "INSERT INTO text (hash, splitter, word_count) VALUES (?, ?, ?) RETURNING text_no";
    let number: i64 = sqlx::query_scalar(sql)
        .bind(&hash)
        .bind(&chunk.splitter)
        .bind(words.len() as i64)
        .fetch_one(&mut *connection)
        .await?;
    let words: Vec<(String, f64)> = words
        .into_iter()
        .map(|(word, weight)| (word, f64::from(weight)))
        .collect();
    let words = json(&words)?;
    let sql = "INSERT INTO term (word) SELECT value ->> 0 FROM json_each(?) WHERE true \
               ON CONFLICT DO NOTHING";
    sqlx::query(sql)
        .bind(&words)
        .execute(&mut *connection)
        .await?;
    let sql = "INSERT INTO text_word (term_no, text_no, weight) \
               SELECT t.term_no, ?, q.value ->> 1 FROM json_each(?) q \
               CROSS JOIN term t ON t.word = q.value ->> 0";
    sqlx::query(sql)
        .bind(number)
        .bind(words)
        .execute(&mut *connection)
        .await?;
    // Vectors do not depend on the splitter, so those of the same text stay useful.
    let sql = "INSERT INTO text_vector (text_no, space_no, vector, cut_off) \
               SELECT ?, v.space_no, v.vector, v.cut_off FROM text t \
               JOIN text_vector v USING (text_no) WHERE t.hash = ? GROUP BY v.space_no";
    sqlx::query(sql)
        .bind(number)
        .bind(hash)
        .execute(connection)
        .await?;
    Ok(number)
}

async fn insert_set(
    connection: &mut SqliteConnection,
    facts: &CheckedFacts,
    hash: &str,
    set: &FactSet,
    numbers: &mut Numbers,
) -> Result<()> {
    let place = match &set.file {
        Some(file) => Some(place_of(connection, file).await?),
        None => None,
    };
    let sql = "INSERT INTO fact_set (hash, stage, artifact_no, format) VALUES (?, ?, ?, ?) \
               RETURNING set_no";
    let set_no: i64 = sqlx::query_scalar(sql)
        .bind(bytes(hash)?)
        .bind(stage_no(facts.stage()))
        .bind(place.as_ref().map(|(number, _)| number))
        .bind(SET_FORMAT)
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
    for chunk in &set.chunks {
        let entity = numbers.entity(connection, &chunk.entity).await?;
        let text = text_no(connection, chunk, facts.texts()).await?;
        sqlx::query(
            "INSERT INTO set_chunk (set_no, chunk_id, entity_no, text_no, start_byte, end_byte) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(set_no)
        .bind(bytes(chunk.id.as_str())?)
        .bind(entity)
        .bind(text)
        .bind(chunk.start_byte)
        .bind(chunk.end_byte)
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

/// Stores a result in place of an earlier one, or gives `None` if that one stays because only it
/// is final. `space` is 0 for all stages but the vectors. `run` is the one that computed it, if
/// that was not just now.
pub async fn insert_result(
    connection: &mut SqliteConnection,
    revision: i64,
    stage: Stage,
    space: i64,
    result: &StageResult,
    run: Option<i64>,
) -> Result<Option<i64>> {
    forget_attempt(connection, revision, stage).await?;
    if !result.is_final
        && let Some((_, old)) = load_result(connection, revision, stage, space).await?
        && old.is_final
        && old.input == result.input
        && old.permissions == result.permissions
        && (stage == Stage::Syntax || (&old.code, &old.texts) == (&result.code, &result.texts))
    {
        return Ok(None);
    }
    let code = result.code.as_deref().map(bytes).transpose()?;
    let texts = result.texts.as_deref().map(bytes).transpose()?;
    let permissions = result.permissions.as_deref().map(bytes).transpose()?;
    if stage == Stage::Syntax {
        // Results that were built on another one. A comparison with nothing is never true.
        let sql = "DELETE FROM result WHERE revision_no = ? AND (code <> ? OR texts <> ?)";
        sqlx::query(sql)
            .bind(revision)
            .bind(&code)
            .bind(&texts)
            .execute(&mut *connection)
            .await?;
    } else if !fits(connection, revision, result).await? {
        let message = "the syntax result that this stage was built on is no longer there";
        return Err(StoreError::Refused(message.into()));
    }
    sqlx::query("DELETE FROM result WHERE revision_no = ? AND stage = ? AND space_no = ?")
        .bind(revision)
        .bind(stage_no(stage))
        .bind(space)
        .execute(&mut *connection)
        .await?;
    let run = match run {
        Some(run) => run,
        None => {
            let sql = "INSERT INTO run (revision, time) \
                       SELECT id, ? FROM revision WHERE revision_no = ? RETURNING run_no";
            let query = sqlx::query_scalar(sql).bind(now()).bind(revision);
            query.fetch_one(&mut *connection).await?
        }
    };
    let sql = "INSERT INTO result \
               (revision_no, stage, space_no, numbers, input, code, texts, final, coverage, \
                run_no, permissions, outdated) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING result_no";
    let query = sqlx::query_scalar(sql)
        .bind(revision)
        .bind(stage_no(stage))
        .bind(space)
        .bind(&result.input.numbers)
        .bind(bytes(&result.input.hash)?)
        .bind(code)
        .bind(texts)
        .bind(result.is_final)
        .bind(json(&result.coverage)?)
        .bind(run)
        .bind(permissions)
        .bind(result.outdated);
    Ok(Some(query.fetch_one(connection).await?))
}

/// Whether a result of a later stage was built on the present syntax result.
async fn fits(
    connection: &mut SqliteConnection,
    revision: i64,
    result: &StageResult,
) -> Result<bool> {
    let syntax = load_result(connection, revision, Stage::Syntax, 0).await?;
    Ok(syntax.is_some_and(|(_, syntax)| result.fits(&syntax)))
}

pub async fn known_revision(connection: &mut SqliteConnection, id: &RevisionId) -> Result<i64> {
    let number = revision_no(connection, id).await?;
    number.ok_or_else(|| StoreError::Refused(format!("the revision {id} is not stored")))
}

/// The last step of publishing: the result and the list of its sets, which are stored.
struct Publish<'a> {
    revision: &'a RevisionId,
    result: &'a StageResult,
    facts: &'a CheckedFacts,
    settings: &'a Settings,
}

#[async_trait]
impl Change for Publish<'_> {
    type Out = ();

    fn concerned(&self) -> Concerned {
        Concerned::Revision(self.revision.clone())
    }

    fn is_patient(&self) -> bool {
        true
    }

    async fn make(&self, transaction: &mut Transaction<'static, Sqlite>) -> Result<()> {
        let (facts, mut result) = (self.facts, self.result.clone());
        // Compared here, so that no change can come between the comparison and the result.
        let now = settings::load(transaction).await?;
        if now.permissions != self.settings.permissions {
            let message = "the permissions have changed during the run, so nothing was stored";
            return Err(StoreError::Refused(message.into()));
        }
        if result.permissions != now.permissions.fingerprint(facts.stage()) {
            let message = "the result does not name the permissions of its stage";
            return Err(StoreError::Refused(message.into()));
        }
        result.is_final &= now.number == self.settings.number;
        let revision = known_revision(transaction, self.revision).await?;
        let stage = facts.stage();
        let result = insert_result(transaction, revision, stage, 0, &result, None).await?;
        let Some(result) = result else {
            return Ok(());
        };
        for hash in facts.sets().keys() {
            let set = set_no(transaction, hash).await?;
            let set = set.ok_or_else(|| StoreError::Refused(format!("the set {hash} is gone")))?;
            sqlx::query("INSERT INTO result_set (result_no, set_no) VALUES (?, ?)")
                .bind(result)
                .bind(set)
                .execute(&mut **transaction)
                .await?;
        }
        Ok(())
    }
}

async fn publish(
    project: &Project,
    revision: &RevisionId,
    result: &StageResult,
    facts: &CheckedFacts,
    settings: &Settings,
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
        let mut transaction = project.write_patiently().await?;
        for (_, set) in &new {
            insert_entities(&mut transaction, set).await?;
        }
        transaction.commit().await?;
    }
    for (hash, set) in new {
        let mut transaction = project.write_patiently().await?;
        if set_no(&mut transaction, hash).await?.is_none() {
            let numbers = &mut Numbers::default();
            insert_set(&mut transaction, facts, hash, set, numbers).await?;
        }
        transaction.commit().await?;
    }

    let publish = Publish {
        revision,
        result,
        facts,
        settings,
    };
    change(project, &publish).await
}

pub(crate) async fn load_result(
    connection: &mut SqliteConnection,
    revision: i64,
    stage: Stage,
    space: i64,
) -> Result<Option<(i64, StageResult)>> {
    let row = sqlx::query(
        "SELECT result_no, numbers, input, code, texts, final, coverage, permissions, outdated \
         FROM result \
         WHERE revision_no = ? AND stage = ? AND space_no = ?",
    )
    .bind(revision)
    .bind(stage_no(stage))
    .bind(space)
    .fetch_optional(connection)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let coverage = serde_json::from_str(row.try_get(6)?)
        .map_err(|error| StoreError::Damaged(format!("the coverage of a result: {error}")))?;
    let result = StageResult {
        input: StageInput {
            numbers: row.try_get(1)?,
            hash: hex(row.try_get(2)?),
        },
        code: row.try_get::<Option<&[u8]>, _>(3)?.map(hex),
        texts: row.try_get::<Option<&[u8]>, _>(4)?.map(hex),
        is_final: row.try_get(5)?,
        outdated: row.try_get(8)?,
        permissions: row.try_get::<Option<&[u8]>, _>(7)?.map(hex),
        coverage,
    };
    Ok(Some((row.try_get(0)?, result)))
}

struct TakeOver<'a> {
    revision: &'a RevisionId,
    stage: Stage,
    input: &'a StageInput,
    code: &'a str,
}

#[async_trait]
impl Change for TakeOver<'_> {
    type Out = bool;

    fn concerned(&self) -> Concerned {
        Concerned::Revision(self.revision.clone())
    }

    fn is_patient(&self) -> bool {
        true
    }

    async fn make(&self, transaction: &mut Transaction<'static, Sqlite>) -> Result<bool> {
        let (stage, input, code) = (self.stage, self.input, self.code);
        let revision = known_revision(transaction, self.revision).await?;
        let permissions = settings::load(transaction).await?.permissions;
        let permissions = permissions.fingerprint(stage);
        let permissions = permissions.as_deref().map(bytes).transpose()?;
        let sql = "SELECT revision_no, run_no FROM result \
                   WHERE input = ? AND stage = ? AND numbers = ? AND code = ? AND final = 1 \
                   AND permissions = ? \
                   ORDER BY run_no DESC LIMIT 1";
        let from: Option<(i64, i64)> = sqlx::query_as(sql)
            .bind(bytes(&input.hash)?)
            .bind(stage_no(stage))
            .bind(&input.numbers)
            .bind(bytes(code)?)
            .bind(permissions)
            .fetch_optional(&mut **transaction)
            .await?;
        let Some((from, run)) = from else {
            return Ok(false);
        };
        let Some((old, mut result)) = load_result(transaction, from, stage, 0).await? else {
            return Ok(false);
        };
        // The caller has just compared the input.
        result.outdated = false;
        if from == revision {
            forget_attempt(transaction, revision, stage).await?;
            return Ok(true);
        }
        let new = insert_result(transaction, revision, stage, 0, &result, Some(run)).await?;
        let Some(new) = new else { return Ok(false) };
        let sql = "INSERT INTO result_set (result_no, set_no) \
                   SELECT ?, set_no FROM result_set WHERE result_no = ?";
        sqlx::query(sql)
            .bind(new)
            .bind(old)
            .execute(&mut **transaction)
            .await?;
        Ok(true)
    }
}

#[async_trait]
impl SyncStore for SqliteStore {
    async fn lead(&self, scope: &TenantScope) -> StoreResult<Option<Lead>> {
        match self.project(scope, false).await {
            Err(StoreError::UnknownProject) => Ok(None),
            project => Ok(runs::lead(project?)?),
        }
    }

    async fn recover(&self, scope: &TenantScope) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(runs::recover(&project).await?)
    }

    async fn release(&self, scope: &TenantScope) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(runs::release(&project).await?)
    }

    async fn watch(&self, scope: &TenantScope) -> StoreResult<Box<dyn Watch>> {
        let project = self.project(scope, false).await?;
        Ok(runs::watch(project).await?)
    }

    async fn due(&self, scope: &TenantScope) -> StoreResult<Due> {
        let project = self.project(scope, false).await?;
        Ok(runs::due(&project).await?)
    }

    async fn request(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
    ) -> StoreResult<RevisionId> {
        let project = self.project(scope, false).await?;
        Ok(runs::request(&project, reference).await?)
    }

    async fn attempt(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
    ) -> StoreResult<Option<Attempt>> {
        let project = self.project(scope, false).await?;
        Ok(runs::attempt_of(&project, revision, stage).await?)
    }

    async fn begin(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
        input: &str,
    ) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(runs::begin(&project, revision, stage, input).await?)
    }

    async fn fail(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
        input: Option<&str>,
        reason: &str,
    ) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(runs::fail(&project, revision, stage, input, reason).await?)
    }

    async fn finish(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        stage: Stage,
    ) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(runs::finish(&project, revision, stage).await?)
    }

    async fn mark_outdated(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        outdated: bool,
    ) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(runs::mark_outdated(&project, revision, outdated).await?)
    }

    async fn empty_log(&self, scope: &TenantScope, wait: Duration) -> StoreResult<Log> {
        let project = self.project(scope, false).await?;
        Ok(runs::empty_log(&project, wait).await?)
    }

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
            let found = load_result(&mut transaction, number, stage, 0).await?;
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
        settings: &Settings,
    ) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(publish(&project, revision, result, facts, settings).await?)
    }

    async fn settings(&self, scope: &TenantScope) -> StoreResult<Settings> {
        let project = self.project(scope, false).await?;
        let mut transaction = project.read().await?;
        Ok(settings::load(&mut transaction).await?)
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
        let take_over = TakeOver {
            revision,
            stage,
            input,
            code,
        };
        Ok(change(&project, &take_over).await?)
    }

    async fn vector_result(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        space: &SpaceId,
    ) -> StoreResult<Option<StageResult>> {
        let project = self.project(scope, false).await?;
        Ok(vectors::result(&project, revision, space).await?)
    }

    async fn publish_vectors(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        space: &SpaceId,
        result: &StageResult,
    ) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(vectors::publish(&project, revision, space, result).await?)
    }

    async fn enable_model(
        &self,
        scope: &TenantScope,
        embedder: &dyn EmbeddingProvider,
    ) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(vectors::enable(&project, embedder).await?)
    }

    async fn activate_model(&self, scope: &TenantScope, space: &SpaceId) -> StoreResult<()> {
        let project = self.project(scope, false).await?;
        Ok(vectors::activate(&project, space).await?)
    }

    async fn models(&self, scope: &TenantScope) -> StoreResult<Vec<SpaceStatus>> {
        let project = self.project(scope, false).await?;
        Ok(vectors::models(&project).await?)
    }

    async fn truncated_chunks(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        space: &SpaceId,
    ) -> StoreResult<Vec<ChunkId>> {
        let project = self.project(scope, false).await?;
        Ok(vectors::truncated_chunks(&project, revision, space).await?)
    }
}
