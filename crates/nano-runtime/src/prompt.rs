//! Default harness system prompt assembly.

use crate::middleware::{HarnessContext, MiddlewareStack};

const CORE_GUIDELINES: &str = "\
Work in small verified steps. Understand the request before changing files. \
For complex tasks, write todos first. Prefer real paths and evidence. \
If a tool fails, inspect the error instead of retrying blindly.";

/// Builds the harness system prompt from the caller prompt and middleware fragments.
pub fn build_harness_prompt(
    base: Option<&str>,
    ctx: &HarnessContext<'_>,
    stack: &MiddlewareStack,
) -> String {
    let mut parts = Vec::new();
    if let Some(base) = base
        && !base.trim().is_empty()
    {
        parts.push(base.trim().to_owned());
    }
    parts.push(CORE_GUIDELINES.to_owned());
    parts.extend(stack.system_prompts(ctx));
    parts.join("\n\n")
}
