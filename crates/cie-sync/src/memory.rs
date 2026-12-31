//! What parsing showed of single files, so that an edit parses one file and not all.

use cie_core::RevisionId;
use cie_ingestion::content_hash;
use cie_parsing::{AdapterOutput, ExtractionContext};
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Files that this many runs did not need are forgotten.
const ROUNDS: u64 = 8;

struct Entry {
    round: u64,
    output: AdapterOutput,
}

/// Holds only what the same file would always give. Lives as long as the program.
#[derive(Default)]
pub struct Memory {
    files: Mutex<HashMap<String, Entry>>,
    round: AtomicU64,
    parsed: AtomicU64,
}

impl Memory {
    /// How many files were parsed because they were not known.
    pub fn parsed(&self) -> u64 {
        self.parsed.load(Ordering::Relaxed)
    }

    /// Everything but the revision that the facts of a file depend on. The numbers and limits
    /// are the same as long as the program runs.
    pub(crate) fn key(ctx: &ExtractionContext, path: &str, hash: &str) -> String {
        let (relative, name) = ctx.package_for(path);
        let fields = [ctx.scope.project_id.as_str(), path, relative, name, hash];
        content_hash(fields.join("\0").as_bytes())
    }

    pub(crate) fn begin(&self) {
        let round = self.round.fetch_add(1, Ordering::Relaxed) + 1;
        let mut files = self
            .files
            .lock()
            .expect("nothing panics while it holds this");
        files.retain(|_, entry| entry.round + ROUNDS >= round);
    }

    pub(crate) fn recall(&self, key: &str, revision: &RevisionId) -> Option<AdapterOutput> {
        let mut files = self
            .files
            .lock()
            .expect("nothing panics while it holds this");
        let entry = files.get_mut(key)?;
        entry.round = self.round.load(Ordering::Relaxed);
        let mut output = entry.output.clone();
        drop(files);
        belongs_to(&mut output, revision);
        Some(output)
    }

    pub(crate) fn keep(&self, key: String, output: &AdapterOutput) {
        self.parsed.fetch_add(1, Ordering::Relaxed);
        // The clock stopped it, so another time it may be more.
        if output.errors.iter().any(|gap| !gap.reason.is_final()) {
            return;
        }
        let entry = Entry {
            round: self.round.load(Ordering::Relaxed),
            output: output.clone(),
        };
        let mut files = self
            .files
            .lock()
            .expect("nothing panics while it holds this");
        files.insert(key, entry);
    }
}

/// Evidence names its revision, and with it its identifier changes.
fn belongs_to(output: &mut AdapterOutput, revision: &RevisionId) {
    let mut ids = BTreeMap::new();
    for evidence in &mut output.batch.evidence {
        evidence.revision = revision.clone();
        let old = std::mem::replace(&mut evidence.id, cie_core::EvidenceId::from_raw(""));
        evidence.id = evidence.derived_id();
        ids.insert(old, evidence.id.clone());
    }
    let relationships = output.batch.relationships.iter_mut();
    let named = relationships.flat_map(|relationship| &mut relationship.evidence);
    let named = named.chain(output.imports.iter_mut().map(|import| &mut import.evidence));
    for id in named {
        if let Some(new) = ids.get(id) {
            *id = new.clone();
        }
    }
    let by_id = |a: &cie_core::Evidence, b: &cie_core::Evidence| a.id.cmp(&b.id);
    output.batch.evidence.sort_by(by_id);
    for relationship in &mut output.batch.relationships {
        relationship.evidence.sort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cie_core::{Gap, GapReason};

    #[test]
    fn a_file_is_known_as_long_as_it_is_used_and_was_read_to_its_end() {
        let memory = Memory::default();
        let revision = RevisionId::from_raw("r");
        memory.begin();
        for (key, reason) in [
            ("late", GapReason::TimeLimit),
            ("deep", GapReason::NestingLimit),
        ] {
            let output = AdapterOutput {
                errors: vec![Gap::new("a.rs", reason, "")],
                ..AdapterOutput::default()
            };
            memory.keep(key.into(), &output);
        }
        assert!(memory.recall("late", &revision).is_none());
        for _ in 0..3 * ROUNDS {
            memory.begin();
            assert!(memory.recall("deep", &revision).is_some());
        }
        for _ in 0..=ROUNDS {
            memory.begin();
        }
        assert!(memory.recall("deep", &revision).is_none());
        assert_eq!(memory.parsed(), 2);
    }
}
