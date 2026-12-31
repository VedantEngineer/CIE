//! Turns a SCIP index into graded relationships between known entities.
//!
//! A symbol is mapped to an entity by where it is defined, never by its text
//! (RFC 0002). Facts taken from the index are `Verified`. Calls the index does not
//! resolve become `Inferred` candidates marked `ambiguous`, and links from tests
//! are always `Inferred` (ADR 0016).

use crate::built_on::{BuiltOnSyntax, CodeEntity, LinkKind};
use crate::scip::{Index, Occurrence, SymbolClass, outside_target, symbol_class};
use cie_core::ids::derive_relationship_id;
use cie_core::syntax::{CallForm, CallSite, SyntaxFacts};
use cie_core::{
    ArtifactId, Attributes, EntityKey, EntityKind, Evidence, EvidenceGrade, EvidenceId,
    EvidenceMethod, EvidenceRef, ExtractionBatch, IndexCoverage, PackageCoverage, ProducerRef,
    Relationship, RelationshipId, RelationshipKind, RevisionId, SourceSpan, SymbolId,
};
use std::collections::{BTreeMap, BTreeSet};

/// Raise it when the same index would give other facts, or when the indexer is started in
/// another way (ADR 0021).
pub const RESOLVER_NUMBER: &str = "1";
pub const HEURISTIC_PRODUCER: &str = "cie-semantic-heuristics";
pub const RESOLVER: &str = "cie-resolver";
/// A name shared by more functions than this says nothing useful.
const MAX_CANDIDATES: usize = 16;

/// One source file with the result of its syntax pass.
#[derive(Debug, Clone, Copy)]
pub struct SemanticFile<'a> {
    pub artifact_id: &'a ArtifactId,
    /// Project-relative, `/`-separated.
    pub path: &'a str,
    pub text: &'a str,
    pub syntax: &'a SyntaxFacts,
}

/// One revision as the syntax pass left it.
#[derive(Debug, Clone, Copy)]
pub struct ParsedProject<'a> {
    pub revision: &'a RevisionId,
    pub files: &'a [SemanticFile<'a>],
    /// Everything that is read of the entities and relationships.
    pub built_on: &'a BuiltOnSyntax,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SemanticStats {
    /// Documents read, over all targets.
    pub documents: usize,
    /// Documents of unknown files or with an unsupported position encoding.
    pub skipped_documents: usize,
    /// Entities for which a symbol was found.
    pub mapped_entities: usize,
    /// Symbols defined by more than one entity; their uses are not `Verified`.
    pub ambiguous_symbols: usize,
    /// Paths of source files that no index covers, such as those of another
    /// workspace. They have no `Verified` facts. See `index_coverage`.
    pub unindexed_files: Vec<String>,
    pub unresolved_calls: usize,
    pub unresolved_calls_in_unindexed_files: usize,
    /// Unresolved calls with no candidate, or too many.
    pub calls_without_candidates: usize,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SemanticOutput {
    /// The symbols that the index gives to entities of the syntax pass.
    pub symbols: BTreeMap<EntityKey, SymbolId>,
    /// New relationships with their evidence, and no entities.
    pub batch: ExtractionBatch,
    pub stats: SemanticStats,
}

/// Producer of the `Inferred` facts. Separate from the indexer, so that trusting
/// the indexer never extends to guesses.
pub fn heuristic_producer() -> ProducerRef {
    ProducerRef::new(HEURISTIC_PRODUCER, RESOLVER_NUMBER)
}

/// Who accepts what the indexer says: only if the place is in a file of the revision, and the
/// definition stands at an entity with this name and a fitting kind. It does not do the work of
/// the indexer again.
pub fn resolver() -> ProducerRef {
    ProducerRef::new(RESOLVER, RESOLVER_NUMBER)
}

/// Counts source files by the package that contains them, so that a project that was
/// not indexed is visible. A file belongs to the deepest of `directories` around it,
/// or to the root. `unreadable` are source files missing from the input because they
/// could not be parsed at all.
pub fn index_coverage(
    input: &ParsedProject,
    stats: &SemanticStats,
    directories: &[String],
    unreadable: &[String],
) -> IndexCoverage {
    let missing = stats.unindexed_files.iter().chain(unreadable);
    let missing: BTreeSet<&str> = missing.map(String::as_str).collect();
    let unreadable = unreadable.iter().map(String::as_str);
    let mut packages: BTreeMap<&str, (u32, u32)> = BTreeMap::new();
    for path in input.files.iter().map(|f| f.path).chain(unreadable) {
        let around = directories.iter().map(String::as_str).filter(|dir| {
            let rest = path.strip_prefix(dir);
            rest.is_some_and(|rest| rest.starts_with('/'))
        });
        let directory = around.max_by_key(|dir| dir.len()).unwrap_or_default();
        let (files, indexed) = packages.entry(directory).or_default();
        *files += 1;
        *indexed += u32::from(!missing.contains(path));
    }
    let unresolved = stats.unresolved_calls - stats.unresolved_calls_in_unindexed_files;
    IndexCoverage {
        packages: packages
            .into_iter()
            .map(|(directory, (files, indexed_files))| PackageCoverage {
                directory: directory.to_owned(),
                files,
                indexed_files,
            })
            .collect(),
        unindexed_files: missing.into_iter().map(str::to_owned).collect(),
        unresolved_calls: u32::try_from(unresolved).unwrap_or(u32::MAX),
    }
}

struct Reference<'a> {
    start: u32,
    symbol: &'a str,
    locator: String,
}

/// Whether an entity is test support code, by the usual module names.
fn in_tests(entity: &CodeEntity) -> bool {
    let mut segments = entity.qualified_name.split("::");
    segments.any(|s| s == "tests" || s == "test")
}

/// The shared name of `cfg` alternatives: `a::f` for `a::f::unix`. `None` for an
/// entity that has no alternatives.
fn alternatives_of(entity: &CodeEntity) -> Option<&str> {
    let (base, _) = entity.qualified_name.rsplit_once("::")?;
    (base.rsplit("::").next() == Some(entity.name.as_str())).then_some(base)
}

fn crate_of(entity: &CodeEntity) -> &str {
    let name = entity.qualified_name.as_str();
    name.split_once("::").map_or(name, |(first, _)| first)
}

/// Byte offset where each line starts.
fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(i, _)| i + 1))
        .collect()
}

/// Byte range of an occurrence, or `None` when it does not fit the text.
fn byte_range(occurrence: &Occurrence, lines: &[usize], text: &str) -> Option<(usize, usize)> {
    let (line, start, end_line, end) = match *occurrence.range.as_slice() {
        [line, start, end] => (line, start, line, end),
        [line, start, end_line, end] => (line, start, end_line, end),
        _ => return None,
    };
    let offset = |line: i32, column: i32| {
        let base = lines.get(usize::try_from(line).ok()?)?;
        base.checked_add(usize::try_from(column).ok()?)
    };
    let range = (offset(line, start)?, offset(end_line, end)?);
    text.get(range.0..range.1).map(|_| range)
}

struct Resolver<'a> {
    input: &'a ParsedProject<'a>,
    indexer: &'a ProducerRef,
    by_key: BTreeMap<&'a EntityKey, &'a CodeEntity>,
    parent: BTreeMap<&'a EntityKey, &'a EntityKey>,
    /// Crates and the project crates they depend on.
    crate_dependencies: BTreeSet<(String, String)>,
    /// Entities located in each artifact.
    by_artifact: BTreeMap<&'a ArtifactId, Vec<&'a CodeEntity>>,
    relationships: BTreeMap<RelationshipId, Relationship>,
    evidence: BTreeMap<EvidenceId, Evidence>,
    stats: SemanticStats,
}

impl<'a> Resolver<'a> {
    fn new(input: &'a ParsedProject<'a>, indexer: &'a ProducerRef) -> Self {
        let mut by_artifact: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for entity in input.built_on.entities() {
            if let Some(span) = &entity.location {
                by_artifact
                    .entry(&span.artifact_id)
                    .or_default()
                    .push(entity);
            }
        }
        let entities = input.built_on.entities();
        let by_key: BTreeMap<_, _> = entities.map(|e| (&e.key, e)).collect();
        let package = |key: &EntityKey| {
            let entity = by_key.get(key).filter(|e| e.kind == EntityKind::Package)?;
            Some(entity.name.replace('-', "_"))
        };
        let crate_dependencies = input
            .built_on
            .links(LinkKind::DependsOn)
            .filter_map(|(source, target)| Some((package(source)?, package(target)?)))
            .collect();
        let contained = input.built_on.links(LinkKind::Contains);
        Self {
            input,
            indexer,
            by_key,
            crate_dependencies,
            parent: contained.map(|(source, target)| (target, source)).collect(),
            by_artifact,
            relationships: BTreeMap::new(),
            evidence: BTreeMap::new(),
            stats: SemanticStats::default(),
        }
    }

    fn parent(&self, entity: &CodeEntity) -> Option<&'a CodeEntity> {
        self.by_key.get(*self.parent.get(&entity.key)?).copied()
    }

    /// The smallest matching entity around `byte`.
    fn innermost(
        &self,
        file: &SemanticFile,
        byte: u32,
        accept: impl Fn(&CodeEntity) -> bool,
    ) -> Option<&'a CodeEntity> {
        self.by_artifact
            .get(file.artifact_id)?
            .iter()
            .filter(|e| accept(e))
            .filter_map(|e| Some((e.location.as_ref()?, *e)))
            .filter(|(s, _)| (s.start_byte..s.end_byte).contains(&byte))
            // A file holding a single item has the same extent as that item.
            .min_by_key(|(s, e)| (s.end_byte - s.start_byte, e.kind == EntityKind::Module))
            .map(|(_, e)| e)
    }

    /// The function, type or module whose code contains `byte`.
    fn enclosing(&self, file: &SemanticFile, byte: u32) -> Option<&'a CodeEntity> {
        self.innermost(file, byte, |_| true).or_else(|| {
            let module = file.syntax.module.as_ref()?;
            self.by_key.get(module).copied()
        })
    }

    /// The entity a definition occurrence introduces.
    fn defined(
        &self,
        file: &SemanticFile,
        occurrence: &Occurrence,
        range: (usize, usize),
    ) -> Option<&'a CodeEntity> {
        let class = symbol_class(&occurrence.symbol);
        if class == SymbolClass::Namespace && range.0 == 0 {
            // A file module is defined by the whole file.
            return self.by_key.get(file.syntax.module.as_ref()?).copied();
        }
        let accepts = |kind: &EntityKind| match class {
            SymbolClass::Namespace => *kind == EntityKind::Module,
            SymbolClass::Type => *kind == EntityKind::Type,
            SymbolClass::Callable => matches!(kind, EntityKind::Function | EntityKind::Test),
            SymbolClass::Other => false,
        };
        // The innermost item of any kind must be the one named here; otherwise this
        // is a part of it, such as a field or an enum variant.
        let entity = self.innermost(file, range.0 as u32, |_| true)?;
        let text = &file.text[range.0..range.1];
        let same_name = text.trim_start_matches("r#") == entity.name.trim_start_matches("r#");
        (accepts(&entity.kind) && same_name).then_some(entity)
    }

    fn emit(
        &mut self,
        kind: RelationshipKind,
        source: &CodeEntity,
        target: &CodeEntity,
        attrs: Attributes,
        verified: bool,
        reference: EvidenceRef,
    ) {
        let mut evidence = Evidence {
            id: EvidenceId::from_raw(""),
            method: EvidenceMethod::Heuristic,
            static_grade: Some(EvidenceGrade::Inferred),
            confidence: None,
            producer: heuristic_producer(),
            verifier: None,
            revision: self.input.revision.clone(),
            reference,
        };
        if verified {
            evidence.method = EvidenceMethod::SemanticIndex;
            evidence.static_grade = Some(EvidenceGrade::Verified);
            evidence.producer = self.indexer.clone();
            evidence.verifier = Some(resolver());
        }
        evidence.id = evidence.derived_id();
        let evidence_id = evidence.id.clone();
        self.evidence.entry(evidence_id.clone()).or_insert(evidence);
        let id = derive_relationship_id(kind.as_str(), &source.key, &target.key, None);
        let relationship = self
            .relationships
            .entry(id.clone())
            .or_insert_with(|| Relationship {
                id,
                kind,
                source: source.key.clone(),
                target: target.key.clone(),
                attrs: Attributes::new(),
                evidence: Vec::new(),
            });
        relationship.attrs.extend(attrs);
        if let Err(at) = relationship.evidence.binary_search(&evidence_id) {
            relationship.evidence.insert(at, evidence_id);
        }
    }

    fn verified(
        &mut self,
        kind: RelationshipKind,
        source: &CodeEntity,
        target: &CodeEntity,
        locator: &str,
    ) {
        let locator = locator.to_owned();
        let reference = EvidenceRef::IndexRecord { locator };
        self.emit(kind, source, target, Attributes::new(), true, reference);
    }

    /// Functions a call of this form could mean, judged by name only.
    fn candidates(&self, call: &CallSite, caller: &CodeEntity) -> Vec<&'a CodeEntity> {
        let owner_of_caller = self.parent(caller).map(|p| p.name.as_str());
        self.input
            .built_on
            .entities()
            .filter(|e| e.kind == EntityKind::Function && e.name == call.name)
            // Only code the caller's crate can use.
            .filter(|e| {
                let (from, to) = (crate_of(caller), crate_of(e));
                from == to || (self.crate_dependencies).contains(&(from.to_owned(), to.to_owned()))
            })
            // Library code does not call test helpers.
            .filter(|e| !in_tests(e) || in_tests(caller) || caller.kind == EntityKind::Test)
            .filter(|e| {
                let Some(owner) = self.parent(e) else {
                    return false;
                };
                let is_method = owner.kind == EntityKind::Type;
                match &call.form {
                    CallForm::Method => is_method,
                    CallForm::Free => !is_method,
                    CallForm::Path(path) => match path.as_str() {
                        "Self" => Some(owner.name.as_str()) == owner_of_caller,
                        "self" | "super" | "crate" => !is_method,
                        path => owner.name == path,
                    },
                }
            })
            .collect()
    }

    fn infer_calls(&mut self, call: &CallSite, caller: &CodeEntity, targets: &[&CodeEntity]) {
        self.stats.unresolved_calls += 1;
        if targets.is_empty() || targets.len() > MAX_CANDIDATES {
            self.stats.calls_without_candidates += 1;
            return;
        }
        let Some(span) = self.call_span(call, caller) else {
            return;
        };
        for target in targets {
            let attrs = Attributes::from([
                ("ambiguous".to_owned(), true.into()),
                ("candidates".to_owned(), targets.len().into()),
            ]);
            let reference = EvidenceRef::SourceSpan { span: span.clone() };
            self.emit(
                RelationshipKind::Calls,
                caller,
                target,
                attrs,
                false,
                reference,
            );
        }
    }

    /// A call resolved on this platform reaches the `cfg` alternatives of its target
    /// on others, which the index cannot see.
    fn infer_alternatives(&mut self, call: &CallSite, caller: &CodeEntity, target: &CodeEntity) {
        // A caller that is itself an alternative exists on some platforms only.
        let Some(base) = alternatives_of(target).filter(|_| alternatives_of(caller).is_none())
        else {
            return;
        };
        let input = self.input;
        let others = input.built_on.entities().filter(|e| {
            e.kind == EntityKind::Function
                && e.key != target.key
                && alternatives_of(e) == Some(base)
        });
        let Some(span) = self.call_span(call, caller) else {
            return;
        };
        for other in others {
            let attrs = Attributes::from([("cfg_alternative".to_owned(), true.into())]);
            let reference = EvidenceRef::SourceSpan { span: span.clone() };
            let kind = RelationshipKind::Calls;
            self.emit(kind, caller, other, attrs, false, reference);
        }
    }

    fn call_span(&self, call: &CallSite, caller: &CodeEntity) -> Option<SourceSpan> {
        let artifact_id = &caller.location.as_ref()?.artifact_id;
        let file = self
            .input
            .files
            .iter()
            .find(|f| f.artifact_id == artifact_id)?;
        let before = &file.text[..call.start_byte as usize];
        let line = before.matches('\n').count() as u32 + 1;
        let column = (before.len() - before.rfind('\n').map_or(0, |i| i + 1)) as u32 + 1;
        Some(SourceSpan {
            artifact_id: artifact_id.clone(),
            start_byte: call.start_byte,
            end_byte: call.end_byte,
            start_line: line,
            start_col: column,
            end_line: line,
            end_col: column + (call.end_byte - call.start_byte),
        })
    }

    /// A call can be proven at one place and guessed at another. The relationship is
    /// then proven, so it must not be described as a guess.
    fn drop_guess_marks(&mut self) {
        for relationship in self.relationships.values_mut() {
            let proven = relationship
                .evidence
                .iter()
                .any(|id| self.evidence[id].static_grade == Some(EvidenceGrade::Verified));
            if proven {
                relationship.attrs.clear();
            }
        }
    }

    /// Links tests to what they appear to cover: code they call, the type that owns
    /// it, and functions whose name is part of the test's name.
    fn infer_tests(&mut self) {
        let subjects: Vec<&'a CodeEntity> = self
            .input
            .built_on
            .entities()
            .filter(|e| e.kind == EntityKind::Function && !in_tests(e))
            .collect();
        let mut links: BTreeMap<(&EntityKey, &EntityKey), &str> = BTreeMap::new();
        for call in self.relationships.values() {
            let (Some(source), Some(target)) =
                (self.by_key.get(&call.source), self.by_key.get(&call.target))
            else {
                continue;
            };
            let guessed = ["ambiguous", "cfg_alternative"]
                .iter()
                .any(|key| call.attrs.contains_key(*key));
            if call.kind != RelationshipKind::Calls
                || source.kind != EntityKind::Test
                || in_tests(target)
                || guessed
            {
                continue;
            }
            links.insert((&source.key, &target.key), "call");
            if let Some(owner) = self.parent(target).filter(|o| o.kind == EntityKind::Type) {
                links.insert((&source.key, &owner.key), "call");
            }
        }
        for test in self.input.built_on.entities() {
            if test.kind != EntityKind::Test {
                continue;
            }
            let name = format!("_{}_", test.name);
            for subject in &subjects {
                // One-word names such as `new` match far too much.
                if subject.name.contains('_') && name.contains(&format!("_{}_", subject.name)) {
                    links.entry((&test.key, &subject.key)).or_insert("name");
                }
            }
        }
        for ((test, target), basis) in links {
            let (test, target) = (self.by_key[test], self.by_key[target]);
            let Some(span) = test.location.clone() else {
                continue;
            };
            self.emit(
                RelationshipKind::Tests,
                test,
                target,
                Attributes::from([("basis".to_owned(), basis.into())]),
                false,
                EvidenceRef::SourceSpan { span },
            );
        }
    }
}

/// Entities found by `resolve_index`, with their symbol.
type Names<'i> = BTreeMap<&'i EntityKey, &'i str>;
/// Positions the index resolved, for each file it covers.
type Covered<'i> = BTreeMap<&'i str, BTreeSet<u32>>;

/// Resolves one revision from its indexes, one for each build target. A fact is
/// `Verified` when any target proves it, and a call is guessed only when no target
/// resolves it. Deterministic for equal input.
pub fn resolve(input: &ParsedProject, indexes: &[Index], indexer: &ProducerRef) -> SemanticOutput {
    let mut r = Resolver::new(input, indexer);
    let mut names = Names::new();
    let mut covered = Covered::new();
    // Targets are kept apart, because the same symbol can name a different `cfg`
    // alternative on each.
    for index in indexes {
        resolve_index(&mut r, index, &mut names, &mut covered);
    }
    r.stats.mapped_entities = names.len();
    for file in input.files {
        let resolved = covered.get(file.path);
        let unresolved_before = r.stats.unresolved_calls;
        for call in &file.syntax.calls {
            if resolved.is_some_and(|r| r.contains(&call.start_byte)) {
                continue;
            }
            let caller = r
                .enclosing(file, call.start_byte)
                .filter(|e| matches!(e.kind, EntityKind::Function | EntityKind::Test));
            if let Some(caller) = caller {
                let candidates = r.candidates(call, caller);
                r.infer_calls(call, caller, &candidates);
            }
        }

        if resolved.is_none() {
            r.stats.unindexed_files.push(file.path.to_owned());
            r.stats.unresolved_calls_in_unindexed_files +=
                r.stats.unresolved_calls - unresolved_before;
        }
    }
    r.stats.unindexed_files.sort();
    r.drop_guess_marks();
    r.infer_tests();

    let symbols = names.iter();
    let symbols = symbols.map(|(key, symbol)| ((*key).clone(), SymbolId::new(*symbol)));
    SemanticOutput {
        symbols: symbols.collect(),
        batch: ExtractionBatch {
            entities: Vec::new(),
            relationships: r.relationships.into_values().collect(),
            evidence: r.evidence.into_values().collect(),
        },
        stats: r.stats,
    }
}

/// Adds what one index proves.
fn resolve_index<'i>(
    r: &mut Resolver<'i>,
    index: &'i Index,
    names: &mut Names<'i>,
    covered: &mut Covered<'i>,
) {
    let input = r.input;
    let files: BTreeMap<&str, &SemanticFile> = input.files.iter().map(|f| (f.path, f)).collect();

    // Definitions first: a use may come before the definition it refers to.
    let mut symbols: BTreeMap<&str, BTreeSet<&EntityKey>> = BTreeMap::new();
    let mut definitions: BTreeMap<&EntityKey, (&str, String)> = BTreeMap::new();
    let mut references: BTreeMap<&str, Vec<Reference>> = BTreeMap::new();
    for document in &index.documents {
        let path = document.relative_path.replace('\\', "/");
        let supported = matches!(document.position_encoding, 0 | 1);
        let Some(file) = files.get(path.as_str()).filter(|_| supported) else {
            r.stats.skipped_documents += 1;
            continue;
        };
        r.stats.documents += 1;
        covered.entry(file.path).or_default();
        let lines = line_starts(file.text);
        let mut found: Vec<_> = document
            .occurrences
            .iter()
            .filter_map(|o| Some((byte_range(o, &lines, file.text)?, o)))
            .collect();
        found.sort_by(|a, b| (a.0, &a.1.symbol).cmp(&(b.0, &b.1.symbol)));
        for (range, occurrence) in found {
            let locator = format!(
                "{}:{}:{}",
                file.path, occurrence.range[0], occurrence.range[1]
            );
            if !occurrence.is_definition() {
                references.entry(file.path).or_default().push(Reference {
                    start: range.0 as u32,
                    symbol: &occurrence.symbol,
                    locator,
                });
            } else if !occurrence.is_local() {
                let Some(entity) = r.defined(file, occurrence, range) else {
                    continue;
                };
                // The name comes first; a later match is a part named like the whole.
                if !definitions.contains_key(&entity.key) {
                    definitions.insert(&entity.key, (&occurrence.symbol, locator));
                    symbols
                        .entry(&occurrence.symbol)
                        .or_default()
                        .insert(&entity.key);
                }
            }
        }
    }
    r.stats.ambiguous_symbols += symbols.values().filter(|s| s.len() > 1).count();
    let targets = |symbol: &str| -> Vec<&CodeEntity> {
        let keys = symbols.get(symbol).into_iter().flatten();
        keys.filter_map(|key| input.built_on.entities().find(|e| &e.key == *key))
            .collect()
    };
    let targets: BTreeMap<&str, Vec<&CodeEntity>> =
        symbols.keys().map(|s| (*s, targets(s))).collect();

    let tails: BTreeSet<_> = targets.keys().filter_map(|s| outside_target(s)).collect();

    for (key, (symbol, locator)) in &definitions {
        names.entry(key).or_insert(symbol);
        let entity = r.by_key[*key];
        if let Some(parent) = r.parent(entity) {
            r.verified(RelationshipKind::Defines, parent, entity, locator);
        }
    }

    for file in input.files {
        let references = references
            .get(file.path)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let calls: BTreeMap<u32, &CallSite> = file
            .syntax
            .calls
            .iter()
            .map(|c| (c.start_byte, c))
            .collect();
        for reference in references {
            let rest = &file.text[reference.start as usize..];
            let word_end = rest
                .find(|c: char| !c.is_alphanumeric() && c != '_')
                .unwrap_or(rest.len());
            // Path keywords name nothing themselves, and the index resolves the
            // value `self` to the module in code disabled by `cfg`.
            if matches!(&rest[..word_end], "self" | "Self" | "super" | "crate") {
                continue;
            }
            let found = targets.get(reference.symbol);
            // The definition is known, but only under another program's symbol. That is
            // no proof, so the call is left to be guessed instead of being dropped.
            let shared = || outside_target(reference.symbol).is_some_and(|s| tails.contains(&s));
            if found.is_none() && shared() {
                continue;
            }
            if let Some(resolved) = covered.get_mut(file.path) {
                resolved.insert(reference.start);
            }
            let Some(found) = found else {
                continue; // another crate, or not an entity
            };
            let Some(source) = r.enclosing(file, reference.start) else {
                continue;
            };
            let call = calls.get(&reference.start).filter(|_| {
                matches!(source.kind, EntityKind::Function | EntityKind::Test)
                    && found.iter().all(|t| t.kind == EntityKind::Function)
            });
            match (found.as_slice(), call) {
                ([target], Some(call)) => {
                    r.verified(RelationshipKind::Calls, source, target, &reference.locator);
                    r.infer_alternatives(call, source, target);
                }
                ([target], None) => {
                    if target.key != source.key && target.kind != EntityKind::Test {
                        let kind = RelationshipKind::References;
                        r.verified(kind, source, target, &reference.locator);
                    }
                }
                (several, Some(call)) => r.infer_calls(call, source, several),
                _ => {}
            }
        }

        // The single type named at a position, and the record that says so.
        let type_at = |byte: u32| {
            let reference = references.iter().find(|r| r.start == byte)?;
            match targets.get(reference.symbol)?.as_slice() {
                [target] if target.kind == EntityKind::Type => Some((*target, &reference.locator)),
                _ => None,
            }
        };
        for site in &file.syntax.impls {
            let Some((of_trait, locator)) = type_at(site.trait_byte) else {
                continue;
            };
            let self_type = type_at(site.type_byte).map(|(t, _)| t);
            if let Some(self_type) = self_type.filter(|t| t.key != of_trait.key) {
                r.verified(RelationshipKind::Implements, self_type, of_trait, locator);
            }
            let methods: Vec<&CodeEntity> = r
                .by_artifact
                .get(file.artifact_id)
                .into_iter()
                .flatten()
                .copied()
                .filter(|e| e.kind == EntityKind::Function)
                .filter(|e| {
                    let span = e.location.as_ref();
                    span.is_some_and(|s| {
                        site.start_byte <= s.start_byte && s.end_byte <= site.end_byte
                    })
                })
                // Not a function nested inside a method.
                .filter(|e| r.parent(e).is_none_or(|p| p.kind != EntityKind::Function))
                .collect();
            for method in methods {
                let declared: Vec<&CodeEntity> = input
                    .built_on
                    .entities()
                    .filter(|e| e.kind == EntityKind::Function && e.name == method.name)
                    .filter(|e| r.parent(e).is_some_and(|p| p.key == of_trait.key))
                    .collect();
                if let [declared] = declared.as_slice() {
                    r.verified(RelationshipKind::Overrides, method, declared, locator);
                }
            }
        }
        for site in &file.syntax.supertraits {
            let sub = r.innermost(file, site.sub_byte, |e| e.kind == EntityKind::Type);
            if let (Some(sub), Some((base, locator))) = (sub, type_at(site.super_byte)) {
                r.verified(RelationshipKind::Extends, sub, base, locator);
            }
        }
    }
}
