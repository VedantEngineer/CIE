//! Finds entities and files of one revision by name (ADR 0020).

use crate::graph::{GraphError, PostgresGraphStore, Result, parse_entity_kind};
use crate::{load_full_manifest, parse_readiness, state};
use async_trait::async_trait;
use cie_core::{
    ArtifactId, EntityKey, EntityKind, ReadinessLevel, RevisionId, RevisionRef, SourceSpan,
    TenantScope,
};
use sqlx::Row;
use sqlx::postgres::PgRow;
use std::collections::{BTreeMap, BTreeSet};

/// More entities of one name than this are not ranked.
const MAX_SAME_NAME: i64 = 1_000;

/// How well a name fits a query, best first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum NameMatch {
    /// The whole qualified name.
    Exact,
    /// The end of the qualified name, or the declared name.
    End,
    /// All parts of the query in this order, with others between them.
    Parts,
    /// Similar spelling.
    Similar,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EntityInfo {
    pub key: EntityKey,
    pub kind: EntityKind,
    pub name: String,
    pub qualified_name: String,
    /// Path and content hash of the file, for an entity with a location.
    pub path: Option<String>,
    pub content_hash: Option<String>,
    pub location: Option<SourceSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathInfo {
    pub path: String,
    pub artifact_id: ArtifactId,
    pub content_hash: String,
}

const ENTITY: &str = "\
SELECT e.entity_key, e.kind, e.name, e.qualified_name, a.path, a.content_hash, \
       v.artifact_id, v.start_byte, v.end_byte, v.start_line, v.start_col, v.end_line, v.end_col \
FROM entity e \
JOIN entity_version v \
  ON v.tenant_id = e.tenant_id AND v.project_id = e.project_id AND v.entity_key = e.entity_key \
LEFT JOIN artifact a \
  ON a.tenant_id = v.tenant_id AND a.project_id = v.project_id AND a.artifact_id = v.artifact_id \
WHERE e.tenant_id = $1 AND e.project_id = $2 AND v.revision_id = $3";

fn entity(row: &PgRow) -> Result<EntityInfo> {
    let number = |at: usize| -> Result<Option<u32>> {
        Ok(row.try_get::<Option<i64>, _>(at)?.map(|value| value as u32))
    };
    let artifact: Option<String> = row.try_get(6)?;
    let location = match (artifact, number(7)?, number(8)?) {
        (Some(artifact), Some(start_byte), Some(end_byte)) => Some(SourceSpan {
            artifact_id: ArtifactId::from_raw(artifact),
            start_byte,
            end_byte,
            start_line: number(9)?.unwrap_or_default(),
            start_col: number(10)?.unwrap_or_default(),
            end_line: number(11)?.unwrap_or_default(),
            end_col: number(12)?.unwrap_or_default(),
        }),
        _ => None,
    };
    Ok(EntityInfo {
        key: EntityKey::from_raw(row.try_get::<String, _>(0)?),
        kind: parse_entity_kind(&row.try_get::<String, _>(1)?),
        name: row.try_get(2)?,
        qualified_name: row.try_get(3)?,
        path: row.try_get(4)?,
        content_hash: row.try_get(5)?,
        location,
    })
}

fn rank(query: &str, info: &EntityInfo) -> Option<NameMatch> {
    let name = info.qualified_name.as_str();
    if name == query {
        return Some(NameMatch::Exact);
    }
    let before = name.strip_suffix(query);
    if info.name == query || before.is_some_and(|before| before.ends_with("::")) {
        return Some(NameMatch::End);
    }
    let mut parts = name.split("::");
    let in_order = query
        .split("::")
        .all(|wanted| parts.any(|part| part == wanted));
    in_order.then_some(NameMatch::Parts)
}

/// Makes `text` match only itself in `LIKE`.
fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Names and files of one revision, read in one state of the database.
#[async_trait]
pub trait GraphNames: Send {
    /// Entities with this declared name or this qualified name, at most `limit`.
    async fn named(
        &mut self,
        name: &str,
        qualified_name: &str,
        limit: usize,
    ) -> Result<Vec<EntityInfo>>;

    async fn qualified_names(&mut self) -> Result<Vec<(EntityKey, String)>>;

    /// In no particular order. Unknown keys are left out.
    async fn entity_infos(&mut self, keys: &[EntityKey]) -> Result<Vec<EntityInfo>>;

    async fn paths(&mut self) -> Result<Vec<PathInfo>>;
}

/// Entities named `query`, a name or a path such as `WalkDir::new`. Similar names are
/// returned only when nothing has that name.
pub async fn find_entities(
    names: &mut dyn GraphNames,
    query: &str,
    limit: usize,
) -> Result<Vec<(NameMatch, EntityInfo)>> {
    let last = query.rsplit("::").next().unwrap_or(query);
    let same = names.named(last, query, MAX_SAME_NAME as usize).await?;
    let found: Vec<_> = same
        .into_iter()
        .filter_map(|info| Some((rank(query, &info)?, info)))
        .collect();
    if !found.is_empty() {
        return Ok(best(found, limit));
    }
    let query = trigrams(query);
    let mut similar: Vec<(f32, String, EntityKey)> = names
        .qualified_names()
        .await?
        .into_iter()
        .map(|(key, name)| (similarity(&query, &trigrams(&name)), name, key))
        .filter(|(similarity, ..)| *similarity >= MIN_SIMILARITY)
        .collect();
    similar.sort_by(|a, b| {
        let by_name = || (&a.1, &a.2).cmp(&(&b.1, &b.2));
        b.0.total_cmp(&a.0).then_with(by_name)
    });
    similar.truncate(limit);
    let keys: Vec<EntityKey> = similar.into_iter().map(|(.., key)| key).collect();
    let infos = names.entity_infos(&keys).await?;
    let mut infos: BTreeMap<EntityKey, EntityInfo> = infos
        .into_iter()
        .map(|info| (info.key.clone(), info))
        .collect();
    let in_order = keys.iter().filter_map(|key| infos.remove(key));
    Ok(in_order.map(|info| (NameMatch::Similar, info)).collect())
}

fn best(mut found: Vec<(NameMatch, EntityInfo)>, limit: usize) -> Vec<(NameMatch, EntityInfo)> {
    found.sort_by(|(rank_a, a), (rank_b, b)| {
        let order = |rank, info: &EntityInfo| (rank, info.qualified_name.len());
        let names = (&a.qualified_name, &a.key).cmp(&(&b.qualified_name, &b.key));
        order(*rank_a, a).cmp(&order(*rank_b, b)).then(names)
    });
    found.truncate(limit);
    found
}

/// Files whose path contains `query`: the same path first, then paths that end with it,
/// then the shortest.
pub async fn find_paths(
    names: &mut dyn GraphNames,
    query: &str,
    limit: usize,
) -> Result<Vec<PathInfo>> {
    let mut found = names.paths().await?;
    found.retain(|info| info.path.contains(query));
    found.sort_by_key(|info| {
        let before = info.path.strip_suffix(query);
        let whole_name = before.is_some_and(|b| b.is_empty() || b.ends_with('/'));
        (!whole_name, info.path.len(), info.path.clone())
    });
    found.truncate(limit);
    Ok(found)
}

const MIN_SIMILARITY: f32 = 0.3;

/// Pieces of three characters, as PostgreSQL's `pg_trgm` cuts them: every word of letters
/// and digits in lower case, with two spaces in front and one behind. Characters that are
/// numbers but no digits (`½`) and marks that Unicode does not call letters are counted
/// differently there.
fn trigrams(text: &str) -> BTreeSet<[char; 3]> {
    // One character for each, as there: `İ` stays one letter, and `Σ` becomes `σ` at the end.
    let lower = |c: char| c.to_lowercase().next().unwrap_or(c);
    let text: String = text.chars().map(lower).collect();
    let mut out = BTreeSet::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        if word.is_empty() {
            continue;
        }
        let padded: Vec<char> = "  ".chars().chain(word.chars()).chain([' ']).collect();
        out.extend(
            padded
                .windows(3)
                .map(|piece| [piece[0], piece[1], piece[2]]),
        );
    }
    out
}

fn similarity(a: &BTreeSet<[char; 3]>, b: &BTreeSet<[char; 3]>) -> f32 {
    let common = a.intersection(b).count();
    let all = a.len() + b.len() - common;
    if all == 0 {
        0.0
    } else {
        common as f32 / all as f32
    }
}

impl PostgresGraphStore {
    /// The revision a reference stands for now, with its readiness. A query resolves
    /// its reference once and then uses the identifier.
    pub async fn resolve_revision(
        &self,
        scope: &TenantScope,
        reference: &RevisionRef,
    ) -> Result<Option<(RevisionId, ReadinessLevel)>> {
        let row = sqlx::query(
            "SELECT revision_id, readiness FROM revision \
             WHERE tenant_id = $1 AND project_id = $2 AND revision_ref = $3 \
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(reference.to_string())
        .fetch_optional(self.pool())
        .await?;
        let Some(row) = row else { return Ok(None) };
        let id = RevisionId::from_raw(row.try_get::<String, _>(0)?);
        let readiness = parse_readiness(&row.try_get::<String, _>(1)?);
        Ok(Some((id, readiness)))
    }

    /// Entities named `query`, a name or a path such as `WalkDir::new`. Similar names
    /// are returned only when nothing has that name.
    pub async fn find_entities(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(NameMatch, EntityInfo)>> {
        let mut connection = self.pool().acquire().await?;
        state::ensure_current(&mut connection, scope, revision).await?;
        let last = query.rsplit("::").next().unwrap_or(query);
        // The qualified name finds what has no `::`, such as a package or a section.
        let sql = format!("{ENTITY} AND (e.name = $4 OR e.qualified_name = $5) LIMIT $6");
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(scope.tenant_id.as_str())
            .bind(scope.project_id.as_str())
            .bind(revision.as_str())
            .bind(last)
            .bind(query)
            .bind(MAX_SAME_NAME)
            .fetch_all(&mut *connection)
            .await?;
        let mut found = Vec::new();
        for row in &rows {
            let info = entity(row)?;
            if let Some(rank) = rank(query, &info) {
                found.push((rank, info));
            }
        }
        if found.is_empty() {
            let sql = format!(
                "{ENTITY} AND e.qualified_name % $4 \
                 ORDER BY similarity(e.qualified_name, $4) DESC, e.qualified_name, \
                 e.entity_key COLLATE \"C\" LIMIT $5"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(scope.tenant_id.as_str())
                .bind(scope.project_id.as_str())
                .bind(revision.as_str())
                .bind(query)
                .bind(limit as i64)
                .fetch_all(&mut *connection)
                .await?;
            let similar = rows
                .iter()
                .map(|row| Ok((NameMatch::Similar, entity(row)?)));
            return similar.collect();
        }
        found.sort_by(|(rank_a, a), (rank_b, b)| {
            let length = |info: &EntityInfo| info.qualified_name.len();
            (rank_a, length(a), &a.qualified_name).cmp(&(rank_b, length(b), &b.qualified_name))
        });
        found.truncate(limit);
        Ok(found)
    }

    /// Entities by key, in no particular order. Unknown keys are left out.
    pub async fn entity_infos(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        keys: &[EntityKey],
    ) -> Result<Vec<EntityInfo>> {
        let mut connection = self.pool().acquire().await?;
        state::ensure_current(&mut connection, scope, revision).await?;
        let sql = format!("{ENTITY} AND e.entity_key = ANY($4)");
        let keys: Vec<&str> = keys.iter().map(EntityKey::as_str).collect();
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(scope.tenant_id.as_str())
            .bind(scope.project_id.as_str())
            .bind(revision.as_str())
            .bind(keys)
            .fetch_all(&mut *connection)
            .await?;
        rows.iter().map(entity).collect()
    }

    /// Files whose path contains `query`: the same path first, then paths that end
    /// with it, then the shortest.
    pub async fn find_paths(
        &self,
        scope: &TenantScope,
        revision: &RevisionId,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PathInfo>> {
        let mut connection = self.pool().acquire().await?;
        state::ensure_current(&mut connection, scope, revision).await?;
        let rows = sqlx::query(
            "SELECT path, artifact_id, content_hash FROM artifact \
             WHERE tenant_id = $1 AND project_id = $2 AND path LIKE $3",
        )
        .bind(scope.tenant_id.as_str())
        .bind(scope.project_id.as_str())
        .bind(format!("%{}%", escape_like(query)))
        .fetch_all(&mut *connection)
        .await?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let manifest = load_full_manifest(&mut connection, scope, revision)
            .await
            .map_err(|error| GraphError::Storage(error.to_string()))?;
        let mut found = Vec::new();
        for row in rows {
            let info = PathInfo {
                path: row.try_get(0)?,
                artifact_id: ArtifactId::from_raw(row.try_get::<String, _>(1)?),
                content_hash: row.try_get(2)?,
            };
            let at_revision = manifest.get(&info.path);
            if at_revision.is_some_and(|entry| entry.content_hash == info.content_hash) {
                found.push(info);
            }
        }
        found.sort_by_key(|info| {
            let before = info.path.strip_suffix(query);
            let whole_name = before.is_some_and(|b| b.is_empty() || b.ends_with('/'));
            (!whole_name, info.path.len(), info.path.clone())
        });
        found.truncate(limit);
        Ok(found)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers of `similarity` of pg_trgm in PostgreSQL 16, recorded in Phase 5.
    #[test]
    fn similar_names_are_those_of_pg_trgm() {
        for (a, b, expected) in [
            ("open_gate", "k::open_gate", 0.8333333),
            ("open_gat", "k::open_gate", 0.61538464),
            ("opengate", "k::open_gate", 0.5),
            ("__init__", "init", 1.0),
            ("WalkDir::new", "walkdir::WalkDir::new", 1.0),
            ("walkdir::walkdir::new", "walkdir::WalkDir::new", 1.0),
            ("WalkDri", "walkdir::WalkDir", 0.45454547),
            ("HTTPServer2", "k::HttpServer", 0.6666667),
            ("utf8", "k::utf8_to_utf16", 0.3846154),
            ("r2", "k::r2::R2", 0.6),
            ("x", "k::x::X", 0.5),
            ("größe", "k::Größe", 0.75),
            ("GRÖSSE", "k::Größe", 0.25),
            ("ÉCOLE", "école::École", 1.0),
            ("название", "k::Название", 0.8181818),
            ("ИМЯ", "имя", 1.0),
            ("変数", "k::変数名", 0.2857143),
            ("İstanbul", "istanbul", 1.0),
            ("ΣΑΣ", "σας", 0.33333334),
            ("ß", "ẞ", 1.0),
            ("a", "b", 0.0),
            ("::", "k::a", 0.0),
            ("_", "_", 0.0),
            ("", "", 0.0),
            ("docs/guide.md#Guide", "docs/guide.md#Guides", 0.875),
            ("pkg:cargo/serde@1.0.2", "pkg:cargo/serde", 0.72727275),
            ("e\u{301}cole", "école", 0.3),
            ("aaaa", "aaaaaa", 1.0),
            ("l'ami", "lami", 0.375),
            ("x٣", "k::x٣y", 0.2857143),
            ("naïve_Ñandú9", "k::NAÏVE", 0.4),
        ] {
            let found = similarity(&trigrams(a), &trigrams(b));
            assert!((found - expected).abs() < 1e-6, "{a} {b}: {found}");
        }
    }
}
