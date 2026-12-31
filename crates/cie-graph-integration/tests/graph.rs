//! Facts in the project file: what is stored is what was found, for each revision apart.

mod common;

use cie_core::ids::{canonical_evidence_ref, derive_relationship_id};
use cie_core::{
    Entity, EvidenceGrade, EvidenceRef, ExtractionBatch, IndexCoverage, ProducerRef,
    RelationshipKind, RevisionId, RuntimeMode, TenantScope,
};
use cie_evidence::ProducerRegistration;
use cie_graph::filter_relationships;
use cie_sqlite_store::{SqliteStore, StoreError};
use cie_sync::Outcome;
use common::Project;
use common::file::{Facts, Guesses, accept, publish, scope, write};
use std::path::Path;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

async fn load(
    store: &SqliteStore,
    s: &TenantScope,
    revision: &RevisionId,
) -> TestResult<ExtractionBatch> {
    let snapshot = store.snapshot(s, revision).await?;
    Ok(snapshot.ok_or("not indexed")?.facts().await?)
}

#[tokio::test]
async fn stored_facts_are_those_that_were_found() -> TestResult {
    let folder = tempfile::tempdir()?;
    let store = SqliteStore::new(folder.path());
    let s = scope("walkdir");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/benchmark/walkdir");
    let (revision, files) = accept(&store, &s, &root).await?;
    let project = Project::at(s.clone(), revision.clone(), files).in_repository("project");
    let provider = Guesses::default();
    let indexer = cie_sync::Indexer {
        store: &store,
        provider: &provider,
        embedder: None,
        trusted: &[],
    };
    indexer.index(&s, &revision).await?;
    let stored = load(&store, &s, &revision).await?;
    let again = indexer.index(&s, &revision).await?;
    let present = (Outcome::Present, Outcome::Present);
    assert_eq!((again.syntax, again.semantic), present);
    assert_eq!(load(&store, &s, &revision).await?, stored);

    let producer = ProducerRef::new("stand-in", "1");
    let resolved = project.with_input(|input| cie_semantic::resolve(input, &[], &producer));
    let mut found = project.combined(&resolved);
    found.entities.sort_by(|a, b| a.key.cmp(&b.key));
    assert_eq!(stored.entities, found.entities);
    let ids = |batch: &ExtractionBatch| -> std::collections::BTreeSet<_> {
        batch.relationships.iter().map(|r| r.id.clone()).collect()
    };
    assert_eq!(ids(&stored), ids(&found));
    assert!(stored.relationships.iter().all(|r| !r.evidence.is_empty()));

    let at_least = |grade| {
        let (all, evidence) = (&stored.relationships, &stored.evidence);
        filter_relationships(all, evidence, grade, RuntimeMode::Exclude).len()
    };
    assert_eq!(
        at_least(EvidenceGrade::Inferred),
        stored.relationships.len()
    );
    assert!(at_least(EvidenceGrade::Structural) > 0);
    assert_eq!(at_least(EvidenceGrade::Verified), 0, "nothing was proven");

    let other = store.snapshot(&scope("other-tenant"), &revision).await;
    assert!(matches!(other, Err(StoreError::UnknownProject)));
    Ok(())
}

#[tokio::test]
async fn facts_belong_to_a_revision_and_only_registered_verifiers_prove() -> TestResult {
    let folder = tempfile::tempdir()?;
    let store = SqliteStore::new(folder.path());
    let s = scope("versioned-facts");
    let scip = ProducerRef::new("test-scip", "1");
    let trusted = vec![ProducerRegistration::new(
        scip.clone(),
        EvidenceGrade::Verified,
        true,
    )];
    let find = |batch: &ExtractionBatch, name: &str| -> Entity {
        let mut entities = batch.entities.iter();
        entities
            .find(|e| e.qualified_name == name)
            .cloned()
            .expect("entity")
    };
    let mut revisions = Vec::new();
    for (text, note, has_symbol) in [
        ("fn f(a: u8) {}\nfn g() { f(1) }\n", "first", false),
        (
            "fn f(a: u8, b: u8) {}\nfn g() { f(1, 2) }\n",
            "second",
            true,
        ),
    ] {
        let root = tempfile::tempdir()?;
        write(root.path(), &[("src/lib.rs", text)])?;
        let (revision, files) = accept(&store, &s, root.path()).await?;
        let project = Project::at(s.clone(), revision.clone(), files);
        let (mut f, g) = (
            find(&project.batch, "root::f"),
            find(&project.batch, "root::g"),
        );
        f.symbol = has_symbol.then(|| cie_core::SymbolId::new("test cargo widget 0.1.0 f()."));
        let reference = EvidenceRef::IndexRecord {
            locator: "src/lib.rs:2:10".into(),
        };
        let place = canonical_evidence_ref(&reference);
        let verifier = ProducerRef::new("test-verifier", "1");
        let evidence = cie_core::Evidence {
            id: cie_core::ids::derive_verified_id(&scip, &verifier, &revision, &place),
            method: cie_core::EvidenceMethod::SemanticIndex,
            static_grade: Some(EvidenceGrade::Verified),
            confidence: None,
            producer: scip.clone(),
            verifier: Some(verifier),
            revision: revision.clone(),
            reference,
        };
        let semantic = ExtractionBatch {
            relationships: vec![cie_core::Relationship {
                id: derive_relationship_id("CALLS", &g.key, &f.key, None),
                kind: RelationshipKind::Calls,
                source: g.key.clone(),
                target: f.key.clone(),
                attrs: [("note".to_owned(), note.into())].into(),
                evidence: vec![evidence.id.clone()],
            }],
            evidence: vec![evidence],
            entities: vec![f, g],
        };
        let facts = |trusted: &[ProducerRegistration]| Facts {
            syntax: project.batch.clone(),
            chunks: &[],
            semantic: semantic.clone(),
            coverage: IndexCoverage::default(),
            trusted: trusted.to_vec(),
        };
        let refused = publish(&store, &s, &revision, facts(&[])).await;
        assert!(refused.is_err(), "an unregistered producer proves nothing");
        let stored = load(&store, &s, &revision).await?;
        assert!(
            stored
                .relationships
                .iter()
                .all(|r| r.kind != RelationshipKind::Calls)
        );
        publish(&store, &s, &revision, facts(&trusted)).await?;
        assert_eq!(store.check(&s).await?, Vec::<String>::new());
        revisions.push(revision);
    }

    let first = load(&store, &s, &revisions[0]).await?;
    let second = load(&store, &s, &revisions[1]).await?;
    // `g` changed its body only; its key and signature are the same.
    let (before, after) = (find(&first, "root::g"), find(&second, "root::g"));
    assert_eq!(
        (&before.key, &before.signature),
        (&after.key, &after.signature)
    );
    assert!(before.content_hash.is_some() && after.content_hash.is_some());
    assert_ne!(before.content_hash, after.content_hash);
    for (batch, signature, note, has_symbol) in [
        (&first, "fn f ( a : u8 )", "first", false),
        (&second, "fn f ( a : u8 , b : u8 )", "second", true),
    ] {
        let f = find(batch, "root::f");
        assert_eq!(f.signature.as_deref(), Some(signature));
        assert_eq!(f.symbol.is_some(), has_symbol);
        // Relationships only cite evidence of the revision they are read at.
        let known: Vec<_> = batch.evidence.iter().map(|e| &e.id).collect();
        for r in &batch.relationships {
            assert!(!r.evidence.is_empty() && r.evidence.iter().all(|id| known.contains(&id)));
        }
        let verified = filter_relationships(
            &batch.relationships,
            &batch.evidence,
            EvidenceGrade::Verified,
            RuntimeMode::Exclude,
        );
        assert_eq!(verified.len(), 1);
        assert_eq!(verified[0].attrs["note"], note);
    }
    Ok(())
}
