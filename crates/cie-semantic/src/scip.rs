//! The part of the SCIP index format CIE reads (<https://github.com/sourcegraph/scip>).
//! Declared by hand so that no protobuf compiler is needed; unknown fields are skipped.

use prost::Message;

#[derive(Clone, PartialEq, Message)]
pub struct Index {
    #[prost(message, repeated, tag = "2")]
    pub documents: Vec<Document>,
}

#[derive(Clone, PartialEq, Message)]
pub struct Document {
    #[prost(string, tag = "1")]
    pub relative_path: String,
    #[prost(message, repeated, tag = "2")]
    pub occurrences: Vec<Occurrence>,
    /// 1 = columns count UTF-8 bytes; 0 = unspecified, written by older indexers
    /// that also count bytes. Others are not supported.
    #[prost(int32, tag = "6")]
    pub position_encoding: i32,
}

#[derive(Clone, PartialEq, Message)]
pub struct Occurrence {
    /// Zero-based `[line, start, end]` or `[line, start, end line, end]`.
    #[prost(int32, repeated, tag = "1")]
    pub range: Vec<i32>,
    #[prost(string, tag = "2")]
    pub symbol: String,
    #[prost(int32, tag = "3")]
    pub symbol_roles: i32,
}

impl Occurrence {
    pub fn is_definition(&self) -> bool {
        self.symbol_roles & 1 != 0
    }

    pub fn is_local(&self) -> bool {
        self.symbol.is_empty() || self.symbol.starts_with("local ")
    }
}

/// What a symbol names, read from its last descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolClass {
    Namespace,
    Type,
    Callable,
    Other,
}

pub fn symbol_class(symbol: &str) -> SymbolClass {
    if symbol.ends_with(").") {
        SymbolClass::Callable
    } else if symbol.ends_with('#') {
        SymbolClass::Type
    } else if symbol.ends_with('/') {
        SymbolClass::Namespace
    } else {
        SymbolClass::Other
    }
}
