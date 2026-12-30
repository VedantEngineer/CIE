//! Cuts a file along its entities and headings.

use cie_core::ids::derive_chunk_id;
use cie_core::syntax::DocComment;
use cie_core::{ArtifactId, ChunkId, Entity, EntityKey, EntityKind};
use std::collections::BTreeMap;

/// Part of every `ChunkId`. Raise it when the same file would be cut differently or a
/// chunk would be indexed with other text.
pub const CHUNKER_VERSION: &str = "1";

pub const MAX_CHUNK_BYTES: usize = 2_000;

/// A gap between entities with fewer words than this holds no more than brackets,
/// attributes or an `impl` line.
const MIN_GAP_WORDS: usize = 6;

pub struct SourceFile<'a> {
    pub artifact_id: &'a ArtifactId,
    pub content_hash: &'a str,
    pub text: &'a str,
    /// Entities located in this file, in any order.
    pub entities: &'a [&'a Entity],
    pub docs: &'a [DocComment],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub id: ChunkId,
    pub artifact_id: ArtifactId,
    pub content_hash: String,
    pub entity: EntityKey,
    pub start_byte: u32,
    pub end_byte: u32,
    /// What is searched: the path within the file, then the text. It depends on the
    /// content only, as the identifier does.
    pub indexed_text: String,
}

struct Span<'a> {
    entity: &'a Entity,
    /// With the documentation comment.
    start: usize,
    end: usize,
}

pub fn chunk_file(file: &SourceFile) -> Vec<Chunk> {
    let docs: BTreeMap<&EntityKey, &DocComment> =
        file.docs.iter().map(|doc| (&doc.entity, doc)).collect();
    let mut spans: Vec<Span> = file
        .entities
        .iter()
        // The section of a comment on an item is part of the chunk of that item.
        .filter(|e| !is_item_comment(e, file))
        .filter_map(|entity| {
            let location = entity.location.as_ref()?;
            let (mut start, end) = (location.start_byte as usize, location.end_byte as usize);
            if let Some(doc) = docs.get(&entity.key) {
                start = start.min(doc.start_byte as usize);
            }
            file.text.get(start..end)?;
            Some(Span { entity, start, end })
        })
        .collect();
    // Outer entities first; a comment before the module that starts at the same place.
    spans.sort_by(|a, b| {
        let order = |s: &Span| (s.start, std::cmp::Reverse(s.end));
        order(a)
            .cmp(&order(b))
            .then_with(|| a.entity.qualified_name.cmp(&b.entity.qualified_name))
    });

    // The module that the whole file is; names below are relative to it.
    let base = spans
        .iter()
        .find(|s| s.entity.kind == EntityKind::Module && s.end == file.text.len())
        .map_or("", |s| s.entity.qualified_name.as_str());
    let mut chunks = Vec::new();
    for (at, span) in spans.iter().enumerate() {
        // Entities that start inside this one, without those inside of them.
        let mut position = span.start;
        let mut gaps = Vec::new();
        let inside = spans[at + 1..].iter().take_while(|s| s.start < span.end);
        for child in inside {
            if child.start >= position {
                gaps.push((position, child.start));
            }
            position = position.max(child.end.min(span.end));
        }
        let whole = gaps.is_empty() && position == span.start;
        gaps.push((position, span.end));
        let container = container(span.entity, base);
        for (start, end) in gaps {
            let words = file.text[start..end].split_whitespace().count();
            if !whole && words < MIN_GAP_WORDS {
                continue;
            }
            for (start, end) in split(file.text, start, end) {
                let text = &file.text[start..end];
                chunks.push(Chunk {
                    id: derive_chunk_id(
                        file.content_hash,
                        start as u32,
                        end as u32,
                        CHUNKER_VERSION,
                    ),
                    artifact_id: file.artifact_id.clone(),
                    content_hash: file.content_hash.to_owned(),
                    entity: span.entity.key.clone(),
                    start_byte: start as u32,
                    end_byte: end as u32,
                    indexed_text: format!("{container}\n{text}"),
                });
            }
        }
    }
    // Two entities can have the same span; the first one stands for it.
    let mut seen = std::collections::BTreeSet::new();
    chunks.retain(|chunk| seen.insert(chunk.id.clone()));
    chunks
}

fn is_item_comment(entity: &Entity, file: &SourceFile) -> bool {
    let Some(location) = (entity.kind == EntityKind::DocSection)
        .then_some(entity.location.as_ref())
        .flatten()
    else {
        return false;
    };
    let doc = file
        .docs
        .iter()
        .find(|d| d.start_byte == location.start_byte);
    doc.is_some_and(|doc| {
        let documented = file.entities.iter().find(|e| e.key == doc.entity);
        documented.is_some_and(|e| e.kind != EntityKind::Module)
    })
}

/// Name within the file: the item path in code, the headings in a document.
fn container<'a>(entity: &'a Entity, base: &str) -> &'a str {
    let name = entity.qualified_name.as_str();
    if entity.kind == EntityKind::DocSection {
        return name.split_once('#').map_or("", |(_, headings)| headings);
    }
    let inner = name.strip_prefix(base).unwrap_or(name);
    inner.trim_start_matches("::")
}

/// Pieces of at most `MAX_CHUNK_BYTES` that cover `start..end` without surrounding
/// blank space. A cut is made at a blank line in the second half if there is one, else
/// at a line end, else between two characters.
fn split(text: &str, start: usize, end: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut at = start;
    while at < end {
        let rest = &text[at..end];
        at += rest.len() - rest.trim_start().len();
        let rest = &text[at..end];
        if rest.is_empty() {
            break;
        }
        let mut length = rest.len();
        if length > MAX_CHUNK_BYTES {
            let limit = (1..=MAX_CHUNK_BYTES)
                .rev()
                .find(|at| rest.is_char_boundary(*at))
                .unwrap_or(length);
            let head = &rest[..limit];
            let blank = head.rfind("\n\n").filter(|cut| *cut > limit / 2);
            length = blank
                .or(head.rfind('\n'))
                .filter(|cut| *cut > 0)
                .unwrap_or(limit);
        }
        out.push((at, at + rest[..length].trim_end().len()));
        at += length;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cie_core::{RevisionRange, SourceSpan};

    fn entity(text: &str, kind: EntityKind, name: &str, part: &str) -> Entity {
        let start = text.find(part).expect("part") as u32;
        Entity {
            key: EntityKey::from_raw(name),
            kind,
            name: name.into(),
            qualified_name: name.into(),
            symbol: None,
            location: Some(SourceSpan {
                artifact_id: ArtifactId::from_raw("a"),
                start_byte: start,
                end_byte: start + part.len() as u32,
                start_line: 1,
                start_col: 1,
                end_line: 1,
                end_col: 1,
            }),
            signature: None,
            content_hash: None,
            valid: RevisionRange::open_from(0),
        }
    }

    fn chunk(text: &str, entities: &[Entity], docs: &[DocComment]) -> Vec<(String, String)> {
        let entities: Vec<&Entity> = entities.iter().collect();
        let chunks = chunk_file(&SourceFile {
            artifact_id: &ArtifactId::from_raw("a"),
            content_hash: "h",
            text,
            entities: &entities,
            docs,
        });
        for chunk in &chunks {
            let own = &text[chunk.start_byte as usize..chunk.end_byte as usize];
            assert!(own.len() <= MAX_CHUNK_BYTES && chunk.indexed_text.ends_with(own));
        }
        let pairs = chunks
            .into_iter()
            .map(|c| (c.entity.to_string(), c.indexed_text));
        pairs.collect()
    }

    #[test]
    fn code_is_cut_along_entities_with_their_comments() {
        let text = "//! About m.\nuse a::b; use c::d; use e::f; const G: u8 = 1;\n\
                    /// Opens.\n#[inline]\nfn open() { fn inner() {} go() }\n\nimpl T {\n fn x() {}\n}\n";
        let doc = |entity: &str, part: &str| {
            let start = text.find(part).expect("part") as u32;
            DocComment {
                entity: EntityKey::from_raw(entity),
                start_byte: start,
                end_byte: start + part.len() as u32,
            }
        };
        use EntityKind::{DocSection, Function, Module};
        let entities = [
            entity(
                text,
                Function,
                "k::m::open",
                "fn open() { fn inner() {} go() }",
            ),
            entity(text, Function, "k::m::open::inner", "fn inner() {}"),
            entity(text, Function, "k::m::T::x", "fn x() {}"),
            entity(text, Module, "k::m", text),
            entity(text, DocSection, "k::m#docs", "//! About m."),
            entity(text, DocSection, "k::m::open#docs", "/// Opens."),
        ];
        let docs = [doc("k::m", "//! About m."), doc("k::m::open", "/// Opens.")];
        let pair = |entity: &str, text: &str| (entity.to_owned(), text.to_owned());
        assert_eq!(
            chunk(text, &entities, &docs),
            [
                pair("k::m", "\nuse a::b; use c::d; use e::f; const G: u8 = 1;"),
                pair("k::m#docs", "docs\n//! About m."),
                pair("k::m::open", "open\n/// Opens.\n#[inline]\nfn open() {"),
                pair("k::m::open::inner", "open::inner\nfn inner() {}"),
                pair("k::m::T::x", "T::x\nfn x() {}"),
            ]
        );
    }

    #[test]
    fn long_text_is_split_without_loss() {
        let line = "wörd ".repeat(50) + "\n";
        for text in [line.repeat(30), "é".repeat(5_000), (line + "\n").repeat(30)] {
            let entities = [entity(&text, EntityKind::DocSection, "a.md", &text)];
            let chunks = chunk(&text, &entities, &[]);
            assert!(chunks.len() > 2);
            let joined: String = chunks.iter().map(|(_, text)| text.as_str()).collect();
            let plain = |text: &str| text.split_whitespace().collect::<String>();
            assert_eq!(plain(&joined), plain(&text));
        }
    }
}
