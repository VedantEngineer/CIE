//! Rust language adapter built on tree-sitter.
//!
//! Produces `Module`, `Type`, `Function` and `Test` entities plus `CONTAINS`
//! and `IMPORTS` relationships, all with `Structural` `SyntaxTree` evidence.
//! All item definitions are emitted (including private functions, inherent
//! methods and trait-impl methods), as are the methods a trait declares without a
//! body, because calls resolve to them. Relationship resolution (CALLS,
//! IMPLEMENTS, ...) stays in Phase 3.

use crate::imports::Import;
use crate::{
    AdapterError, AdapterOutput, AdapterStats, ExtractionContext, LanguageAdapter, ParseLimits,
    SourceArtifact,
};
use cie_core::ids::{derive_entity_key, derive_evidence_id, derive_relationship_id};
use cie_core::syntax::DocComment;
use cie_core::{
    Attributes, Entity, EntityKey, EntityKind, Evidence, EvidenceGrade, EvidenceId, EvidenceMethod,
    EvidenceRef, ExtractionBatch, Language, ProducerRef, Relationship, RelationshipId,
    RelationshipKind, SourceSpan,
};
use cie_evidence::canonical_evidence_ref;
use std::collections::BTreeMap;
use std::time::Instant;
use tree_sitter::{Node, Parser};

pub const RUST_ADAPTER_NAME: &str = "cie-rust-tree-sitter";

#[derive(Debug, Clone)]
pub struct RustAdapter {
    limits: ParseLimits,
}

impl Default for RustAdapter {
    fn default() -> Self {
        Self::new(ParseLimits::default())
    }
}

/// Enough for `DEFAULT_MAX_DEPTH` levels without optimisation, which take about 2 MiB.
const STACK_BYTES: usize = 16 * 1024 * 1024;

impl RustAdapter {
    pub fn new(limits: ParseLimits) -> Self {
        Self { limits }
    }
}

impl LanguageAdapter for RustAdapter {
    fn id(&self) -> ProducerRef {
        ProducerRef::new(RUST_ADAPTER_NAME, crate::PARSER_NUMBER)
    }

    fn supported_languages(&self) -> Vec<Language> {
        vec![Language::rust()]
    }

    fn max_grade(&self) -> EvidenceGrade {
        EvidenceGrade::Structural
    }

    fn extract(
        &self,
        source: &SourceArtifact,
        ctx: &ExtractionContext,
    ) -> Result<AdapterOutput, AdapterError> {
        // The caller's stack may be too small for the deepest nesting that is allowed.
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, || extract_rust(source, ctx, &self.limits))
                .map_err(|error| AdapterError::Parser(format!("no thread: {error}")))?
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }
}

/// Qualified module path for a package-relative Rust source file.
/// `src/lib.rs` and `src/main.rs` are the crate root; `src/a.rs` and
/// `src/a/mod.rs` both map to `<crate>::a`, at any depth. Files outside `src/`
/// (`tests/`, `examples/`, ...) keep their directory as the leading segment.
pub fn module_path_from_file(path: &str, crate_name: &str) -> Vec<String> {
    let mut parts = vec![crate_name.to_owned()];
    let segments: Vec<&str> = path
        .trim_start_matches("./")
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    let segments = match segments.as_slice() {
        ["src", "lib.rs" | "main.rs"] => return parts,
        ["src", rest @ ..] => rest,
        all => all,
    };
    if let Some((file, dirs)) = segments.split_last() {
        parts.extend(dirs.iter().map(|dir| (*dir).to_owned()));
        if *file != "mod.rs" {
            parts.extend(stem(file));
        }
    }
    parts
}

fn stem(file: &str) -> Option<String> {
    file.strip_suffix(".rs").map(|s| s.to_owned())
}

struct Extractor<'a> {
    source: &'a SourceArtifact,
    text: &'a str,
    ctx: &'a ExtractionContext,
    producer: ProducerRef,
    limits: &'a ParseLimits,
    started: Instant,
    nodes: usize,
    out: AdapterOutput,
    entities: BTreeMap<EntityKey, Entity>,
    relationships: BTreeMap<RelationshipId, Relationship>,
    evidence: BTreeMap<EvidenceId, Evidence>,
    docs: Vec<DocComment>,
}

impl<'a> Extractor<'a> {
    fn new(
        source: &'a SourceArtifact,
        ctx: &'a ExtractionContext,
        limits: &'a ParseLimits,
        text: &'a str,
    ) -> Self {
        let producer = ProducerRef::new(RUST_ADAPTER_NAME, crate::PARSER_NUMBER);
        Self {
            source,
            text,
            ctx,
            producer,
            limits,
            started: Instant::now(),
            nodes: 0,
            out: AdapterOutput::default(),
            entities: BTreeMap::new(),
            relationships: BTreeMap::new(),
            evidence: BTreeMap::new(),
            docs: Vec::new(),
        }
    }

    fn tick(&mut self, depth: usize) -> Result<(), AdapterError> {
        self.nodes += 1;
        if self.nodes > self.limits.max_nodes {
            let limit = self.limits.max_nodes;
            return Err(AdapterError::NodeLimit { limit });
        }
        if depth > self.limits.max_depth {
            let limit = self.limits.max_depth;
            return Err(AdapterError::NestingLimit { limit });
        }
        if self.started.elapsed().as_millis() > self.limits.max_time_ms as u128 {
            return Err(AdapterError::TimeLimit {
                limit_ms: self.limits.max_time_ms,
            });
        }
        Ok(())
    }

    fn span(&self, node: Node) -> SourceSpan {
        let start = node.start_position();
        let end = node.end_position();
        SourceSpan {
            artifact_id: self.source.id.clone(),
            start_byte: node.start_byte() as u32,
            end_byte: node.end_byte() as u32,
            start_line: (start.row + 1) as u32,
            start_col: (start.column + 1) as u32,
            end_line: (end.row + 1) as u32,
            end_col: (end.column + 1) as u32,
        }
    }

    fn emit_evidence(&mut self, span: SourceSpan) -> EvidenceId {
        let reference = EvidenceRef::SourceSpan { span };
        let locator = canonical_evidence_ref(&reference);
        let id = derive_evidence_id(
            &self.producer.name,
            &self.producer.version,
            &self.ctx.revision_id,
            &locator,
        );
        self.evidence.insert(
            id.clone(),
            Evidence {
                id: id.clone(),
                method: EvidenceMethod::SyntaxTree,
                static_grade: Some(EvidenceGrade::Structural),
                confidence: None,
                producer: self.producer.clone(),
                verifier: None,
                revision: self.ctx.revision_id.clone(),
                reference,
            },
        );
        id
    }

    fn entity_key(&self, kind: EntityKind, qualified_name: &str) -> EntityKey {
        derive_entity_key(&self.ctx.scope.project_id, kind.as_str(), qualified_name)
    }

    fn emit_entity(
        &mut self,
        kind: EntityKind,
        qualified_name: &str,
        node: Node,
        signature: Option<String>,
    ) -> EntityKey {
        let is_module = kind == EntityKind::Module;
        // A module's content is its artifact, which already has a hash.
        let content_hash = if is_module {
            None
        } else {
            node.child_by_field_name("body")
                .map(|body| body_hash(body, self.text))
        };
        let key = self.entity_key(kind.clone(), qualified_name);
        self.emit_evidence(self.span(node));
        self.docs.extend(doc_comment(node, self.text, &key));
        let entity = Entity {
            key: key.clone(),
            kind,
            // The declared name, not a `cfg` or occurrence suffix.
            name: field_text(node, "name", self.text)
                .or_else(|| qualified_name.rsplit("::").next())
                .unwrap_or(qualified_name)
                .to_owned(),
            qualified_name: qualified_name.to_owned(),
            symbol: None,
            location: Some(self.span(node)),
            signature,
            content_hash,
        };
        // Evidence is retained even if the entity key already exists (e.g. two
        // syntax spans for the same name); batch normalisation merges duplicates.
        self.entities.entry(key.clone()).or_insert(entity);
        key
    }

    fn emit_relationship(
        &mut self,
        kind: RelationshipKind,
        source: &EntityKey,
        target: &EntityKey,
        evidence_id: EvidenceId,
    ) {
        let id = derive_relationship_id(kind.as_str(), source, target, None);
        let rel = self
            .relationships
            .entry(id.clone())
            .or_insert_with(|| Relationship {
                id: id.clone(),
                kind: kind.clone(),
                source: source.clone(),
                target: target.clone(),
                attrs: Attributes::new(),
                evidence: Vec::new(),
            });
        if !rel.evidence.contains(&evidence_id) {
            rel.evidence.push(evidence_id);
            rel.evidence.sort();
        }
    }

    fn visit_module(
        &mut self,
        root: Node,
        module_path: &[String],
        depth: usize,
    ) -> Result<(), AdapterError> {
        let module_qual = module_path.join("::");
        let module_key = self.emit_entity(EntityKind::Module, &module_qual, root, None);

        // Group same-named items in this module so cfg-gated duplicates get a
        // stable disambiguating suffix (e.g. device_num::unix / ::windows / ::other).
        let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();
        let mut items: Vec<(String, Option<String>, Node, bool)> = Vec::new(); // (name, cfg, node, is_test)
        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            self.tick(depth)?;
            let kind = child.kind();
            let (name, is_test) = match kind {
                "struct_item" | "enum_item" | "trait_item" | "union_item" | "type_item"
                | "function_item" | "mod_item" => {
                    let Some(name_node) = child.child_by_field_name("name") else {
                        continue;
                    };
                    let name = name_node.utf8_text(self.text.as_bytes())?.to_owned();
                    let is_test = kind == "function_item"
                        && has_attribute_attrs(&preceding_attributes(child), self.text, "test");
                    (name, is_test)
                }
                _ => continue,
            };
            let cfg = cfg_label(child, self.text);
            *name_counts.entry(name.clone()).or_default() += 1;
            items.push((name, cfg, child, is_test));
        }
        let mut seen_counts: BTreeMap<String, usize> = BTreeMap::new();
        for (name, cfg, child, is_test) in items {
            let occurrence = seen_counts.entry(name.clone()).or_default();
            *occurrence += 1;
            let disambiguator = if name_counts[&name] > 1 {
                cfg.or_else(|| Some(occurrence.to_string()))
            } else {
                None
            };
            let qual = match disambiguator {
                Some(tag) => format!("{module_qual}::{name}::{tag}"),
                None => format!("{module_qual}::{name}"),
            };
            match child.kind() {
                "struct_item" | "enum_item" | "trait_item" | "union_item" | "type_item" => {
                    let evidence_id = self.emit_evidence(self.span(child));
                    let key = self.emit_entity(
                        EntityKind::Type,
                        &qual,
                        child,
                        Some(signature(child, self.text)),
                    );
                    self.emit_relationship(
                        RelationshipKind::Contains,
                        &module_key,
                        &key,
                        evidence_id,
                    );
                    // Methods belong to the trait whether or not it provides a body.
                    if child.kind() == "trait_item"
                        && let Some(body) = child.child_by_field_name("body")
                    {
                        self.emit_method_definitions(body, &qual, &key, depth + 1)?;
                    }
                }
                "function_item" => {
                    // All function definitions (including private and pub(crate))
                    // are part of the syntax surface; Phase 3 resolves calls.
                    let evidence_id = self.emit_evidence(self.span(child));
                    let entity_kind = if is_test {
                        EntityKind::Test
                    } else {
                        EntityKind::Function
                    };
                    let key = self.emit_entity(
                        entity_kind,
                        &qual,
                        child,
                        Some(signature(child, self.text)),
                    );
                    self.emit_relationship(
                        RelationshipKind::Contains,
                        &module_key,
                        &key,
                        evidence_id,
                    );
                    if let Some(body) = child.child_by_field_name("body") {
                        self.emit_nested_functions(body, &qual, &key, depth + 1)?;
                    }
                }
                "mod_item" => {
                    if let Some(body) = child.child_by_field_name("body") {
                        let evidence_id = self.emit_evidence(self.span(child));
                        let mut nested = module_path.to_vec();
                        nested.push(name.clone());
                        let nested_qual = nested.join("::");
                        let nested_key =
                            self.emit_entity(EntityKind::Module, &nested_qual, child, None);
                        self.emit_relationship(
                            RelationshipKind::Contains,
                            &module_key,
                            &nested_key,
                            evidence_id,
                        );
                        self.visit_module(body, &nested, depth + 1)?;
                        continue;
                    }
                    // Out-of-line `mod foo;` declaration: emit the target module
                    // entity and a Structural CONTAINS edge using Rust path
                    // conventions (`mod x;` => `<module>::x`, resolved to x.rs or
                    // x/mod.rs by the source layout). The file's own module entity
                    // is merged on dedup when that artifact is parsed.
                    let evidence_id = self.emit_evidence(self.span(child));
                    let mut nested = module_path.to_vec();
                    nested.push(name.clone());
                    let nested_qual = nested.join("::");
                    let nested_key =
                        self.emit_entity(EntityKind::Module, &nested_qual, child, None);
                    self.emit_relationship(
                        RelationshipKind::Contains,
                        &module_key,
                        &nested_key,
                        evidence_id,
                    );
                }
                _ => {}
            }
        }

        // Inherent and trait impl method definitions. Inherent methods are
        // qualified `module::SelfType::method`, trait-impl methods
        // `module::SelfType::<Trait>::method` (RFC 0002). The type owns them when the implementing type is declared in this module;
        // otherwise the module owns the method and the full self-type path is
        // included in the qualified name so no dangling owner edge is emitted.
        let mut methods: Vec<(String, EntityKey, String, Option<String>, Node)> = Vec::new();
        let mut member_types: Vec<(String, EntityKey, String, Option<String>, Node)> = Vec::new();
        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            self.tick(depth)?;
            if child.kind() != "impl_item" {
                continue;
            }
            let Some(type_node) = child.child_by_field_name("type") else {
                continue;
            };
            let Some(body) = child.child_by_field_name("body") else {
                continue;
            };
            let type_text = type_node.utf8_text(self.text.as_bytes())?;
            let type_name = base_type_name(type_text);
            let local_owner = format!("{module_qual}::{type_name}");
            let (owner_qual, owner_key) = if self
                .entities
                .contains_key(&self.entity_key(EntityKind::Type, &local_owner))
            {
                (
                    local_owner.clone(),
                    self.entity_key(EntityKind::Type, &local_owner),
                )
            } else {
                let path = foreign_type_path(type_text);
                (format!("{module_qual}::{path}"), module_key.clone())
            };
            // Trait methods are always qualified by their trait, not only when two
            // clash, so adding another impl never renames an existing method.
            let owner_qual = match field_text(child, "trait", self.text) {
                Some(name) => format!("{owner_qual}::<{}>", trait_segment(name)),
                None => owner_qual,
            };
            let impl_cfg = cfg_label(child, self.text);
            let mut body_cursor = body.walk();
            for member in body.named_children(&mut body_cursor) {
                self.tick(depth + 1)?;
                match member.kind() {
                    "function_item" => {
                        let Some(name_node) = member.child_by_field_name("name") else {
                            continue;
                        };
                        let name = name_node.utf8_text(self.text.as_bytes())?.to_owned();
                        methods.push((
                            owner_qual.clone(),
                            owner_key.clone(),
                            name,
                            cfg_label(member, self.text).or_else(|| impl_cfg.clone()),
                            member,
                        ));
                    }
                    "type_item" => {
                        // Associated type definitions in impl blocks (definitions only).
                        let Some(name_node) = member.child_by_field_name("name") else {
                            continue;
                        };
                        let name = name_node.utf8_text(self.text.as_bytes())?.to_owned();
                        member_types.push((
                            owner_qual.clone(),
                            owner_key.clone(),
                            name,
                            cfg_label(member, self.text).or_else(|| impl_cfg.clone()),
                            member,
                        ));
                    }
                    _ => {}
                }
            }
        }
        self.emit_collected_methods(&methods)?;
        self.emit_collected_member_types(&member_types)?;

        let mut cursor = root.walk();
        for child in root.named_children(&mut cursor) {
            self.tick(depth)?;
            if child.kind() != "use_declaration" {
                continue;
            }
            let Some(arg) = child.child_by_field_name("argument") else {
                continue;
            };
            let evidence_id = self.emit_evidence(self.span(child));
            for path in use_paths(arg, self.text, self.limits.max_depth)? {
                self.out.imports.push(Import {
                    file: self.source.project_relative_path.clone(),
                    module: module_path.to_vec(),
                    path,
                    evidence: evidence_id.clone(),
                });
            }
        }
        Ok(())
    }

    /// Emits the methods inside a trait body, declared or defined, grouped
    /// by `(owner_qual, name)` so cfg-gated duplicates get stable suffixes.
    fn emit_method_definitions(
        &mut self,
        body: Node,
        owner_qual: &str,
        owner_key: &EntityKey,
        depth: usize,
    ) -> Result<(), AdapterError> {
        let mut methods = Vec::new();
        let mut types = Vec::new();
        let mut cursor = body.walk();
        for member in body.named_children(&mut cursor) {
            self.tick(depth)?;
            match member.kind() {
                "function_item" | "function_signature_item" => {
                    let Some(name_node) = member.child_by_field_name("name") else {
                        continue;
                    };
                    let name = name_node.utf8_text(self.text.as_bytes())?.to_owned();
                    methods.push((
                        owner_qual.to_owned(),
                        owner_key.clone(),
                        name,
                        cfg_label(member, self.text),
                        member,
                    ));
                }
                "type_item" => {
                    // Associated type definitions/aliases (e.g. `type Item = ...;`
                    // in impls, or associated type defaults in traits). Definitions only.
                    let Some(name_node) = member.child_by_field_name("name") else {
                        continue;
                    };
                    let name = name_node.utf8_text(self.text.as_bytes())?.to_owned();
                    types.push((
                        owner_qual.to_owned(),
                        owner_key.clone(),
                        name,
                        cfg_label(member, self.text),
                        member,
                    ));
                }
                _ => {}
            }
        }
        self.emit_collected_methods(&methods)?;
        self.emit_collected_member_types(&types)?;
        Ok(())
    }

    fn emit_collected_methods(
        &mut self,
        methods: &[(String, EntityKey, String, Option<String>, Node)],
    ) -> Result<(), AdapterError> {
        let mut counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        let mut seen: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        for (owner_qual, _, name, _, _) in methods {
            *counts
                .entry((owner_qual.as_str(), name.as_str()))
                .or_default() += 1;
        }
        for (owner_qual, owner_key, name, cfg, member) in methods {
            let key = (owner_qual.as_str(), name.as_str());
            let occurrence = seen.entry(key).or_default();
            *occurrence += 1;
            let tag = if counts[&key] > 1 {
                cfg.clone().or_else(|| Some(occurrence.to_string()))
            } else {
                None
            };
            let method_qual = match tag {
                Some(tag) => format!("{owner_qual}::{name}::{tag}"),
                None => format!("{owner_qual}::{name}"),
            };
            let evidence_id = self.emit_evidence(self.span(*member));
            let entity_kind =
                if has_attribute_attrs(&preceding_attributes(*member), self.text, "test") {
                    EntityKind::Test
                } else {
                    EntityKind::Function
                };
            let method_key = self.emit_entity(
                entity_kind,
                &method_qual,
                *member,
                Some(signature(*member, self.text)),
            );
            self.emit_relationship(
                RelationshipKind::Contains,
                owner_key,
                &method_key,
                evidence_id,
            );
            if let Some(body) = (*member).child_by_field_name("body") {
                self.emit_nested_functions(body, &method_qual, &method_key, 0)?;
            }
        }
        Ok(())
    }

    fn emit_collected_member_types(
        &mut self,
        types: &[(String, EntityKey, String, Option<String>, Node)],
    ) -> Result<(), AdapterError> {
        let mut counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        let mut seen: BTreeMap<(&str, &str), usize> = BTreeMap::new();
        for (owner_qual, _, name, _, _) in types {
            *counts
                .entry((owner_qual.as_str(), name.as_str()))
                .or_default() += 1;
        }
        for (owner_qual, owner_key, name, cfg, member) in types {
            let key = (owner_qual.as_str(), name.as_str());
            let occurrence = seen.entry(key).or_default();
            *occurrence += 1;
            let tag = if counts[&key] > 1 {
                cfg.clone().or_else(|| Some(occurrence.to_string()))
            } else {
                None
            };
            let qual = match tag {
                Some(tag) => format!("{owner_qual}::{name}::{tag}"),
                None => format!("{owner_qual}::{name}"),
            };
            let evidence_id = self.emit_evidence(self.span(*member));
            let type_key = self.emit_entity(
                EntityKind::Type,
                &qual,
                *member,
                Some(signature(*member, self.text)),
            );
            self.emit_relationship(
                RelationshipKind::Contains,
                owner_key,
                &type_key,
                evidence_id,
            );
        }
        Ok(())
    }

    /// Emits `function_item` definitions nested inside a function or method
    /// body. RFC 0001 §4 allows `Function -> Function` for `CONTAINS`.
    fn emit_nested_functions(
        &mut self,
        body: Node,
        owner_qual: &str,
        owner_key: &EntityKey,
        depth: usize,
    ) -> Result<(), AdapterError> {
        let mut nested = Vec::new();
        // A loop, because expressions can be nested deeper than any stack is.
        let mut stack = vec![body];
        while let Some(node) = stack.pop() {
            if node.kind() == "function_item" {
                if let Some(name) = field_text(node, "name", self.text) {
                    nested.push((name.to_owned(), cfg_label(node, self.text), node));
                }
                continue;
            }
            let start = stack.len();
            let mut cursor = node.walk();
            let inside = node.named_children(&mut cursor);
            stack
                .extend(inside.filter(|child| !matches!(child.kind(), "impl_item" | "trait_item")));
            stack[start..].reverse();
        }
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for (name, _, _) in &nested {
            *counts.entry(name.clone()).or_default() += 1;
        }
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        for (name, cfg, child) in nested {
            self.tick(depth)?;
            let occurrence = seen.entry(name.clone()).or_default();
            *occurrence += 1;
            let tag = if counts[name.as_str()] > 1 {
                cfg.or_else(|| Some(occurrence.to_string()))
            } else {
                None
            };
            let qual = match tag {
                Some(tag) => format!("{owner_qual}::{name}::{tag}"),
                None => format!("{owner_qual}::{name}"),
            };
            let evidence_id = self.emit_evidence(self.span(child));
            let nested_key = self.emit_entity(
                EntityKind::Function,
                &qual,
                child,
                Some(signature(child, self.text)),
            );
            self.emit_relationship(
                RelationshipKind::Contains,
                owner_key,
                &nested_key,
                evidence_id,
            );
            if let Some(inner_body) = child.child_by_field_name("body") {
                self.emit_nested_functions(inner_body, &qual, &nested_key, depth + 1)?;
            }
        }
        Ok(())
    }

    fn finish(mut self) -> AdapterOutput {
        self.out.stats = AdapterStats {
            nodes_visited: self.nodes,
            elapsed_ms: self.started.elapsed().as_millis() as u64,
        };
        self.out.batch = ExtractionBatch {
            entities: self.entities.into_values().collect(),
            relationships: self.relationships.into_values().collect(),
            evidence: self.evidence.into_values().collect(),
        };
        self.out
    }
}

fn extract_rust(
    source: &SourceArtifact,
    ctx: &ExtractionContext,
    limits: &ParseLimits,
) -> Result<AdapterOutput, AdapterError> {
    let started = Instant::now();
    if source.bytes.len() > limits.max_bytes {
        return Err(AdapterError::SizeLimit {
            actual: source.bytes.len(),
            limit: limits.max_bytes,
        });
    }
    let text = std::str::from_utf8(&source.bytes)?;

    let mut parser = Parser::new();
    let language = tree_sitter_rust::LANGUAGE;
    parser
        .set_language(&language.into())
        .map_err(|e| AdapterError::Parser(e.to_string()))?;
    let Some(tree) = parser.parse(text, None) else {
        return Err(AdapterError::Parser("tree-sitter returned no tree".into()));
    };
    let root = tree.root_node();
    let mut extractor = Extractor::new(source, ctx, limits, text);
    let (package_path, crate_name) = ctx.package_for(&source.project_relative_path);
    let module_path = module_path_from_file(package_path, crate_name);
    let mut docs = Vec::new();
    let mut out = match extractor.visit_module(root, &module_path, 0) {
        Ok(()) => {
            docs = std::mem::take(&mut extractor.docs);
            extractor.finish()
        }
        Err(err) => {
            let mut out = extractor.finish();
            out.add_error(err.in_file(&source.project_relative_path));
            out
        }
    };
    out.syntax = crate::syntax_facts::collect(root, text);
    docs.sort_by_key(|doc| doc.start_byte);
    out.syntax.docs = docs;
    out.syntax.module = Some(derive_entity_key(
        &ctx.scope.project_id,
        EntityKind::Module.as_str(),
        &module_path.join("::"),
    ));
    if root.has_error() || root.is_missing() {
        let error = AdapterError::Parser("the file has syntax errors".into());
        out.add_error(error.in_file(&source.project_relative_path));
    }
    out.stats.elapsed_ms = started.elapsed().as_millis() as u64;
    Ok(out)
}

/// Trait name for a qualified name: the module path is dropped because it depends
/// on imports, generic arguments are kept because `From<A>` and `From<B>` differ.
fn trait_segment(text: &str) -> String {
    let (path, args) = text.split_at(text.find('<').unwrap_or(text.len()));
    let mut out = path.rsplit("::").next().unwrap_or(path).trim().to_owned();
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let mut space = false;
    for c in args.chars() {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        // Keep only the spaces that separate two words (`dyn Any`, `&'a str`).
        if space && is_word(c) && out.ends_with(is_word) {
            out.push(' ');
        }
        space = false;
        out.push(c);
    }
    out
}

/// The comment that documents `node`: `///` or `/**` before an item, `//!` or `/*!` at
/// the start of a module.
fn doc_comment(node: Node, text: &str, entity: &EntityKey) -> Option<DocComment> {
    let starts = |node: &Node, markers: [&str; 2], not: [&str; 3]| {
        let text = child_text(*node, text);
        markers.iter().any(|marker| text.starts_with(marker))
            && !not.iter().any(|marker| text.starts_with(marker))
    };
    let (mut first, mut last) = (None, None);
    if matches!(node.kind(), "source_file" | "declaration_list") {
        let mut cursor = node.walk();
        for child in node.named_children(&mut cursor) {
            match child.kind() {
                "line_comment" | "block_comment" => {
                    if starts(&child, ["//!", "/*!"], ["\0"; 3]) {
                        first.get_or_insert(child);
                        last = Some(child);
                    }
                }
                "inner_attribute_item" => {}
                _ => break,
            }
        }
    } else {
        let mut previous = node.prev_named_sibling();
        while let Some(sibling) = previous {
            match sibling.kind() {
                "line_comment" | "block_comment" => {
                    if starts(&sibling, ["///", "/**"], ["////", "/***", "/**/"]) {
                        last.get_or_insert(sibling);
                        first = Some(sibling);
                    }
                }
                "attribute_item" => {}
                _ => break,
            }
            previous = sibling.prev_named_sibling();
        }
    }
    let (first, last) = (first?, last?);
    let end = first.start_byte() + text[first.start_byte()..last.end_byte()].trim_end().len();
    Some(DocComment {
        entity: entity.clone(),
        start_byte: first.start_byte() as u32,
        end_byte: end as u32,
    })
}

/// Tokens under `node` in their order, without comments and without what `skip` names.
fn tokens<'a>(node: Node, text: &'a str, skip: impl Fn(Node) -> bool) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut stack = vec![node];
    while let Some(node) = stack.pop() {
        if matches!(node.kind(), "line_comment" | "block_comment") || skip(node) {
            continue;
        }
        // Literals are single tokens: whitespace inside them is significant.
        if node.child_count() == 0 || node.kind().ends_with("literal") {
            out.push(&text[node.byte_range()]);
        } else {
            let mut cursor = node.walk();
            let start = stack.len();
            stack.extend(node.children(&mut cursor));
            stack[start..].reverse();
        }
    }
    out
}

/// Hash of the tokens under `body`, so comments and re-indentation do not count.
fn body_hash(body: Node, text: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    for token in tokens(body, text, |_| false) {
        hasher.update(token.as_bytes());
        hasher.update(&[0]);
    }
    hasher.finalize().to_hex().to_string()
}

/// The whole header of an item: everything but its body and attributes, with one space
/// between tokens.
fn signature(item: Node, text: &str) -> String {
    let body = item.child_by_field_name("body");
    let skip = |node: Node| node.kind() == "attribute_item" || Some(node) == body;
    let mut tokens = tokens(item, text, skip);
    if tokens.last() == Some(&";") {
        tokens.pop();
    }
    tokens.join(" ")
}

fn field_text<'a>(node: Node, field: &str, text: &'a str) -> Option<&'a str> {
    node.child_by_field_name(field)
        .map(|child| child_text(child, text))
}

fn child_text<'a>(node: Node, text: &'a str) -> &'a str {
    node.utf8_text(text.as_bytes()).unwrap_or("")
}

/// Outer attributes in tree-sitter-rust are sibling `attribute_item` nodes
/// immediately preceding the annotated item, not children of that item.
fn preceding_attributes(node: Node) -> Vec<Node> {
    let mut attrs = Vec::new();
    let mut current = node.prev_sibling();
    while let Some(prev) = current {
        if prev.kind() == "attribute_item" {
            attrs.push(prev);
            current = prev.prev_sibling();
        } else {
            break;
        }
    }
    attrs
}

fn has_attribute_attrs(attrs: &[Node], text: &str, name: &str) -> bool {
    let needle = format!("#[{name}");
    attrs
        .iter()
        .any(|c| child_text(*c, text).trim_start().starts_with(&needle))
}

/// Extracts the inner expression of `#[cfg(...)]`.
fn cfg_expression(attrs: &[Node], text: &str) -> Option<String> {
    for attr in attrs {
        let raw = child_text(*attr, text).trim();
        if let Some(inner) = raw
            .strip_prefix("#[cfg(")
            .and_then(|s| s.strip_suffix(")]"))
        {
            return Some(inner.trim().to_owned());
        }
    }
    None
}

fn cfg_label(node: Node, text: &str) -> Option<String> {
    let expr = cfg_expression(&preceding_attributes(node), text)?;
    let normalized: String = expr.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(match normalized.as_str() {
        "unix" => "unix".into(),
        "windows" => "windows".into(),
        "not(any(unix, windows))" | "not(windows)" => "other".into(),
        "test" => "test".into(),
        _ => {
            let slug: String = normalized
                .chars()
                .filter(|c| c.is_ascii_alphanumeric())
                .map(|c| c.to_ascii_lowercase())
                .take(24)
                .collect();
            if slug.len() >= 2 {
                slug
            } else {
                blake3::hash(normalized.as_bytes())
                    .to_hex()
                    .chars()
                    .take(8)
                    .collect()
            }
        }
    })
}

fn base_type_name(type_text: &str) -> String {
    let without_generics = type_text.split('<').next().unwrap_or(type_text).trim();
    without_generics
        .rsplit("::")
        .next()
        .unwrap_or(without_generics)
        .trim()
        .to_owned()
}

/// How a type that this module does not declare is written, without its generic arguments. The
/// `::` in front of `::std::string::String` is no name, so it is left out. `<A as B>::C` has
/// nothing before its `<` and stays whole.
fn foreign_type_path(type_text: &str) -> String {
    let text = type_text.trim();
    let text = text.strip_prefix("::").unwrap_or(text).trim_start();
    match text.split('<').next().map(str::trim) {
        Some(path) if !path.is_empty() => path.to_owned(),
        _ => text.split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

/// Flattens a `use` argument tree into absolute/relative path strings.
fn use_paths(node: Node, text: &str, limit: usize) -> Result<Vec<String>, AdapterError> {
    fn walk(
        node: Node,
        prefix: &str,
        text: &str,
        (depth, limit): (usize, usize),
        out: &mut Vec<String>,
    ) -> Result<(), AdapterError> {
        if depth > limit {
            return Err(AdapterError::NestingLimit { limit });
        }
        let deeper = (depth + 1, limit);
        match node.kind() {
            "identifier" => {
                let name = child_text(node, text);
                let joined = if prefix.is_empty() {
                    name.to_owned()
                } else {
                    format!("{prefix}::{name}")
                };
                out.push(joined);
            }
            "scoped_identifier" => {
                let path = node
                    .child_by_field_name("path")
                    .map(|p| child_text(p, text).trim().to_owned())
                    .unwrap_or_default();
                let name = node
                    .child_by_field_name("name")
                    .map(|n| child_text(n, text).trim().to_owned())
                    .unwrap_or_default();
                let joined = if path.is_empty() {
                    name
                } else {
                    format!("{path}::{name}")
                };
                let full = if prefix.is_empty() {
                    joined
                } else {
                    format!("{prefix}::{joined}")
                };
                out.push(full);
            }
            "use_as_clause" => {
                if let Some(path) = node.child_by_field_name("path") {
                    walk(path, prefix, text, deeper, out)?;
                }
            }
            // Everything in the module, or the module itself.
            "use_wildcard" | "self" => {
                let path = node
                    .named_child(0)
                    .map_or("", |path| child_text(path, text));
                let parts = [prefix, path.trim()];
                let parts: Vec<&str> = parts.into_iter().filter(|s| !s.is_empty()).collect();
                if !parts.is_empty() {
                    out.push(parts.join("::"));
                }
            }
            "scoped_use_list" | "use_list" => {
                let base = node
                    .child_by_field_name("path")
                    .map(|p| child_text(p, text).trim().to_owned())
                    .unwrap_or_default();
                let new_prefix = if base.is_empty() {
                    prefix.to_owned()
                } else if prefix.is_empty() {
                    base
                } else {
                    format!("{prefix}::{base}")
                };
                let mut cursor = node.walk();
                for child in node.named_children(&mut cursor) {
                    if child.kind() != "scoped_use_list" || child.kind() != "use_list" {
                        walk(child, &new_prefix, text, deeper, out)?;
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(node, "", text, (0, limit), &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::imports::connect;
    use cie_core::GapReason;
    use cie_core::ids::{derive_project_id, derive_tenant_id};
    use cie_core::syntax::CallForm;
    use cie_core::{RevisionId, TenantScope};
    use std::collections::BTreeSet;

    fn ctx() -> ExtractionContext {
        let tenant = derive_tenant_id("tenant-rust");
        let project = derive_project_id(&tenant, "proj-rust");
        ExtractionContext::new(
            TenantScope::new(tenant, project),
            RevisionId::from_raw("rev-rust"),
            "walkdir",
        )
    }

    fn artifact(path: &str, src: &str) -> SourceArtifact {
        SourceArtifact {
            id: cie_core::ArtifactId::from_raw(format!("artifact:{path}")),
            project_relative_path: path.into(),
            content_hash: blake3::hash(src.as_bytes()).to_hex().to_string(),
            bytes: src.as_bytes().to_vec(),
            language: Language::rust(),
        }
    }

    #[test]
    fn module_path_mapping() {
        assert_eq!(
            module_path_from_file("src/lib.rs", "walkdir"),
            vec!["walkdir"]
        );
        assert_eq!(
            module_path_from_file("src/dent.rs", "walkdir"),
            vec!["walkdir", "dent"]
        );
        assert_eq!(
            module_path_from_file("src/tests/mod.rs", "walkdir"),
            vec!["walkdir", "tests"]
        );
        assert_eq!(
            module_path_from_file("src/tests/recursive.rs", "walkdir"),
            vec!["walkdir", "tests", "recursive"]
        );
        for (path, expected) in [
            ("src/os/mod.rs", "walkdir::os"),
            ("src/os/unix/mod.rs", "walkdir::os::unix"),
            ("src/os/unix/metadata.rs", "walkdir::os::unix::metadata"),
            (
                "src/os/unix/metadata/common.rs",
                "walkdir::os::unix::metadata::common",
            ),
            ("tests/cli.rs", "walkdir::tests::cli"),
            ("tests/common/mod.rs", "walkdir::tests::common"),
        ] {
            assert_eq!(module_path_from_file(path, "walkdir").join("::"), expected);
        }
    }

    #[test]
    fn workspace_members_are_qualified_by_their_own_crate() {
        let ctx = ctx()
            .with_package("crates/foo", "foo")
            .with_package("crates/foo/macros", "foo_macros");
        for (path, expected) in [
            ("src/lib.rs", "walkdir"),
            ("crates/foo/src/lib.rs", "foo"),
            ("crates/foo/src/a/b.rs", "foo::a::b"),
            ("crates/foo/macros/src/lib.rs", "foo_macros"),
            // A shared name prefix is not a shared directory.
            ("crates/foobar/x.rs", "walkdir::crates::foobar::x"),
        ] {
            let out = RustAdapter::default()
                .extract(&artifact(path, ""), &ctx)
                .expect("extract");
            assert_eq!(out.batch.entities[0].qualified_name, expected, "{path}");
        }
    }

    fn functions(src: &str) -> BTreeMap<String, Entity> {
        RustAdapter::default()
            .extract(&artifact("src/a.rs", src), &ctx())
            .expect("extract")
            .batch
            .entities
            .into_iter()
            .filter(|e| e.kind == EntityKind::Function)
            .map(|e| (e.qualified_name.clone(), e))
            .collect()
    }

    #[test]
    fn a_type_of_elsewhere_gives_a_name_without_empty_parts() {
        let all = functions(
            "impl P for ::std::string::String { fn f() {} } \
             impl<T> P for :: alloc::vec::Drain<'_, T> { fn f() {} } \
             impl P for std::fmt::Error { fn f() {} } \
             impl ::m::Q<u8> for other::Foo<T> { fn f() {} } \
             impl P for <u8 as\n  X>::Y { fn f() {} }",
        );
        assert_eq!(
            all.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "walkdir::a::<u8 as X>::Y::<P>::f",
                "walkdir::a::alloc::vec::Drain::<P>::f",
                "walkdir::a::other::Foo::<Q<u8>>::f",
                "walkdir::a::std::fmt::Error::<P>::f",
                "walkdir::a::std::string::String::<P>::f",
            ]
        );
    }

    #[test]
    fn trait_methods_are_identified_by_their_trait() {
        let display = "impl fmt::Display for T { fn fmt(&self) {} }";
        let debug = "impl Debug for T { fn fmt(&self) {} }";
        let own = "impl T { fn fmt(&self) {} }";
        let from = "impl From<io::Error> for T { fn from() {} } impl From< &'a  str > for T { fn from() {} }";
        let all = functions(&format!("struct T; {display} {debug} {own} {from}"));
        assert_eq!(
            all.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "walkdir::a::T::<Debug>::fmt",
                "walkdir::a::T::<Display>::fmt",
                "walkdir::a::T::<From<&'a str>>::from",
                "walkdir::a::T::<From<io::Error>>::from",
                "walkdir::a::T::fmt",
            ]
        );
        assert!(all.values().all(|e| e.name == "fmt" || e.name == "from"));
        // Neither order nor the presence of siblings changes a key.
        let reordered = functions(&format!("struct T; {own} {debug} {display}"));
        let alone = functions(&format!("struct T; {display}"));
        for other in [&reordered, &alone] {
            for (name, entity) in other {
                assert_eq!(entity.key, all[name].key);
            }
        }
    }

    #[test]
    fn cfg_on_the_impl_distinguishes_methods() {
        let all = functions(
            "struct T; #[cfg(unix)] impl T { fn f() {} } #[cfg(windows)] impl T { fn f() {} }",
        );
        assert_eq!(
            all.keys().map(String::as_str).collect::<Vec<_>>(),
            ["walkdir::a::T::f::unix", "walkdir::a::T::f::windows"]
        );
        assert!(all.values().all(|e| e.name == "f"));
    }

    #[test]
    fn content_hash_follows_the_body_only() {
        let hash = |src: &str| {
            let all = functions(src);
            assert_eq!(all.len(), 1, "{src}");
            all.into_values().next().expect("one").content_hash
        };
        let base = hash("fn f() { g(1); }");
        assert!(base.is_some());
        // Renamed, re-indented, moved and commented code keeps its hash.
        assert_eq!(
            base,
            hash("fn renamed(x: u8) {\n    // why\n    g( 1 );\n}")
        );
        assert_eq!(base, hash("struct T; impl T { fn f() { g(1); } }"));
        assert_ne!(base, hash("fn f() { g(2); }"));
        assert_ne!(
            hash(r#"fn f() { g("a b") }"#),
            hash(r#"fn f() { g("ab") }"#)
        );
        assert_ne!(
            hash(r#"fn f() { g("a  b") }"#),
            hash(r#"fn f() { g("a b") }"#)
        );
    }

    #[test]
    fn a_signature_is_the_whole_header() {
        let signature = |src: &str| {
            let out = RustAdapter::default().extract(&artifact("src/lib.rs", src), &ctx());
            let entities = out.expect("extract").batch.entities;
            let items = entities
                .into_iter()
                .filter(|e| e.kind != EntityKind::Module);
            let item = items.min_by_key(|e| e.qualified_name.len());
            item.and_then(|e| e.signature).expect("signature")
        };
        let long = "pub fn f<T>( // why\n    a: T,\n    #[allow(unused)] b: u8,\n) -> u8\n\
                    where\n    T: Copy, /* so */\n{ b }";
        assert_eq!(
            signature(long),
            "pub fn f < T > ( a : T , b : u8 , ) -> u8 where T : Copy ,"
        );
        // Neither attributes, nor comments, nor the body, nor line breaks count.
        assert_eq!(
            signature("#[inline]\n/// Doc.\npub fn f(a: u8) { 1 }"),
            signature("pub fn f(\n    a: u8) { /* 2 */ 2 }")
        );
        // What stands in a text counts.
        let with = |text: &str| signature(&format!("fn f(a: [u8; {{ g(\"{text}\") }}]) {{}}"));
        assert_ne!(with("a b"), with("a  b"));
        assert_eq!(
            signature("struct S<T>(T) where T: Copy;"),
            "struct S < T > where T : Copy"
        );
        assert_eq!(signature("struct S;"), "struct S");
        assert_eq!(signature("trait A: B { fn c(); }"), "trait A : B");
        assert_eq!(signature("type A = Vec<u8>;"), "type A = Vec < u8 >");
    }

    fn imports(path: &str, src: &str) -> Vec<(String, String)> {
        let out = RustAdapter::default().extract(&artifact(path, src), &ctx());
        let AdapterOutput { batch, imports, .. } = out.expect("extract");
        let name = |key: &EntityKey| {
            batch
                .entities
                .iter()
                .find(|e| &e.key == key)
                .expect("endpoint exists")
                .qualified_name
                .clone()
        };
        let found = connect(&imports, &batch.entities, &Default::default(), &ctx());
        let mut out: Vec<_> = found
            .iter()
            .map(|r| (name(&r.source), name(&r.target)))
            .collect();
        out.sort();
        out
    }

    #[test]
    fn imports_belong_to_the_module_that_declares_them() {
        let edge = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        assert_eq!(
            imports(
                "src/lib.rs",
                "mod util { pub fn f() {} } mod inner { use crate::util::f; }"
            ),
            vec![edge("walkdir::inner", "walkdir::util")]
        );
        assert_eq!(
            imports(
                "src/a.rs",
                "mod x { pub fn f() {} } mod y { use super::x::f; mod z { use super::super::x; } }"
            ),
            vec![
                edge("walkdir::a::y", "walkdir::a::x"),
                edge("walkdir::a::y::z", "walkdir::a::x"),
            ]
        );
        // `super` climbs from the importing module; it is not `self`.
        assert_eq!(
            imports("src/a.rs", "mod x { pub fn f() {} } use super::x::f;"),
            vec![]
        );
        // Own items and paths above the crate root produce no edge.
        assert_eq!(
            imports("src/lib.rs", "struct T; use crate::T; use super::super::x;"),
            vec![]
        );
    }

    #[test]
    fn extracts_item_definitions_with_structural_evidence() {
        let src = r#"
use crate::error::Error;
pub struct Widget;
fn private_free() {}
pub(crate) fn crate_visible() {}
trait Contract {
    fn required(&self);
    fn provided(&self) {}
}
impl Widget {
    pub fn open(&self) -> Result<(), Error> { Ok(()) }
    fn helper(&self) {}
    pub(crate) fn internal(&self) {}
}
impl Contract for Widget {
    fn required(&self) {}
}
#[test]
fn works() { assert!(true); }
"#;
        let out = RustAdapter::default()
            .extract(&artifact("src/lib.rs", src), &ctx())
            .expect("extract");
        assert!(!out.degraded, "{:?}", out.errors);
        let names: BTreeSet<&str> = out
            .batch
            .entities
            .iter()
            .map(|e| e.qualified_name.as_str())
            .collect();
        for expected in [
            "walkdir",
            "walkdir::Widget",
            "walkdir::Contract",
            "walkdir::private_free",
            "walkdir::crate_visible",
            "walkdir::Widget::open",
            "walkdir::Widget::helper",
            "walkdir::Widget::internal",
            "walkdir::Contract::provided",
            "walkdir::Widget::<Contract>::required",
            "walkdir::works",
        ] {
            assert!(names.contains(expected), "missing {expected}: {names:?}");
        }
        let required = out
            .batch
            .entities
            .iter()
            .find(|e| e.qualified_name == "walkdir::Contract::required")
            .expect("calls through the trait resolve to its declaration");
        assert_eq!(required.content_hash, None, "a declaration has no body");
        assert!(out.batch.evidence.iter().all(|e| {
            e.static_grade == Some(EvidenceGrade::Structural)
                && e.method == EvidenceMethod::SyntaxTree
        }));
        assert!(out.batch.relationships.iter().all(|r| {
            matches!(
                r.kind,
                RelationshipKind::Contains | RelationshipKind::Imports
            ) && !r.evidence.is_empty()
        }));
        // Every CONTAINS edge resolves to an emitted entity (no dangling owner).
        let keys: BTreeSet<&str> = out.batch.entities.iter().map(|e| e.key.as_str()).collect();
        for r in &out.batch.relationships {
            assert!(keys.contains(r.source.as_str()), "{:?}", r.kind);
            assert!(keys.contains(r.target.as_str()), "{:?}", r.kind);
        }
    }

    #[test]
    fn syntax_facts_locate_calls_impls_and_supertraits() {
        let src = r#"
#[cfg(any(unix, windows))]
trait Sub: fmt::Debug + Base<u8> { fn f(&self) { free(1); } }
impl<T> m::Sub for &Widget<T> { fn f(&self) { self.x.go(); a::B::<u8>::new(); (self.cb)(); } }
impl !Send for Widget {}
macro_rules! m { ($e:expr) => { hidden($e) } }
fn g() { m!(self.deep(T::inner(2)), name); pass(f); }
"#;
        let facts = RustAdapter::default()
            .extract(&artifact("src/lib.rs", src), &ctx())
            .expect("extract")
            .syntax;
        let calls: Vec<_> = facts
            .calls
            .iter()
            .map(|c| {
                assert_eq!(&src[c.start_byte as usize..c.end_byte as usize], c.name);
                (c.name.as_str(), c.form.clone())
            })
            .collect();
        assert_eq!(
            calls,
            [
                ("free", CallForm::Free),
                ("go", CallForm::Method),
                ("new", CallForm::Path("B".into())),
                ("deep", CallForm::Method),
                ("inner", CallForm::Path("T".into())),
                ("pass", CallForm::Free),
            ]
        );
        let at = |byte: u32| {
            let rest = &src[byte as usize..];
            let end = rest.find(|c: char| !c.is_alphanumeric());
            &rest[..end.expect("end")]
        };
        let impls: Vec<_> = facts
            .impls
            .iter()
            .map(|i| (at(i.trait_byte), at(i.type_byte)))
            .collect();
        assert_eq!(impls, [("Sub", "Widget")]);
        let supers: Vec<_> = facts
            .supertraits
            .iter()
            .map(|s| (at(s.sub_byte), at(s.super_byte)))
            .collect();
        assert_eq!(supers, [("Sub", "Debug"), ("Sub", "Base")]);
    }

    #[test]
    fn a_variable_named_raw_is_not_a_syntax_error() {
        let src = "fn f(raw: &T) { g(&raw.id, &raw); let p = &raw const x; }";
        let out = RustAdapter::default()
            .extract(&artifact("src/lib.rs", src), &ctx())
            .expect("extract");
        assert!(!out.degraded, "{:?}", out.errors);
    }

    #[test]
    fn cfg_duplicates_get_stable_disambiguators() {
        let src = r#"
#[cfg(unix)]
pub fn device_num() -> u64 { 1 }
#[cfg(windows)]
pub fn device_num() -> u64 { 2 }
#[cfg(not(any(unix, windows)))]
pub fn device_num() -> u64 { 3 }
"#;
        let out = RustAdapter::default()
            .extract(&artifact("src/util.rs", src), &ctx())
            .expect("extract");
        let names: BTreeSet<&str> = out
            .batch
            .entities
            .iter()
            .map(|e| e.qualified_name.as_str())
            .collect();
        for expected in [
            "walkdir::util::device_num::unix",
            "walkdir::util::device_num::windows",
            "walkdir::util::device_num::other",
        ] {
            assert!(names.contains(expected), "missing {expected}: {names:?}");
        }
    }

    #[test]
    fn syntax_errors_are_degraded_without_panicking() {
        let src = "pub struct Broken { fn ??? } pub fn ok() {}";
        let out = RustAdapter::default()
            .extract(&artifact("src/lib.rs", src), &ctx())
            .expect("error-tolerant extraction");
        assert!(out.degraded);
        assert!(
            out.batch
                .entities
                .iter()
                .any(|e| e.qualified_name == "walkdir::ok")
        );
    }

    /// Any file may be read, so none may make the program end with a full stack.
    #[test]
    fn deep_nesting_is_a_gap_and_no_crash() {
        let nested = |open: &str, close: &str, count| open.repeat(count) + &close.repeat(count);
        let small_stack = std::thread::Builder::new().stack_size(256 * 1024);
        let test = move || {
            for (text, limited) in [
                (nested("mod m { ", "}", 250), false),
                (nested("mod m { ", "}", 5_000), true),
                (nested("fn f() { ", "}", 300), true),
                // Modules inside functions are not read, so nothing is left out here.
                (nested("mod m { trait T { fn f() { ", "} } }", 300), false),
                (format!("use {};", nested("a::{", "}", 5_000)), true),
                (format!("impl T for {}u8 {{}}", "&".repeat(50_000)), false),
                (format!("fn f() {{ {} }}", nested("(", ")", 50_000)), false),
                (
                    format!("fn f() {{ g!{}; }}", nested("(", ")", 50_000)),
                    false,
                ),
            ] {
                let source = artifact("src/lib.rs", &text);
                let out = RustAdapter::default().extract(&source, &ctx()).unwrap();
                let start = &text[..20];
                let found = out.errors.iter().map(|gap| gap.reason);
                let found = found.filter(|reason| *reason != GapReason::ParserFailed);
                let expected = limited.then_some(GapReason::NestingLimit);
                assert_eq!(
                    found.collect::<Vec<_>>(),
                    Vec::from_iter(expected),
                    "{start}"
                );
            }
        };
        small_stack.spawn(test).unwrap().join().unwrap();
    }

    #[test]
    fn size_limit_is_enforced() {
        let limits = ParseLimits {
            max_bytes: 8,
            ..ParseLimits::default()
        };
        let err = RustAdapter::new(limits)
            .extract(&artifact("src/lib.rs", "pub fn too_big() {}"), &ctx())
            .unwrap_err();
        assert!(matches!(err, AdapterError::SizeLimit { .. }));
    }
}
