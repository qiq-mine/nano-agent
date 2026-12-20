//! Reserved node names and separator constants shared across the workspace.

/// Name of the virtual entry node.
pub const START: &str = "__start__";
/// Name of the virtual exit node.
pub const END: &str = "__end__";
/// Implicit root channel key used when a state schema has no fields.
pub const ROOT: &str = "__root__";
/// Separator between namespace levels.
pub const NS_SEP: &str = "|";
/// Separator between a namespace and a task id.
pub const NS_END: &str = ":";
/// Reserved key holding interrupts in graph outputs.
pub const INTERRUPT: &str = "__interrupt__";

/// Returns `true` when `name` is one of the reserved virtual node names.
pub fn is_reserved_node_name(name: &str) -> bool {
    name == START || name == END
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_names_match_public_constants() {
        assert_eq!(START, "__start__");
        assert_eq!(END, "__end__");
        assert_eq!(ROOT, "__root__");
        assert_eq!(INTERRUPT, "__interrupt__");
        assert!(is_reserved_node_name(START));
        assert!(is_reserved_node_name(END));
        assert!(!is_reserved_node_name(ROOT));
        assert!(!is_reserved_node_name("worker"));
    }
}
