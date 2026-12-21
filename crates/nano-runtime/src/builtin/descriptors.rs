//! Built-in tool descriptors for Policy v2.

use nano_prebuilt::{
    DataClass, Effect, ExecutionLocation, Idempotency, Reversibility, TargetScope, ToolDescriptor,
};
use serde_json::json;

/// Returns the built-in descriptor for `name`, if this runtime knows the tool.
pub fn builtin_descriptor(name: &str) -> Option<ToolDescriptor> {
    Some(match name {
        "ls" => read_tool("ls", "List a directory.", &["path"]),
        "read_file" | "read" => read_tool("read_file", "Read a file.", &["path"]),
        "glob" => read_tool("glob", "Match files by glob.", &["base"]),
        "grep" => read_tool("grep", "Search file contents.", &["base"]),
        "write_file" | "write" => write_tool("write_file", "Write a file.", &["path"]),
        "edit_file" | "edit" => write_tool("edit_file", "Edit a file.", &["path"]),
        "execute" => execute_tool(),
        "task" => task_tool(),
        "write_todos" => write_tool("write_todos", "Replace the current todo list.", &[]),
        "compact_conversation" => {
            write_tool("compact_conversation", "Compact conversation history.", &[])
        }
        _ => return None,
    })
}

/// Returns the descriptor for `name`, or an undeclared descriptor.
pub fn descriptor_for(name: &str) -> ToolDescriptor {
    builtin_descriptor(name).unwrap_or_else(|| {
        ToolDescriptor::undeclared(name, "", json!({ "type": "object", "properties": {} }))
    })
}

fn read_tool(name: &str, description: &str, paths: &[&str]) -> ToolDescriptor {
    let mut descriptor = base(name, description, vec![Effect::Read], paths);
    descriptor.reversibility = Reversibility::Reversible;
    descriptor.idempotency = Idempotency::Idempotent;
    descriptor.data_classes = vec![DataClass::Internal];
    descriptor
}

fn write_tool(name: &str, description: &str, paths: &[&str]) -> ToolDescriptor {
    let mut descriptor = base(name, description, vec![Effect::WriteLocal], paths);
    descriptor.reversibility = Reversibility::Unknown;
    descriptor.idempotency = Idempotency::NonIdempotent;
    descriptor
}

fn execute_tool() -> ToolDescriptor {
    let mut descriptor = base(
        "execute",
        "Execute a command.",
        vec![Effect::Exec],
        &["cwd"],
    );
    descriptor.execution_location = ExecutionLocation::HostExec;
    descriptor.reversibility = Reversibility::Irreversible;
    descriptor.idempotency = Idempotency::NonIdempotent;
    descriptor.argument_commands = vec!["argv".into(), "command".into()];
    descriptor.target_scope.commands = vec!["argv".into()];
    descriptor
}

fn task_tool() -> ToolDescriptor {
    let mut descriptor = base(
        "task",
        "Delegate a prompt to a named sub-agent.",
        vec![Effect::External],
        &[],
    );
    descriptor.reversibility = Reversibility::Unknown;
    descriptor.idempotency = Idempotency::Unknown;
    descriptor
}

fn base(name: &str, description: &str, effects: Vec<Effect>, paths: &[&str]) -> ToolDescriptor {
    ToolDescriptor {
        name: name.into(),
        description: description.into(),
        parameters: json!({ "type": "object" }),
        effects,
        reversibility: Reversibility::Unknown,
        data_classes: vec![DataClass::Internal],
        target_scope: TargetScope {
            paths: paths.iter().map(|path| (*path).to_owned()).collect(),
            hosts: Vec::new(),
            commands: Vec::new(),
        },
        idempotency: Idempotency::Unknown,
        execution_location: ExecutionLocation::ApplicationCallback,
        argument_paths: paths.iter().map(|path| (*path).to_owned()).collect(),
        argument_hosts: Vec::new(),
        argument_commands: Vec::new(),
    }
}
