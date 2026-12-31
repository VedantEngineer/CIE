use cie_core::{ArtifactKind, Language};
use std::collections::BTreeSet;

/// Default path and size policy applied before an artifact is stored.
#[derive(Debug, Clone)]
pub struct IngestRules {
    pub max_file_bytes: u64,
    pub ignored_dirs: BTreeSet<String>,
    pub ignored_files: BTreeSet<String>,
    pub secret_files: BTreeSet<String>,
    pub vendored_dirs: BTreeSet<String>,
    pub generated_dirs: BTreeSet<String>,
}

impl IngestRules {
    /// Changes whenever a rule does. The rules for `*.gen.rs` and for kinds are part of the
    /// code; whoever changes them raises the number.
    pub fn fingerprint(&self) -> String {
        const NUMBER: &str = "1";
        let size = self.max_file_bytes.to_string();
        let mut fields = vec![NUMBER.to_owned(), size];
        for list in [
            &self.ignored_dirs,
            &self.ignored_files,
            &self.secret_files,
            &self.vendored_dirs,
            &self.generated_dirs,
        ] {
            fields.push(list.len().to_string());
            fields.extend(list.iter().cloned());
        }
        let fields: Vec<&str> = fields.iter().map(String::as_str).collect();
        let hash = crate::ids::derive_hash("cie:ingest-rules", &fields);
        hash.to_hex().to_string()
    }
}

impl Default for IngestRules {
    fn default() -> Self {
        Self {
            max_file_bytes: 8 * 1024 * 1024,
            ignored_dirs: [
                ".git",
                "target",
                "node_modules",
                ".idea",
                ".vscode",
                "dist",
                "build",
            ]
            .map(str::to_owned)
            .into_iter()
            .collect(),
            ignored_files: [".DS_Store", "*.swp", "*.tmp"]
                .map(str::to_owned)
                .into_iter()
                .collect(),
            secret_files: [
                ".env",
                ".env.*",
                "*.pem",
                "*.key",
                "*.p12",
                "*.pfx",
                "id_rsa",
                "id_dsa",
                "id_ecdsa",
                "id_ed25519",
            ]
            .map(str::to_owned)
            .into_iter()
            .collect(),
            vendored_dirs: ["vendor", "third_party", "third-party"]
                .map(str::to_owned)
                .into_iter()
                .collect(),
            generated_dirs: ["generated"].map(str::to_owned).into_iter().collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkipReason {
    IgnoredPath,
    SecretPath,
    TooLarge,
}

impl SkipReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::IgnoredPath => "ignored_path",
            Self::SecretPath => "secret_path",
            Self::TooLarge => "too_large",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathDecision {
    pub skip: Option<SkipReason>,
    pub generated: bool,
    pub vendored: bool,
    pub kind: ArtifactKind,
    pub language: Option<Language>,
}

fn matches_pattern(name: &str, pattern: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        name.starts_with(prefix)
    } else if let Some(suffix) = pattern.strip_prefix('*') {
        name.ends_with(suffix)
    } else {
        name == pattern
    }
}

fn matches_any(name: &str, patterns: &BTreeSet<String>) -> bool {
    patterns
        .iter()
        .any(|pattern| matches_pattern(name, pattern))
}

impl IngestRules {
    /// Applies path rules. Size is checked separately by the caller.
    pub fn decide_path(&self, path: &str) -> PathDecision {
        let parts: Vec<&str> = path.split('/').collect();
        let file_name = parts.last().copied().unwrap_or("");

        if matches_any(file_name, &self.secret_files) {
            return PathDecision {
                skip: Some(SkipReason::SecretPath),
                generated: false,
                vendored: false,
                kind: ArtifactKind::Configuration,
                language: None,
            };
        }
        if parts
            .iter()
            .take(parts.len().saturating_sub(1))
            .any(|part| self.ignored_dirs.contains(*part))
            || matches_any(file_name, &self.ignored_files)
        {
            return PathDecision {
                skip: Some(SkipReason::IgnoredPath),
                generated: false,
                vendored: false,
                kind: ArtifactKind::SourceFile,
                language: None,
            };
        }

        let vendored = parts.iter().any(|part| self.vendored_dirs.contains(*part));
        let generated = parts.iter().any(|part| self.generated_dirs.contains(*part))
            || file_name.ends_with(".gen.rs");

        let lower = file_name.to_ascii_lowercase();
        let (kind, language) = if lower.ends_with(".rs") {
            (ArtifactKind::SourceFile, Some(Language::rust()))
        } else if lower.ends_with(".md") || lower.ends_with(".txt") {
            (ArtifactKind::Document, None)
        } else if lower.ends_with(".toml")
            || lower.ends_with(".json")
            || lower.ends_with(".yaml")
            || lower.ends_with(".yml")
            || lower.ends_with(".lock")
        {
            (ArtifactKind::Configuration, None)
        } else {
            (ArtifactKind::SourceFile, None)
        };

        PathDecision {
            skip: None,
            generated,
            vendored,
            kind,
            language,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_paths_are_skipped() {
        let rules = IngestRules::default();
        assert_eq!(rules.decide_path(".env").skip, Some(SkipReason::SecretPath));
        assert_eq!(
            rules.decide_path("config/.env.production").skip,
            Some(SkipReason::SecretPath)
        );
        assert_eq!(
            rules.decide_path("keys/server.pem").skip,
            Some(SkipReason::SecretPath)
        );
    }

    #[test]
    fn ignored_paths_are_skipped() {
        let rules = IngestRules::default();
        assert_eq!(
            rules.decide_path("target/debug/main.rs").skip,
            Some(SkipReason::IgnoredPath)
        );
        assert_eq!(
            rules.decide_path("node_modules/pkg/index.js").skip,
            Some(SkipReason::IgnoredPath)
        );
    }

    #[test]
    fn labels_and_kinds_are_stable() {
        let rules = IngestRules::default();
        let decision = rules.decide_path("vendor/foo.rs");
        assert!(decision.vendored);
        assert_eq!(decision.kind, ArtifactKind::SourceFile);
        assert_eq!(decision.language, Some(Language::rust()));

        let decision = rules.decide_path("generated/parser.gen.rs");
        assert!(decision.generated);
        assert_eq!(decision.kind, ArtifactKind::SourceFile);

        assert_eq!(rules.decide_path("README.md").kind, ArtifactKind::Document);
        assert_eq!(
            rules.decide_path("Cargo.toml").kind,
            ArtifactKind::Configuration
        );
    }
}
