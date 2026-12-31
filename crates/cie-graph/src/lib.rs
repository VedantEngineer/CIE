#![forbid(unsafe_code)]

//! What the graph of a revision can be asked, whatever stores it.

pub mod graph;
mod lookup;
mod state;
mod traversal;

pub use graph::{GraphError, filter_relationships, parse_entity_kind, parse_relationship_kind};
pub use lookup::{EntityInfo, GraphNames, NameMatch, PathInfo, find_entities, find_paths};
pub use state::GRAPH_MODEL_VERSION;
pub use traversal::{
    Direction, FoundEdge, GraphLevels, Traversal, TraversalLimit, TraversalLimits,
    TraversalRequest, TraversedEdge, TraversedNode, needs_index, traverse_levels,
};
