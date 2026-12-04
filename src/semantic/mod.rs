pub mod cache;
pub mod graph;
mod node;
mod relation;
mod snapshot;

pub use cache::{
    CacheError, CacheMutationReport, CacheNodeContext, CachedSemanticNode, SelectionRead,
    SemanticCache,
};
pub use graph::{
    CollectionCompleteness, LARGE_TREE_RELATION_CANDIDATE_LIMIT, RelationCandidate,
    RelationPriorityContext, RelationPriorityReason, RelationSchedule, RelationalSemanticGraph,
    collection_completeness, format_relations, schedule_on_demand_relations,
    schedule_relation_candidates, targeted_relation_candidates,
};
pub use node::{
    BackendLocator, BackendLocatorError, DebugInfo, Geometry, MacAxLocator, RuntimeNodeId,
    SemanticAction, SemanticCapability, SemanticNode, SemanticRole, SemanticState, TextInputKind,
    TreeTruncation, WindowsUiaLocator,
};
pub use relation::{
    BackendRelation, RelationState, SemanticRelation, SemanticRelationKind, SemanticRelationTarget,
};
pub(crate) use snapshot::RuntimeIdAllocator;

fn state_read_unavailable(states: &[SemanticState], truncations: &[TreeTruncation]) -> bool {
    truncations.iter().any(|t| {
        matches!(
            t,
            TreeTruncation::ReadFailure {
                operation: "read states",
                ..
            } | TreeTruncation::OperationTimeout {
                operation: "read states",
                ..
            }
        )
    }) || states.iter().any(|s| {
        matches!(s,
            SemanticState::Other(value) if value == "defunct" || value == "stale")
    })
}

/// AX Showing is a public component state, not a geometry/occlusion inference.
pub fn showing_state_readback(
    states: &[SemanticState],
    truncations: &[TreeTruncation],
    interfaces: &[String],
) -> (&'static str, Option<bool>) {
    if state_read_unavailable(states, truncations) {
        ("unavailable", None)
    } else if states
        .iter()
        .any(|s| matches!(s, SemanticState::Other(value) if value == "showing"))
    {
        ("known", Some(true))
    } else if interfaces.iter().any(|interface| interface == "Component") {
        ("known", Some(false))
    } else {
        ("not_exposed", None)
    }
}

/// A missing flag is false only for a publicly checkable object and a good read.
/// This does not interpret an action's effect or a task's completion.
pub fn checked_state_readback(
    role: &SemanticRole,
    states: &[SemanticState],
    truncations: &[TreeTruncation],
) -> (&'static str, Option<bool>) {
    if state_read_unavailable(states, truncations) {
        return ("unavailable", None);
    }
    if states.contains(&SemanticState::Indeterminate) {
        return ("indeterminate", None);
    }
    if states.contains(&SemanticState::Checked) {
        return ("known", Some(true));
    }
    if matches!(role, SemanticRole::CheckBox | SemanticRole::RadioButton)
        || states
            .iter()
            .any(|s| matches!(s, SemanticState::Other(value) if value == "checkable"))
    {
        ("known", Some(false))
    } else {
        ("not_exposed", None)
    }
}

/// Preview read provenance. An absent value is never proof of an empty field.
pub fn value_read_status(
    value: Option<&str>,
    kind: Option<TextInputKind>,
    interfaces: &[String],
    truncations: &[TreeTruncation],
) -> &'static str {
    if kind == Some(TextInputKind::Password) {
        return "redacted";
    }
    if truncations.iter().any(|t| {
        matches!(
            t,
            TreeTruncation::ReadFailure {
                operation: "read value",
                ..
            } | TreeTruncation::OperationTimeout {
                operation: "read value",
                ..
            }
        )
    }) {
        return "unavailable";
    }
    if let Some(value) = value {
        return if value.is_empty() {
            "known_empty"
        } else {
            "known"
        };
    }
    if interfaces.iter().any(|i| i == "Value")
        || (interfaces.iter().any(|i| i == "Text")
            && interfaces.iter().any(|i| i == "EditableText"))
    {
        "not_requested"
    } else {
        "not_exposed"
    }
}
