//! What a revision was indexed with (ADR 0019).

/// Version of what the stored graph means. Raise it when the same source would give
/// other entities or relationships that must not be mixed with older ones. Version 2
/// separates packages, their versions and declarations (ADR 0018); version 3 adds
/// documents and chunks (ADR 0020); version 4 adds imports across files, whole signatures and
/// the repository (ADR 0021).
pub const GRAPH_MODEL_VERSION: i32 = 4;
