//! Finds entities and files of one revision by name (ADR 0020).

use crate::graph::Result;
use async_trait::async_trait;
use cie_core::{ArtifactId, EntityKey, EntityKind, SourceSpan};
use std::collections::{BTreeMap, BTreeSet};

/// More entities of one name than this are not ranked.
const MAX_SAME_NAME: usize = 1_000;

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
    let same = names.named(last, query, MAX_SAME_NAME).await?;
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

/// Pieces of three characters, as `pg_trgm` cuts them: every word of letters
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Answers of `similarity` of pg_trgm 1.6, recorded in Phase 5.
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
