//! Who may state what (ADR 0024, section 6). What no permission allows is refused.

use crate::default_static_ceiling_for_method;
use cie_core::{
    CieError, Evidence, EvidenceGrade, EvidenceMethod, Fingerprint, ProducerRef, RelationshipKind,
    Result, Stage,
};
use serde::{Deserialize, Serialize};

fn refused(message: String) -> CieError {
    CieError::NotPermitted(message)
}

/// What one producer may state with one method.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Unchecked")]
pub struct Permission {
    producer: String,
    stage: Stage,
    /// Sorted by name.
    kinds: Vec<RelationshipKind>,
    method: EvidenceMethod,
    highest: EvidenceGrade,
    verifier: Option<String>,
}

/// A permission as somebody wrote it down.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Unchecked {
    producer: String,
    stage: Stage,
    kinds: Vec<RelationshipKind>,
    method: EvidenceMethod,
    highest: EvidenceGrade,
    verifier: Option<String>,
}

impl TryFrom<Unchecked> for Permission {
    type Error = CieError;

    fn try_from(raw: Unchecked) -> Result<Self> {
        let verifier = raw.verifier.as_deref();
        let permission = Self::new(raw.producer, raw.stage, raw.kinds, raw.method, raw.highest)?;
        match verifier {
            Some(verifier) => permission.accepted_by(verifier),
            None => permission.alone(),
        }
    }
}

impl Permission {
    /// Everything but the verifier. A kind of another stage cannot be permitted.
    fn new(
        producer: impl Into<String>,
        stage: Stage,
        mut kinds: Vec<RelationshipKind>,
        method: EvidenceMethod,
        highest: EvidenceGrade,
    ) -> Result<Self> {
        let producer = producer.into();
        if producer.is_empty() || kinds.is_empty() {
            return Err(refused("a permission needs a producer and a kind".into()));
        }
        if let Some(kind) = kinds.iter().find(|kind| kind.stage() != Some(stage)) {
            let stage = stage.as_str();
            let message = format!("{producer} cannot get {kind} in the {stage} stage");
            return Err(refused(message));
        }
        if default_static_ceiling_for_method(&method).is_none_or(|ceiling| highest > ceiling) {
            return Err(refused(format!("{method:?} never proves {highest}")));
        }
        kinds.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        kinds.dedup();
        Ok(Self {
            producer,
            stage,
            kinds,
            method,
            highest,
            verifier: None,
        })
    }

    fn accepted_by(mut self, verifier: &str) -> Result<Self> {
        if self.highest != EvidenceGrade::Verified || verifier.is_empty() {
            return Err(refused("only `Verified` has a verifier".into()));
        }
        self.verifier = Some(verifier.to_owned());
        Ok(self)
    }

    fn alone(self) -> Result<Self> {
        if self.highest == EvidenceGrade::Verified {
            return Err(refused("`Verified` needs a verifier".into()));
        }
        Ok(self)
    }

    /// For facts that the producer finds without anybody accepting them.
    pub fn stated(
        producer: &str,
        stage: Stage,
        kinds: Vec<RelationshipKind>,
        method: EvidenceMethod,
        highest: EvidenceGrade,
    ) -> Result<Self> {
        Self::new(producer, stage, kinds, method, highest)?.alone()
    }

    /// For facts that are `Verified` once `verifier` has accepted them.
    pub fn verified(
        producer: &str,
        stage: Stage,
        kinds: Vec<RelationshipKind>,
        method: EvidenceMethod,
        verifier: &str,
    ) -> Result<Self> {
        let highest = EvidenceGrade::Verified;
        Self::new(producer, stage, kinds, method, highest)?.accepted_by(verifier)
    }

    pub fn producer(&self) -> &str {
        &self.producer
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    pub fn kinds(&self) -> &[RelationshipKind] {
        &self.kinds
    }

    pub fn method(&self) -> &EvidenceMethod {
        &self.method
    }
}

/// All permissions of a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Vec<Permission>", into = "Vec<Permission>")]
pub struct Permissions(Vec<Permission>);

impl TryFrom<Vec<Permission>> for Permissions {
    type Error = CieError;

    fn try_from(all: Vec<Permission>) -> Result<Self> {
        Self::new(all)
    }
}

impl From<Permissions> for Vec<Permission> {
    fn from(all: Permissions) -> Self {
        all.0
    }
}

/// The part that one stage is bound by.
#[derive(Serialize)]
struct OfStage<'a>(Vec<&'a Permission>);

impl Fingerprint for OfStage<'_> {
    const DOMAIN: &'static str = "cie:permissions";
}

impl Permissions {
    /// The order does not count. A producer has one permission for each method and stage.
    pub fn new(mut all: Vec<Permission>) -> Result<Self> {
        let key = |p: &Permission| (p.stage, p.producer.clone(), format!("{:?}", p.method));
        all.sort_by_cached_key(key);
        if let Some(pair) = all.windows(2).find(|pair| key(&pair[0]) == key(&pair[1])) {
            let (producer, method) = (&pair[0].producer, &pair[0].method);
            let message = format!("{producer} has two permissions for {method:?}");
            return Err(refused(message));
        }
        Ok(Self(all))
    }

    /// What a new project starts with. A change here needs a migration of its own, which gives
    /// the new table to the projects that still have the old one.
    pub fn standard() -> Self {
        use EvidenceGrade::{Declared, Inferred, Structural};
        use EvidenceMethod as M;
        use RelationshipKind as K;
        let documents = |method, highest| {
            let kinds = vec![K::Documents];
            Permission::stated("cie-documents", Stage::Syntax, kinds, method, highest)
        };
        let all = [
            Permission::stated(
                "cie-rust-tree-sitter",
                Stage::Syntax,
                vec![K::Contains, K::Imports],
                M::SyntaxTree,
                Structural,
            ),
            Permission::stated(
                "cie-cargo-manifest",
                Stage::Syntax,
                vec![K::Contains, K::DependsOn],
                M::Manifest,
                Declared,
            ),
            documents(M::SyntaxTree, Structural),
            documents(M::DocumentReference, Declared),
            documents(M::Heuristic, Inferred),
            Permission::stated(
                "cie-semantic-heuristics",
                Stage::Semantic,
                vec![K::Calls, K::Tests],
                M::Heuristic,
                Inferred,
            ),
            Permission::verified(
                "rust-analyzer",
                Stage::Semantic,
                vec![
                    K::Calls,
                    K::References,
                    K::Defines,
                    K::Implements,
                    K::Extends,
                    K::Overrides,
                ],
                M::SemanticIndex,
                "cie-resolver",
            ),
        ];
        let all: Result<Vec<Permission>> = all.into_iter().collect();
        all.and_then(Self::new).expect("a table that a test reads")
    }

    pub fn all(&self) -> &[Permission] {
        &self.0
    }

    /// Whether the producer may do anything in this stage. If not, it need not be started.
    pub fn allows(&self, producer: &str, stage: Stage) -> bool {
        let mut all = self.0.iter();
        all.any(|p| p.stage == stage && p.producer == producer)
    }

    /// Of the permissions of one stage. Vectors have none, because they hold no evidence.
    pub fn fingerprint(&self, stage: Stage) -> Option<String> {
        let of_stage = self.0.iter().filter(|p| p.stage == stage).collect();
        (stage != Stage::Vectors).then(|| OfStage(of_stage).fingerprint())
    }

    /// Refuses evidence for a relationship of this kind unless a permission covers all of it.
    /// `signers` are the components of this run with their exact versions; nobody else signs.
    pub fn check(
        &self,
        evidence: &Evidence,
        kind: &RelationshipKind,
        signers: &[ProducerRef],
    ) -> Result<()> {
        let (producer, method) = (&evidence.producer, &evidence.method);
        let signed = [Some(producer), evidence.verifier.as_ref()];
        let stranger = signed.into_iter().flatten().find(|s| !signers.contains(s));
        if let Some(ProducerRef { name, version }) = stranger {
            return Err(refused(format!(
                "{name} {version} takes no part in this run"
            )));
        }
        let mut all = self.0.iter();
        let permission = all
            .find(|p| p.producer == producer.name && p.method == *method && p.kinds.contains(kind));
        let Some(permission) = permission else {
            let message = format!("{} may not state {kind} by {method:?}", producer.name);
            return Err(refused(message));
        };
        let highest = permission.highest;
        if let Some(actual) = evidence.static_grade.filter(|grade| *grade > highest) {
            return Err(CieError::GradeCeilingExceeded {
                producer: producer.name.clone(),
                ceiling: highest,
                actual,
            });
        }
        let verifier = evidence.verifier.as_ref().map(|verifier| &verifier.name);
        if verifier.is_some() && verifier != permission.verifier.as_ref() {
            let message = format!("the facts of {} have another verifier", producer.name);
            return Err(refused(message));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use EvidenceMethod as M;
    use RelationshipKind as K;
    use cie_core::{EvidenceId, EvidenceRef, RevisionId};

    fn call(change: impl FnOnce(&mut Evidence)) -> Evidence {
        let mut evidence = Evidence {
            id: EvidenceId::from_raw(""),
            method: M::SemanticIndex,
            static_grade: Some(EvidenceGrade::Verified),
            confidence: None,
            producer: ProducerRef::new("rust-analyzer", "1"),
            verifier: Some(ProducerRef::new("cie-resolver", "1")),
            revision: RevisionId::from_raw("r"),
            reference: EvidenceRef::IndexRecord {
                locator: "src/lib.rs:1:1".into(),
            },
        };
        change(&mut evidence);
        evidence
    }

    #[test]
    fn only_what_is_listed_is_allowed() {
        let signers = [
            ProducerRef::new("rust-analyzer", "1"),
            ProducerRef::new("cie-resolver", "1"),
            ProducerRef::new("cie-semantic-heuristics", "1"),
            ProducerRef::new("other", "1"),
        ];
        let check = |kind: &K, change: fn(&mut Evidence)| {
            Permissions::standard().check(&call(change), kind, &signers)
        };
        check(&K::Calls, |_| ()).unwrap();
        type Change = fn(&mut Evidence);
        let refused: [(&str, K, Change); 9] = [
            ("another kind", K::Tests, |_| ()),
            ("a kind of another stage", K::Contains, |_| ()),
            ("another method", K::Calls, |e| e.method = M::Heuristic),
            ("an unknown producer", K::Calls, |e| {
                e.producer.name = "other".into()
            }),
            ("a producer that did not run", K::Calls, |e| {
                e.producer.name = "cie-rust-tree-sitter".into();
            }),
            ("another version", K::Calls, |e| {
                e.producer.version = "2".into()
            }),
            ("another verifier", K::Calls, |e| {
                e.verifier = Some(ProducerRef::new("other", "1"));
            }),
            ("another version of the verifier", K::Calls, |e| {
                e.verifier = Some(ProducerRef::new("cie-resolver", "2"));
            }),
            ("a guess that is too sure", K::Calls, |e| {
                e.producer.name = "cie-semantic-heuristics".into();
                e.method = M::Heuristic;
                e.static_grade = Some(EvidenceGrade::Structural);
                e.verifier = None;
            }),
        ];
        for (name, kind, change) in refused {
            assert!(check(&kind, change).is_err(), "{name}");
        }
    }

    #[test]
    fn a_wrong_permission_cannot_be_made_or_read() {
        let (syntax, semantic) = (Stage::Syntax, Stage::Semantic);
        let (verified, inferred) = (EvidenceGrade::Verified, EvidenceGrade::Inferred);
        let stated = |stage, kind: K, method, grade| {
            Permission::stated("p", stage, vec![kind], method, grade).is_ok()
        };
        assert!(stated(semantic, K::Calls, M::Heuristic, inferred));
        assert!(!stated(syntax, K::Calls, M::Heuristic, inferred));
        assert!(!stated(Stage::Vectors, K::Calls, M::Heuristic, inferred));
        assert!(!stated(semantic, K::DeployedIn, M::Heuristic, inferred));
        assert!(!stated(semantic, K::Calls, M::SemanticIndex, verified));
        assert!(!stated(
            syntax,
            K::Contains,
            M::SyntaxTree,
            EvidenceGrade::Declared
        ));
        assert!(!stated(semantic, K::Calls, M::RuntimeObservation, inferred));

        let standard = Permissions::standard();
        let text = serde_json::to_string(&standard).unwrap();
        assert_eq!(
            serde_json::from_str::<Permissions>(&text).unwrap(),
            standard
        );
        for (old, new) in [
            ("\"CALLS\"", "\"CONTAINS\""),
            ("\"cie-resolver\"", "null"),
            ("\"verifier\"", "\"verifer\""),
        ] {
            assert!(text.contains(old));
            let wrong = text.replace(old, new);
            assert!(
                serde_json::from_str::<Permissions>(&wrong).is_err(),
                "{old}"
            );
        }
        let twice = [standard.all(), standard.all()].concat();
        assert!(Permissions::new(twice).is_err());
    }

    #[test]
    fn each_stage_has_a_fingerprint_of_its_own() {
        let standard = Permissions::standard();
        let mut fewer = standard.all().to_vec();
        fewer.reverse();
        assert_eq!(Permissions::new(fewer.clone()).unwrap(), standard);
        fewer.retain(|p| p.producer() != "rust-analyzer");
        let fewer = Permissions::new(fewer).unwrap();
        let same = |stage| standard.fingerprint(stage) == fewer.fingerprint(stage);
        assert!(same(Stage::Syntax) && !same(Stage::Semantic));
        assert_eq!(standard.fingerprint(Stage::Vectors), None);
        assert!(!fewer.allows("rust-analyzer", Stage::Semantic));
        assert!(!standard.allows("rust-analyzer", Stage::Syntax));
    }
}
