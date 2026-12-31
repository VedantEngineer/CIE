//! Search of one revision by words and by vectors. The scores are computed in `cie-indexing`.

use crate::project::{hex, json};
use crate::snapshot::Snapshot;
use crate::{Result, StoreError};
use async_trait::async_trait;
use cie_core::{ArtifactId, ChunkId, EntityKey};
use cie_indexing::{
    ChunkStore, IndexingError, RevisionChunk, SpaceId, VectorSearch, Words, best_first,
    score_words, similarity, vectors_missing,
};
use futures_util::TryStreamExt;
use sqlx::Row;
use sqlx::sqlite::SqliteRow;
use std::collections::BTreeMap;

impl From<StoreError> for IndexingError {
    fn from(error: StoreError) -> Self {
        IndexingError::Storage(error.to_string())
    }
}

type Id = [u8; 32];

/// The sets in which a chunk may be found: not those of generated and vendored files.
type Places = BTreeMap<Id, Vec<i64>>;

fn note(places: &mut Places, row: &SqliteRow) -> Result<Id> {
    let id = row.try_get::<&[u8], _>("chunk_id")?;
    let id = Id::try_from(id).map_err(|_| StoreError::Damaged("a chunk identifier".into()))?;
    // From 4 on, a label says that the file is generated or vendored.
    if row.try_get::<i64, _>("label")? < 4 {
        let sets = places.entry(id).or_default();
        let set = row.try_get("set_no")?;
        if !sets.contains(&set) {
            sets.push(set);
        }
    }
    Ok(id)
}

/// Chunks given as pairs of a set and an identifier.
const DETAILS: &str = "\
SELECT c.chunk_id, a.id, e.key, t.hash, c.start_byte, c.end_byte FROM json_each(?) q \
CROSS JOIN set_chunk c ON c.set_no = q.value ->> 0 AND c.chunk_id = unhex(q.value ->> 1) \
JOIN fact_set f USING (set_no) JOIN artifact a USING (artifact_no) \
JOIN entity e USING (entity_no) JOIN text t USING (text_no)";

const CHUNKS: &str = "\
SELECT c.chunk_id, a.id, e.key, t.hash, c.start_byte, c.end_byte FROM set_chunk c \
JOIN fact_set f USING (set_no) JOIN artifact a USING (artifact_no) \
JOIN entity e USING (entity_no) JOIN text t USING (text_no) \
WHERE EXISTS (SELECT 1 FROM result_set l WHERE l.result_no = ? AND l.set_no = c.set_no) \
ORDER BY c.chunk_id, a.id";

fn chunk(row: &SqliteRow) -> Result<RevisionChunk> {
    Ok(RevisionChunk {
        id: ChunkId::from_raw(hex(row.try_get(0)?)),
        artifact_id: ArtifactId::from_raw(hex(row.try_get(1)?)),
        entity: EntityKey::from_raw(hex(row.try_get(2)?)),
        text: hex(row.try_get(3)?),
        start_byte: row.try_get(4)?,
        end_byte: row.try_get(5)?,
    })
}

impl Snapshot {
    /// Every chunk of the revision, also of generated and vendored files, in the order of
    /// their identifiers.
    pub async fn chunks(&mut self) -> Result<Vec<RevisionChunk>> {
        let rows = sqlx::query(CHUNKS)
            .bind(self.syntax)
            .fetch_all(&mut *self.transaction)
            .await?;
        rows.iter().map(chunk).collect()
    }

    /// The first `limit` of the ranked chunks. At equal scores the files are in the order of
    /// their identifiers.
    async fn details(
        &mut self,
        ranked: Vec<Id>,
        places: &Places,
        limit: usize,
    ) -> Result<Vec<RevisionChunk>> {
        // Every one of them is in some place, so this many are enough.
        let wanted: Vec<(i64, String)> = ranked
            .iter()
            .take(limit)
            .flat_map(|id| {
                places
                    .get(id)
                    .into_iter()
                    .flatten()
                    .map(|set| (*set, hex(id)))
            })
            .collect();
        let wanted = json(&wanted)?;
        let rows = sqlx::query(DETAILS)
            .bind(wanted)
            .fetch_all(&mut *self.transaction)
            .await?;
        let mut found: BTreeMap<String, Vec<RevisionChunk>> = BTreeMap::new();
        for row in &rows {
            let chunk = chunk(row)?;
            let same = found.entry(chunk.id.as_str().to_owned()).or_default();
            same.push(chunk);
        }
        let mut out = Vec::new();
        for id in ranked.iter().take(limit) {
            let mut same = found.remove(&hex(id)).unwrap_or_default();
            same.sort_by(|a, b| a.artifact_id.cmp(&b.artifact_id));
            out.extend(same);
        }
        out.truncate(limit);
        Ok(out)
    }

    async fn by_words(&mut self, question: &Words, limit: usize) -> Result<Vec<RevisionChunk>> {
        let sql = "SELECT count(DISTINCT c.chunk_id) FROM result_set l \
                   JOIN set_chunk c USING (set_no) WHERE l.result_no = ?";
        let total: i64 = sqlx::query_scalar(sql)
            .bind(self.syntax)
            .fetch_one(&mut *self.transaction)
            .await?;
        let words: Vec<&str> = question.0.iter().map(|(word, _)| word.as_str()).collect();
        let words = json(&words)?;
        let mut rows = sqlx::query(WITH_WORDS)
            .bind(words)
            .bind(self.syntax)
            .bind(self.revision_no)
            .fetch(&mut *self.transaction);
        let mut places = Places::new();
        let mut uses = Vec::new();
        while let Some(row) = rows.try_next().await? {
            let word = row.try_get::<i64, _>("word")? as usize;
            let weight = row.try_get::<f64, _>("weight")? as f32;
            uses.push((word, note(&mut places, &row)?, weight));
        }
        drop(rows);
        let mut scores = score_words(question, total as usize, &uses);
        scores.retain(|id, _| places.contains_key(id));
        self.details(best_first(scores), &places, limit).await
    }

    async fn by_vector(
        &mut self,
        space: &SpaceId,
        question: &[f32],
        limit: usize,
    ) -> Result<std::result::Result<Vec<RevisionChunk>, usize>> {
        let mut rows = sqlx::query(WITH_VECTORS)
            .bind(self.syntax)
            .bind(self.revision_no)
            .bind(&space.0)
            .fetch(&mut *self.transaction);
        let mut places = Places::new();
        let mut scores = BTreeMap::new();
        let mut missing = 0;
        while let Some(row) = rows.try_next().await? {
            let id = note(&mut places, &row)?;
            match row.try_get::<Option<&[u8]>, _>("vector")? {
                Some(vector) => {
                    scores.insert(id, similarity(question, numbers(vector)));
                }
                None => missing += 1,
            }
        }
        drop(rows);
        if missing > 0 {
            return Ok(Err(missing));
        }
        scores.retain(|id, _| places.contains_key(id));
        Ok(Ok(self.details(best_first(scores), &places, limit).await?))
    }

    /// The vector of each text of the revision in this space.
    pub async fn vectors(&mut self, space: &SpaceId) -> Result<BTreeMap<String, Vec<f32>>> {
        let sql = "SELECT DISTINCT t.hash, v.vector FROM result_set l \
                   JOIN set_chunk c USING (set_no) JOIN text t USING (text_no) \
                   JOIN text_vector v USING (text_no) JOIN embedding_space s USING (space_no) \
                   WHERE l.result_no = ? AND s.id = ?";
        let rows = sqlx::query(sql)
            .bind(self.syntax)
            .bind(&space.0)
            .fetch_all(&mut *self.transaction)
            .await?;
        let read = |row: &SqliteRow| {
            let vector = numbers(row.try_get(1)?).collect();
            Ok((hex(row.try_get(0)?), vector))
        };
        rows.iter().map(read).collect()
    }

    /// The words of these texts with their weights.
    pub async fn words(&mut self, texts: &[&str]) -> Result<BTreeMap<String, Words>> {
        let mut out = BTreeMap::new();
        for text in texts {
            let sql = "SELECT m.word, w.weight FROM text t JOIN text_word w USING (text_no) \
                       JOIN term m USING (term_no) WHERE t.hash = ? AND t.splitter = ? \
                       ORDER BY m.word";
            let rows = sqlx::query(sql)
                .bind(crate::project::bytes(text)?)
                .bind(cie_indexing::SPLITTER_NUMBER)
                .fetch_all(&mut *self.transaction)
                .await?;
            let read = |row: &SqliteRow| Ok((row.try_get(0)?, row.try_get::<f64, _>(1)? as f32));
            let words: Result<Vec<(String, f32)>> = rows.iter().map(read).collect();
            out.insert((*text).to_owned(), Words(words?));
        }
        Ok(out)
    }
}

/// The numbers of a stored vector.
fn numbers(vector: &[u8]) -> impl Iterator<Item = f32> + '_ {
    let (numbers, _) = vector.as_chunks::<4>();
    numbers.iter().map(|bytes| f32::from_le_bytes(*bytes))
}

/// From each word through the texts to the chunks. The joins are in a fixed order.
const WITH_WORDS: &str = "\
SELECT q.key AS word, w.weight, c.chunk_id, c.set_no, m.label \
FROM json_each(?1) q CROSS JOIN term t ON t.word = q.value \
CROSS JOIN text_word w ON w.term_no = t.term_no \
CROSS JOIN set_chunk c ON c.text_no = w.text_no \
CROSS JOIN result_set l ON l.result_no = ?2 AND l.set_no = c.set_no \
CROSS JOIN fact_set f ON f.set_no = c.set_no \
CROSS JOIN manifest m ON m.revision_no = ?3 AND m.artifact_no = f.artifact_no";

const WITH_VECTORS: &str = "\
SELECT c.chunk_id, c.set_no, m.label, v.vector FROM result_set l \
CROSS JOIN set_chunk c ON c.set_no = l.set_no \
CROSS JOIN fact_set f ON f.set_no = c.set_no \
CROSS JOIN manifest m ON m.revision_no = ?2 AND m.artifact_no = f.artifact_no \
LEFT JOIN text_vector v ON v.text_no = c.text_no \
AND v.space_no = (SELECT space_no FROM embedding_space WHERE id = ?3) \
WHERE l.result_no = ?1";

#[async_trait]
impl ChunkStore for Snapshot {
    async fn with_words(
        &mut self,
        question: &Words,
        limit: usize,
    ) -> cie_indexing::Result<Vec<RevisionChunk>> {
        Ok(self.by_words(question, limit).await?)
    }
}

#[async_trait]
impl VectorSearch for Snapshot {
    async fn nearest(
        &mut self,
        space: &SpaceId,
        question: &[f32],
        limit: usize,
    ) -> cie_indexing::Result<Vec<RevisionChunk>> {
        let found = self.by_vector(space, question, limit).await?;
        found.map_err(|missing| vectors_missing(space, missing))
    }
}
