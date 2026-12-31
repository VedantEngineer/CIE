#![forbid(unsafe_code)]

//! Turns documents and documentation comments into sections and links them to code
//! (ADR 0020). Document text is untrusted: it is read, never interpreted.

use cie_core::ids::derive_entity_key;
use cie_core::syntax::DocComment;
use cie_core::{
    ArtifactId, Entity, EntityKey, EntityKind, ProducerRef, RevisionId, RevisionRange, SourceSpan,
    TenantScope,
};
use std::collections::BTreeMap;

mod comment;
mod link;
mod markdown;

pub use link::{CodeIndex, link};

/// What one extraction run belongs to.
#[derive(Debug, Clone)]
pub struct DocumentContext {
    pub scope: TenantScope,
    pub revision: RevisionId,
    pub valid_from: u64,
}

pub struct Document<'a> {
    pub artifact_id: &'a ArtifactId,
    pub path: &'a str,
    pub text: &'a str,
}

/// How a section names something.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MentionForm {
    /// The destination of a link.
    Link,
    CodeSpan,
    Fence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mention {
    pub form: MentionForm,
    pub text: String,
    /// Where it stands in the file.
    pub start_byte: usize,
    pub end_byte: usize,
}

#[derive(Debug, Clone)]
pub struct Section {
    /// A `DocSection`. Its location is its own text, without that of its subsections.
    pub entity: Entity,
    pub path: String,
    pub mentions: Vec<Mention>,
    /// The entity whose documentation comment this is.
    pub documents: Option<EntityKey>,
}

/// Raise it when the same document would give other sections or links (ADR 0021).
pub const READER_NUMBER: &str = "2";

/// Reads one kind of document.
pub trait DocumentAdapter: Send + Sync {
    fn accepts(&self, path: &str) -> bool;

    /// The same input gives the same sections, in order of position.
    fn sections(&self, document: &Document, ctx: &DocumentContext) -> Vec<Section>;
}

fn has_extension(path: &str, extensions: &[&str]) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').is_some_and(|(_, extension)| {
        extensions
            .iter()
            .any(|wanted| extension.eq_ignore_ascii_case(wanted))
    })
}

pub struct MarkdownAdapter;

impl DocumentAdapter for MarkdownAdapter {
    fn accepts(&self, path: &str) -> bool {
        has_extension(path, &["md", "markdown"])
    }

    fn sections(&self, document: &Document, ctx: &DocumentContext) -> Vec<Section> {
        let lines = LineIndex::new(document.text);
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        markdown::read(document.text)
            .into_iter()
            .map(|part| {
                let mut name = document.path.to_owned();
                if !part.headings.is_empty() {
                    name = format!("{name}#{}", part.headings.join(" > "));
                }
                let count = seen.entry(name.clone()).or_default();
                *count += 1;
                if *count > 1 {
                    name = format!("{name}~{count}");
                }
                let title = part.headings.last().map_or(document.path, String::as_str);
                let span = lines.span(document.artifact_id, part.start, part.end);
                Section {
                    entity: section_entity(ctx, document, title, &name, span),
                    path: document.path.to_owned(),
                    mentions: part.mentions,
                    documents: None,
                }
            })
            .collect()
    }
}

/// A plain text file is one section. Only its paths and names with `::` are mentions,
/// as in a code block.
pub struct PlainTextAdapter;

impl DocumentAdapter for PlainTextAdapter {
    fn accepts(&self, path: &str) -> bool {
        has_extension(path, &["txt"])
    }

    fn sections(&self, document: &Document, ctx: &DocumentContext) -> Vec<Section> {
        if document.text.trim().is_empty() {
            return Vec::new();
        }
        let span = LineIndex::new(document.text).span(document.artifact_id, 0, document.text.len());
        vec![Section {
            entity: section_entity(ctx, document, document.path, document.path, span),
            path: document.path.to_owned(),
            mentions: markdown::paths(document.text, 0),
            documents: None,
        }]
    }
}

/// The documentation comments of one source file. `names` gives the qualified name of
/// each documented entity.
pub fn comment_sections(
    document: &Document,
    comments: &[DocComment],
    names: &BTreeMap<&EntityKey, &str>,
    ctx: &DocumentContext,
) -> Vec<Section> {
    let lines = LineIndex::new(document.text);
    let mut out = Vec::new();
    for comment in comments {
        let (start, end) = (comment.start_byte as usize, comment.end_byte as usize);
        let (Some(name), Some(source)) =
            (names.get(&comment.entity), document.text.get(start..end))
        else {
            continue;
        };
        let content = comment::content(source);
        let mut mentions: Vec<Mention> = markdown::read(&content.text)
            .into_iter()
            .flat_map(|part| part.mentions)
            .collect();
        for mention in &mut mentions {
            mention.start_byte = start + content.source_offset(mention.start_byte);
            mention.end_byte = start + content.source_offset(mention.end_byte);
        }
        let span = lines.span(document.artifact_id, start, end);
        out.push(Section {
            entity: section_entity(ctx, document, name, &format!("{name}#docs"), span),
            path: document.path.to_owned(),
            mentions,
            documents: Some(comment.entity.clone()),
        });
    }
    out
}

fn section_entity(
    ctx: &DocumentContext,
    document: &Document,
    name: &str,
    qualified: &str,
    span: SourceSpan,
) -> Entity {
    let kind = EntityKind::DocSection;
    let text = &document.text[span.start_byte as usize..span.end_byte as usize];
    Entity {
        key: derive_entity_key(&ctx.scope.project_id, kind.as_str(), qualified),
        kind,
        name: name.to_owned(),
        qualified_name: qualified.to_owned(),
        symbol: None,
        location: Some(span),
        signature: None,
        content_hash: Some(blake3::hash(text.as_bytes()).to_hex().to_string()),
        valid: RevisionRange::open_from(ctx.valid_from),
    }
}

/// Line starts of one text, to turn byte offsets into lines and columns.
struct LineIndex(Vec<usize>);

impl LineIndex {
    fn new(text: &str) -> Self {
        let ends = text.match_indices('\n').map(|(at, _)| at + 1);
        Self(std::iter::once(0).chain(ends).collect())
    }

    fn position(&self, byte: usize) -> (u32, u32) {
        let line = self.0.partition_point(|start| *start <= byte);
        (line as u32, (byte - self.0[line - 1] + 1) as u32)
    }

    fn span(&self, artifact_id: &ArtifactId, start: usize, end: usize) -> SourceSpan {
        let (start_line, start_col) = self.position(start);
        let (end_line, end_col) = self.position(end);
        SourceSpan {
            artifact_id: artifact_id.clone(),
            start_byte: start as u32,
            end_byte: end as u32,
            start_line,
            start_col,
            end_line,
            end_col,
        }
    }
}

/// Identifies this crate in evidence.
pub fn producer() -> ProducerRef {
    ProducerRef::new("cie-documents", env!("CARGO_PKG_VERSION"))
}
