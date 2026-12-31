//! A section is known again by its text (ADR 0021).

use cie_core::{ArtifactId, ProjectId, RevisionId, TenantId, TenantScope};
use cie_documents::{Document, DocumentAdapter, DocumentContext, MarkdownAdapter};

#[test]
fn a_section_has_the_hash_of_its_text_alone() {
    let ctx = DocumentContext {
        scope: TenantScope::new(TenantId::from_raw("t"), ProjectId::from_raw("p")),
        revision: RevisionId::from_raw("r"),
        valid_from: 0,
    };
    let hashes = |text: &str| -> Vec<String> {
        let document = Document {
            artifact_id: &ArtifactId::from_raw("a"),
            path: "a.md",
            text,
        };
        let sections = MarkdownAdapter.sections(&document, &ctx);
        let hashes = sections.into_iter().map(|s| s.entity.content_hash);
        hashes.map(|hash| hash.expect("a hash")).collect()
    };
    let before = hashes("# One\n\nText.\n\n# Two\n\nMore.\n");
    let after = hashes("# One\n\nText, longer.\n\n# Two\n\nMore.\n");
    assert_eq!(before.len(), 2);
    assert_ne!(before[0], after[0]);
    // The second section moved, and is the same.
    assert_eq!(before[1], after[1]);
}
