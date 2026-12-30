//! Syntax facts handed from a language adapter to a semantic provider (ADR 0016) and
//! to the document reader (ADR 0020).
//! They locate the places a semantic index does not classify, such as which
//! reference is a call. They are transient and never persisted.

use crate::EntityKey;

/// How a call names its callee. Used only to narrow candidates for calls the
/// index could not resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallForm {
    /// `f(..)`
    Free,
    /// `Qualifier::f(..)`; the last path segment before the name.
    Path(String),
    /// `value.f(..)`
    Method,
}

/// The callee name of one call, as a byte range in the artifact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSite {
    pub name: String,
    pub start_byte: u32,
    pub end_byte: u32,
    pub form: CallForm,
}

/// A trait implementation block: its extent and where its two names start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImplSite {
    pub start_byte: u32,
    pub end_byte: u32,
    pub trait_byte: u32,
    pub type_byte: u32,
}

/// `trait Sub: Super`: where the two names start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SupertraitSite {
    pub sub_byte: u32,
    pub super_byte: u32,
}

/// The documentation comment of an entity, from its first to its last line. Attributes
/// and ordinary comments may stand in between.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocComment {
    pub entity: EntityKey,
    pub start_byte: u32,
    pub end_byte: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyntaxFacts {
    /// The module the whole file defines.
    pub module: Option<EntityKey>,
    /// Sorted by position.
    pub calls: Vec<CallSite>,
    pub impls: Vec<ImplSite>,
    pub supertraits: Vec<SupertraitSite>,
    pub docs: Vec<DocComment>,
}
