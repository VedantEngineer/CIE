//! Guesses which entities of an older revision live on under another name (ADR 0023, section 2).
//!
//! The rule never ranks candidates: a pair needs exactly one on each side.

use cie_core::{Attributes, Entity, EntityKey, EntityKind, ProducerRef};
use std::collections::{BTreeMap, BTreeSet};

/// Raise it when the rule would find other pairs.
const RULE_NUMBER: &str = "1";

pub fn producer() -> ProducerRef {
    ProducerRef::new("cie-renames", RULE_NUMBER)
}

/// What stands directly in a module or type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Container {
    pub key: EntityKey,
    pub kind: EntityKind,
    pub qualified_name: String,
    /// Functions, tests, types and modules.
    pub items: Vec<EntityKey>,
}

/// One side of the search.
pub struct Side<'a> {
    /// Entities that the other side does not have.
    pub only: &'a [&'a Entity],
    /// All modules and types that hold something.
    pub containers: &'a [Container],
}

/// What a pair has in common.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Code,
    /// So many of all items of the older one are in the newer one.
    Contents {
        items: usize,
        of: usize,
    },
    Surroundings,
}

impl Step {
    pub fn attributes(self) -> Attributes {
        let mut out = Attributes::new();
        let name = match self {
            Self::Code => "same_code",
            Self::Contents { items, of } => {
                out.insert("items".into(), items.into());
                out.insert("of".into(), of.into());
                "same_contents"
            }
            Self::Surroundings => "same_surroundings",
        };
        out.insert("step".into(), name.into());
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pair {
    pub older: EntityKey,
    pub newer: EntityKey,
    pub step: Step,
}

/// Packages, versions, dependencies and the repository take no part.
fn is_code(kind: &EntityKind) -> bool {
    matches!(kind, EntityKind::Function | EntityKind::Test) || is_container(kind)
}

fn is_container(kind: &EntityKind) -> bool {
    matches!(kind, EntityKind::Module | EntityKind::Type)
}

/// A header without the name that it declares.
fn nameless(entity: &Entity) -> Option<String> {
    let mut tokens: Vec<&str> = entity.signature.as_deref()?.split(' ').collect();
    let word = |token: &&str| {
        matches!(
            *token,
            "fn" | "struct" | "enum" | "union" | "trait" | "type"
        )
    };
    let name = tokens.iter().position(word)? + 1;
    (tokens.get(name) == Some(&entity.name.as_str())).then(|| {
        tokens.remove(name);
        tokens.join(" ")
    })
}

/// The one candidate of each side, where both have exactly one.
fn single<'a, K: Ord>(
    older: impl Iterator<Item = &'a Entity>,
    newer: impl Iterator<Item = &'a Entity>,
    key: impl Fn(bool, &'a Entity) -> Option<K>,
) -> Vec<(EntityKey, EntityKey)> {
    let mut found: BTreeMap<K, [Vec<&EntityKey>; 2]> = BTreeMap::new();
    let older = older.map(|entity| (false, entity));
    for (is_newer, entity) in older.chain(newer.map(|entity| (true, entity))) {
        if let Some(key) = key(is_newer, entity) {
            found.entry(key).or_default()[usize::from(is_newer)].push(&entity.key);
        }
    }
    let one = |sides: [Vec<&EntityKey>; 2]| match sides.each_ref().map(Vec::as_slice) {
        [[older], [newer]] => Some(((*older).clone(), (*newer).clone())),
        _ => None,
    };
    found.into_values().filter_map(one).collect()
}

struct Search<'a> {
    /// Those without a pair, on the older and on the newer side.
    left: [BTreeMap<&'a EntityKey, &'a Entity>; 2],
    /// Older to newer.
    pairs: BTreeMap<EntityKey, (EntityKey, Step)>,
}

impl Search<'_> {
    fn accept(&mut self, older: EntityKey, newer: EntityKey, step: Step) {
        self.left[0].remove(&older);
        self.left[1].remove(&newer);
        self.pairs.insert(older, (newer, step));
    }
}

/// How many modules and types an older container stands in.
fn depth(of: &EntityKey, parents: &BTreeMap<&EntityKey, &Container>) -> usize {
    let mut seen = BTreeSet::new();
    let mut at = of;
    while let Some(parent) = parents.get(at)
        && seen.insert(at)
    {
        at = &parent.key;
    }
    seen.len()
}

fn parents<'a>(containers: &'a [Container]) -> BTreeMap<&'a EntityKey, &'a Container> {
    let of = |container: &'a Container| container.items.iter().map(move |item| (item, container));
    containers.iter().flat_map(of).collect()
}

/// Sorted by the older entity.
pub fn renames(older: &Side, newer: &Side) -> Vec<Pair> {
    let left = |side: &Side<'_>| -> Vec<EntityKey> {
        side.only.iter().map(|entity| entity.key.clone()).collect()
    };
    let gone: BTreeSet<EntityKey> = left(older).into_iter().collect();
    let mut search = Search {
        left: [older, newer].map(|side| side.only.iter().map(|e| (&e.key, *e)).collect()),
        pairs: BTreeMap::new(),
    };

    let same_code = |_, entity: &Entity| {
        let body = entity.content_hash.clone()?;
        let takes_part = is_code(&entity.kind) || entity.kind == EntityKind::DocSection;
        let header = entity.signature.clone();
        takes_part.then(|| (entity.kind.clone(), entity.name.clone(), header, body))
    };
    let all = |side: usize| search.left[side].values().copied();
    for (older, newer) in single(all(0), all(1), same_code) {
        search.accept(older, newer, Step::Code);
    }

    let (old_parents, new_parents) = (parents(older.containers), parents(newer.containers));
    let mut levels: BTreeMap<usize, Vec<&Container>> = BTreeMap::new();
    for container in older.containers.iter().filter(|c| is_container(&c.kind)) {
        let depth = depth(&container.key, &old_parents);
        levels.entry(depth).or_default().push(container);
    }
    for containers in levels.values().rev() {
        let mut found: BTreeMap<EntityKey, Vec<(EntityKey, Step)>> = BTreeMap::new();
        for container in containers {
            if search.pairs.contains_key(&container.key) {
                continue;
            }
            let mut homes: BTreeMap<&EntityKey, usize> = BTreeMap::new();
            for item in &container.items {
                let to = search.pairs.get(item).map(|(newer, _)| newer);
                let home = to.and_then(|newer| new_parents.get(newer));
                if let Some(home) = home.filter(|home| home.kind == container.kind) {
                    *homes.entry(&home.key).or_default() += 1;
                }
            }
            let of = container.items.len();
            let most = homes.into_iter().find(|(_, items)| items * 2 > of);
            if let Some((home, items)) = most
                && search.left[1].contains_key(home)
            {
                let step = Step::Contents { items, of };
                let candidates = found.entry(home.clone()).or_default();
                candidates.push((container.key.clone(), step));
            }
        }
        for (newer, mut candidates) in found {
            if let (1, Some((older, step))) = (candidates.len(), candidates.pop()) {
                search.accept(older, newer, step);
            }
        }
    }

    let in_newer: BTreeMap<&EntityKey, &Container> =
        newer.containers.iter().map(|c| (&c.key, c)).collect();
    for container in levels.values().flatten() {
        let itself = (!gone.contains(&container.key)).then_some(&container.key);
        let partner = search.pairs.get(&container.key).map(|(newer, _)| newer);
        let homes = itself.into_iter().chain(partner);
        let homes: Vec<&Container> = homes.filter_map(|key| in_newer.get(key).copied()).collect();
        let is_known = |kind: &EntityKind| is_code(kind);
        // The name within the container, such as `<Display>::fmt`.
        let local = |is_newer: bool, entity: &Entity| {
            let parent = match is_newer {
                false => &old_parents,
                true => &new_parents,
            };
            let name = entity.qualified_name.as_str();
            let outer = parent.get(&entity.key).map(|p| p.qualified_name.as_str());
            let inner = outer.and_then(|outer| name.strip_prefix(outer));
            inner.unwrap_or(name).to_owned()
        };
        let same_name = |is_newer, entity: &Entity| {
            let key = (
                entity.kind.clone(),
                entity.signature.clone(),
                local(is_newer, entity),
            );
            is_known(&entity.kind).then_some(key)
        };
        let same_body = |_, entity: &Entity| {
            let body = entity.content_hash.clone()?;
            is_known(&entity.kind).then_some((entity.kind.clone(), body, nameless(entity)?))
        };
        for is_by_name in [true, false] {
            let old = container.items.iter();
            let old = old.filter_map(|item| search.left[0].get(item).copied());
            let new = homes.iter().flat_map(|home| &home.items);
            let new = new.filter_map(|item| search.left[1].get(item).copied());
            let pairs = match is_by_name {
                true => single(old, new, same_name),
                false => single(old, new, same_body),
            };
            for (older, newer) in pairs {
                search.accept(older, newer, Step::Surroundings);
            }
        }
    }
    let pair = |(older, (newer, step))| Pair { older, newer, step };
    search.pairs.into_iter().map(pair).collect()
}
