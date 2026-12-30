//! Decides which code entities a section names, and how sure that is.

use crate::{DocumentContext, Mention, MentionForm, Section, producer};
use cie_core::ids::{canonical_evidence_ref, derive_evidence_id, derive_relationship_id};
use cie_core::{
    Attributes, Entity, EntityKey, EntityKind, Evidence, EvidenceGrade, EvidenceId, EvidenceMethod,
    EvidenceRef, ExtractionBatch, Relationship, RelationshipId, RelationshipKind, RevisionRange,
    SourceSpan,
};
use std::collections::BTreeMap;

/// More matches than this say nothing.
const MAX_MATCHES: usize = 5;

struct Named<'a> {
    entity: &'a Entity,
    /// Path as written in code: without trait segments and `cfg` suffixes.
    path: Vec<&'a str>,
}

/// The code entities of a revision by name, and the module of each file.
pub struct CodeIndex<'a> {
    by_name: BTreeMap<&'a str, Vec<Named<'a>>>,
    by_key: BTreeMap<&'a EntityKey, Vec<&'a str>>,
    files: BTreeMap<&'a str, &'a EntityKey>,
}

/// Splits at `::` outside of angle brackets.
fn segments(qualified: &str) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0usize, 0);
    let bytes = qualified.as_bytes();
    for (at, byte) in bytes.iter().enumerate() {
        match byte {
            b'<' => depth += 1,
            // `->` in a function type does not close anything.
            b'>' if at == 0 || bytes[at - 1] != b'-' => depth = depth.saturating_sub(1),
            b':' if depth == 0 && at >= start && bytes.get(at + 1) == Some(&b':') => {
                out.push(&qualified[start..at]);
                start = at + 2;
            }
            _ => {}
        }
    }
    out.push(&qualified[start..]);
    out
}

impl<'a> CodeIndex<'a> {
    /// `files` gives the module that each source file defines.
    pub fn new(
        entities: impl IntoIterator<Item = &'a Entity>,
        files: impl IntoIterator<Item = (&'a str, &'a EntityKey)>,
    ) -> Self {
        let mut by_name: BTreeMap<_, Vec<_>> = BTreeMap::new();
        let mut by_key = BTreeMap::new();
        for entity in entities {
            use EntityKind as K;
            if !matches!(entity.kind, K::Module | K::Type | K::Function | K::Test) {
                continue;
            }
            let mut path = segments(&entity.qualified_name);
            path.retain(|segment| !segment.starts_with('<'));
            // What follows the declared name only tells `cfg` variants apart.
            if let Some(last) = path.iter().rposition(|segment| *segment == entity.name) {
                path.truncate(last + 1);
            }
            by_key.insert(&entity.key, path.clone());
            let named = Named { entity, path };
            by_name.entry(entity.name.as_str()).or_default().push(named);
        }
        Self {
            by_name,
            by_key,
            files: files.into_iter().collect(),
        }
    }

    /// Entities whose path ends with `path`.
    fn ending_with(&self, path: &[&str], kind: Option<&EntityKind>) -> Vec<&'a EntityKey> {
        let Some(name) = path.last() else {
            return Vec::new();
        };
        let named = self.by_name.get(name).into_iter().flatten();
        named
            .filter(|n| n.path.ends_with(path) && kind.is_none_or(|kind| n.entity.kind == *kind))
            .map(|n| &n.entity.key)
            .collect()
    }

    /// Entities that `path` names if a module between the crate and the item
    /// re-exports the item.
    fn re_exported(&self, path: &[&str]) -> Vec<&'a EntityKey> {
        let (Some(name), Some(first)) = (path.last(), path.first()) else {
            return Vec::new();
        };
        let named = self.by_name.get(name).into_iter().flatten();
        named
            .filter(|n| {
                let mut rest = n.path.iter();
                n.path.first() == Some(first) && path.iter().all(|s| rest.any(|other| other == s))
            })
            .map(|n| &n.entity.key)
            .collect()
    }

    fn file(&self, section: &Section, path: &str) -> Option<&'a EntityKey> {
        let folder = section
            .path
            .rsplit_once('/')
            .map_or("", |(folder, _)| folder);
        let join = |base: &str| {
            let mut parts: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();
            for part in path.split('/') {
                match part {
                    "" | "." => {}
                    ".." => {
                        parts.pop()?;
                    }
                    part => parts.push(part),
                }
            }
            Some(parts.join("/"))
        };
        let found = |base| self.files.get(join(base)?.as_str()).copied();
        found(folder).or_else(|| found(""))
    }

    /// What a mention names, and the grade if that is exactly one entity.
    fn resolve(&self, section: &Section, mention: &Mention) -> (Vec<&'a EntityKey>, EvidenceGrade) {
        use EvidenceGrade::{Declared, Inferred};
        let text = mention.text.as_str();
        let nothing = (Vec::new(), Inferred);
        if text.contains("://") || text.starts_with("mailto:") {
            return nothing;
        }
        let (target, fragment) = match mention.form {
            MentionForm::Link => text.split_once('#').unwrap_or((text, "")),
            _ => (text, ""),
        };
        if target.is_empty() {
            // `#method.name` on the page of the documented type.
            let Some(own) = section
                .documents
                .as_ref()
                .and_then(|key| self.by_key.get(key))
            else {
                return nothing;
            };
            let Some(member) = member(fragment) else {
                return nothing;
            };
            for owner in (1..=own.len()).rev() {
                let mut path = own[..owner].to_vec();
                path.push(member);
                let found = self.ending_with(&path, None);
                if !found.is_empty() {
                    return (found, Declared);
                }
            }
            return nothing;
        }
        if let Some((mut path, kind)) = rustdoc_page(target) {
            let item = self.ending_with(&path, Some(&kind));
            return match member(fragment) {
                Some(member) if !fragment.starts_with("impl-") => {
                    path.push(member);
                    (self.ending_with(&path, None), Declared)
                }
                _ => (item, Declared),
            };
        }
        if !target.contains("::") && (target.contains('/') || target.ends_with(".rs")) {
            return (self.file(section, target).into_iter().collect(), Declared);
        }
        let Some(path) = rust_path(target) else {
            return nothing;
        };
        let found = self.ending_with(&path, None);
        if found.is_empty() && path.len() > 1 {
            return (self.re_exported(&path), Inferred);
        }
        let sure = mention.form == MentionForm::Link || path.len() > 1;
        (found, if sure { Declared } else { Inferred })
    }
}

/// `struct.Name.html`, with the folders before it.
fn rustdoc_page(target: &str) -> Option<(Vec<&str>, EntityKind)> {
    let mut path: Vec<&str> = target
        .split('/')
        .filter(|part| !matches!(*part, "" | "." | ".."))
        .collect();
    let mut page = path.pop()?.split('.');
    let kind = match page.next()? {
        "struct" | "enum" | "union" | "trait" | "type" => EntityKind::Type,
        "fn" => EntityKind::Function,
        _ => return None,
    };
    path.push(page.next()?);
    (page.next() == Some("html") && page.next().is_none()).then_some((path, kind))
}

/// The item a rustdoc fragment names: `method.name`, `name.v` or `name`.
fn member(fragment: &str) -> Option<&str> {
    let name = match fragment.split_once('.') {
        Some(("method" | "tymethod" | "fn" | "associatedtype", name)) => name,
        Some((name, "v" | "m" | "t")) => name,
        Some(_) => return None,
        None => fragment,
    };
    rust_path(name).filter(|path| path.len() == 1)?.pop()
}

/// The path in `Type::method(..)`, `.method()`, `fn@name` or `&crate::Type<T>`.
fn rust_path(text: &str) -> Option<Vec<&str>> {
    let text = text.trim().trim_start_matches(['&', '.']);
    let text = match text.split_once('@') {
        Some(("struct" | "enum" | "trait" | "type" | "fn" | "mod" | "method", rest)) => rest,
        Some(_) => return None,
        None => text,
    };
    let text = &text[..text.find(['(', '<', '!']).unwrap_or(text.len())];
    let mut path: Vec<&str> = text.split("::").collect();
    let is_name = |name: &&str| {
        let mut chars = name.chars();
        chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
            && chars.all(|c| c.is_alphanumeric() || c == '_')
    };
    if !path.iter().all(is_name) {
        return None;
    }
    let relative = |name: &&str| matches!(*name, "crate" | "self" | "super" | "Self");
    let skip = path.iter().take_while(|name| relative(name)).count();
    path.drain(..skip);
    (!path.is_empty()).then_some(path)
}

/// Section entities and their `DOCUMENTS` relationships to entities in `code`.
pub fn link(sections: &[Section], code: &CodeIndex, ctx: &DocumentContext) -> ExtractionBatch {
    let mut entities = BTreeMap::new();
    let mut links = Links {
        ctx,
        relationships: BTreeMap::new(),
        evidence: BTreeMap::new(),
    };
    for section in sections {
        let source = &section.entity.key;
        let Some(location) = &section.entity.location else {
            continue;
        };
        entities
            .entry(source.clone())
            .or_insert_with(|| section.entity.clone());
        if let Some(own) = &section.documents {
            let evidence = links.evidence(location.clone(), EvidenceGrade::Structural);
            links.add(source, own, &evidence, 1);
        }
        for mention in &section.mentions {
            let (mut found, mut grade) = code.resolve(section, mention);
            // A comment naming its own subject adds nothing.
            found.retain(|key| Some(*key) != section.documents.as_ref());
            if found.is_empty() || found.len() > MAX_MATCHES {
                continue;
            }
            if found.len() > 1 {
                grade = EvidenceGrade::Inferred;
            }
            let mut span = location.clone();
            span.start_byte = mention.start_byte as u32;
            span.end_byte = mention.end_byte as u32;
            let evidence = links.evidence(span, grade);
            for target in &found {
                links.add(source, target, &evidence, found.len());
            }
        }
    }
    ExtractionBatch {
        entities: entities.into_values().collect(),
        relationships: links.relationships.into_values().collect(),
        evidence: links.evidence.into_values().collect(),
    }
}

struct Links<'a> {
    ctx: &'a DocumentContext,
    relationships: BTreeMap<RelationshipId, Relationship>,
    evidence: BTreeMap<EvidenceId, Evidence>,
}

impl Links<'_> {
    fn evidence(&mut self, span: SourceSpan, grade: EvidenceGrade) -> EvidenceId {
        let producer = producer();
        let reference = EvidenceRef::SourceSpan { span };
        let locator = canonical_evidence_ref(&reference);
        let id = derive_evidence_id(
            &producer.name,
            &producer.version,
            &self.ctx.revision,
            &locator,
        );
        let method = match grade {
            EvidenceGrade::Structural => EvidenceMethod::SyntaxTree,
            EvidenceGrade::Inferred => EvidenceMethod::Heuristic,
            _ => EvidenceMethod::DocumentReference,
        };
        self.evidence.entry(id.clone()).or_insert(Evidence {
            id: id.clone(),
            method,
            static_grade: Some(grade),
            confidence: None,
            producer,
            revision: self.ctx.revision.clone(),
            reference,
        });
        id
    }

    fn add(&mut self, source: &EntityKey, target: &EntityKey, evidence: &EvidenceId, of: usize) {
        let kind = RelationshipKind::Documents;
        let id = derive_relationship_id(kind.as_str(), source, target, None);
        let mut attrs = Attributes::new();
        if of > 1 {
            attrs.insert("ambiguous".to_owned(), true.into());
            attrs.insert("candidates".to_owned(), of.into());
        }
        let found = self
            .relationships
            .entry(id.clone())
            .or_insert_with(|| Relationship {
                id,
                kind,
                source: source.clone(),
                target: target.clone(),
                attrs: attrs.clone(),
                valid: RevisionRange::open_from(self.ctx.valid_from),
                evidence: Vec::new(),
            });
        // One mention that is not ambiguous settles it.
        if of == 1 {
            found.attrs.clear();
        }
        if !found.evidence.contains(evidence) {
            found.evidence.push(evidence.clone());
            found.evidence.sort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Document, DocumentAdapter, MarkdownAdapter, comment_sections};
    use EvidenceGrade::{Declared, Structural};
    use cie_core::ids::{ArtifactId, derive_entity_key, derive_project_id, derive_tenant_id};
    use cie_core::syntax::DocComment;
    use cie_core::{RevisionId, TenantScope};

    fn ctx() -> DocumentContext {
        let tenant = derive_tenant_id("t");
        let project = derive_project_id(&tenant, "p");
        DocumentContext {
            scope: TenantScope::new(tenant, project),
            revision: RevisionId::from_raw("r"),
            valid_from: 0,
        }
    }

    fn entity(kind: EntityKind, name: &str, qualified: &str) -> Entity {
        let project = &ctx().scope.project_id;
        Entity {
            key: derive_entity_key(project, kind.as_str(), qualified),
            kind,
            name: name.into(),
            qualified_name: qualified.into(),
            symbol: None,
            location: None,
            signature: None,
            content_hash: None,
            valid: RevisionRange::open_from(0),
        }
    }

    fn code() -> Vec<Entity> {
        use EntityKind::{Function, Module, Type};
        [
            (Module, "k", "k"),
            (Module, "m", "k::m"),
            (Type, "A", "k::m::A"),
            (Function, "go", "k::m::A::go"),
            (Function, "go", "k::m::B::<Go<u8, fn() -> k::X>>::go"),
            (Function, "only", "k::only::unix"),
            (Function, "A", "k::A"),
            (Function, "many", "k::many::1"),
            (Function, "many", "k::many::2"),
            (Function, "many", "k::many::3"),
            (Function, "many", "k::many::4"),
            (Function, "many", "k::many::5"),
            (Function, "many", "k::many::6"),
        ]
        .map(|(kind, name, qualified)| entity(kind, name, qualified))
        .to_vec()
    }

    /// `target grade`, with `?` for an ambiguous match.
    fn links(sections: &[Section], code: &[Entity]) -> Vec<String> {
        let index = CodeIndex::new(code, [("src/m.rs", &code[1].key)]);
        let batch = link(sections, &index, &ctx());
        assert_eq!(batch, link(sections, &index, &ctx()));
        let mut out: Vec<_> = batch
            .relationships
            .iter()
            .map(|r| {
                let target = code.iter().find(|e| e.key == r.target).expect("target");
                let evidence = batch.evidence.iter().filter(|e| r.evidence.contains(&e.id));
                let grade = evidence
                    .filter_map(|e| e.static_grade)
                    .max()
                    .expect("grade");
                let mark = if r.attrs.is_empty() { "" } else { "?" };
                format!("{} {grade}{mark}", target.qualified_name)
            })
            .collect();
        out.sort();
        out
    }

    fn markdown(text: &str) -> Vec<String> {
        let document = Document {
            artifact_id: &ArtifactId::from_raw("a"),
            path: "docs/guide.md",
            text,
        };
        links(&MarkdownAdapter.sections(&document, &ctx()), &code())
    }

    #[test]
    fn grades_follow_how_sure_a_mention_is() {
        let a = "k::m::A".to_owned();
        let go = "k::m::A::go".to_owned();
        for (text, expected) in [
            ("`A::go()`", vec![go.clone() + " declared"]),
            (
                "```\nlet x = m::A::go(1);\n```",
                vec![go.clone() + " declared"],
            ),
            ("[x](../src/m.rs#L3)", vec!["k::m declared".into()]),
            ("`src/m.rs`", vec!["k::m declared".into()]),
            ("[x](struct.A.html)", vec![a.clone() + " declared"]),
            (
                "[x](m/struct.A.html#method.go)",
                vec![go.clone() + " declared"],
            ),
            ("[`crate::only`]", vec!["k::only::unix declared".into()]),
            ("`only`", vec!["k::only::unix inferred".into()]),
            // The item is in `k::m`; whether `k` re-exports it is not known.
            ("`k::A::go`", vec![go.clone() + " inferred"]),
            (
                "[`A`]",
                vec!["k::A inferred?".into(), "k::m::A inferred?".into()],
            ),
            // The second mention settles the first.
            (
                "`A` [x](struct.A.html)",
                vec!["k::A inferred?".into(), "k::m::A declared".into()],
            ),
            ("`many`", vec![]),
            (
                "`go` alone and plain only",
                vec![
                    go.clone() + " inferred?",
                    "k::m::B::<Go<u8, fn() -> k::X>>::go inferred?".into(),
                ],
            ),
            (
                "[`A`](https://e.org/struct.A.html) [x](std/struct.A.html)",
                vec![],
            ),
            (
                "[x](struct.A.html#method.gone) `let` `a b` `../../../x.rs`",
                vec![],
            ),
        ] {
            assert_eq!(markdown(text), expected, "{text}");
        }
    }

    #[test]
    fn a_comment_documents_its_entity_and_links_within_its_type() {
        let code = code();
        let names = code.iter().map(|e| (&e.key, e.qualified_name.as_str()));
        let text =
            "/// Uses [`go`] and [`A`].\n///\n/// [`go`]: #method.go\n/// [`A`]: struct.A.html";
        let document = Document {
            artifact_id: &ArtifactId::from_raw("a"),
            path: "src/m.rs",
            text,
        };
        let comment = DocComment {
            entity: code[2].key.clone(),
            start_byte: 0,
            end_byte: text.len() as u32,
        };
        let sections = comment_sections(&document, &[comment], &names.collect(), &ctx());
        assert_eq!(sections[0].entity.qualified_name, "k::m::A#docs");
        let first = &sections[0].mentions[0];
        assert_eq!(&text[first.start_byte..first.end_byte], "[`go`]");
        assert_eq!(
            links(&sections, &code),
            [
                format!("k::m::A {Structural}"),
                format!("k::m::A::go {Declared}")
            ]
        );
    }
}
