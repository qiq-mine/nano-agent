//! AgentDefinition identity, canonical version hash, and restore compatibility.

use nano_prebuilt::{ChatModel, ToolDescriptor};
use nano_types::{GraphError, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::builtin::PolicyEngine;
use crate::canonical::{canonical_json_bytes, sha256_hex};

/// Default definition id for compiled deep agents.
pub const DEFAULT_DEFINITION_ID: &str = "nano-agent";
/// Default definition version recorded on compiled agents.
pub const DEFAULT_DEFINITION_VERSION: &str = "0.2.0";

/// Model identity recorded on [`AgentDefinition`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentDefinitionModel {
    /// Provider label, such as `openai-compatible`.
    pub provider: String,
    /// Model name.
    pub name: String,
    /// Optional pin, such as a revision or digest.
    pub pin: Option<String>,
}

impl Default for AgentDefinitionModel {
    fn default() -> Self {
        Self {
            provider: "unspecified".into(),
            name: "unspecified".into(),
            pin: None,
        }
    }
}

impl AgentDefinitionModel {
    /// Builds a model identity.
    pub fn new(provider: impl Into<String>, name: impl Into<String>, pin: Option<String>) -> Self {
        Self {
            provider: provider.into(),
            name: name.into(),
            pin,
        }
    }

    /// Reads identity from a [`ChatModel`], using unspecified defaults.
    pub fn from_chat_model(model: &dyn ChatModel) -> Self {
        Self {
            provider: model.definition_provider().to_owned(),
            name: model.definition_model_name().to_owned(),
            pin: model.definition_model_pin().map(ToOwned::to_owned),
        }
    }
}

/// Frozen AgentDefinition recorded at compile time and checked on restore.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AgentDefinition {
    /// Compile-time stable id for a product definition family.
    pub definition_id: String,
    /// Human-readable monotonic or content version.
    pub definition_version: String,
    /// SHA-256 of the canonical JSON of the other fields.
    pub definition_hash: String,
    /// SHA-256 of the instruction text.
    pub instructions_hash: String,
    /// Model identity.
    pub model: AgentDefinitionModel,
    /// Registered tool descriptors, ordered by name.
    pub tools: Vec<ToolDescriptor>,
    /// Canonical policy hash.
    pub policy_hash: String,
    /// Middleware names in registration order.
    pub middleware: Vec<String>,
    /// Runtime profile hash, when a profile or environment is attached.
    pub runtime_profile_hash: Option<String>,
    /// Specialist manifest hash bound into the definition, when compiled from a specialist.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_hash: Option<String>,
}

/// Inputs used to compile an [`AgentDefinition`].
#[derive(Clone, Debug)]
pub struct AgentDefinitionInput {
    /// Compile-time stable id.
    pub definition_id: String,
    /// Human-readable version.
    pub definition_version: String,
    /// Instruction text hashed into `instructions_hash`.
    pub instructions: String,
    /// Model identity.
    pub model: AgentDefinitionModel,
    /// Registered tool descriptors.
    pub tools: Vec<ToolDescriptor>,
    /// Canonical policy hash.
    pub policy_hash: String,
    /// Middleware names in registration order.
    pub middleware: Vec<String>,
    /// Runtime profile hash, when present.
    pub runtime_profile_hash: Option<String>,
}

impl AgentDefinition {
    /// Builds a definition and fills [`Self::definition_hash`].
    pub fn compile(input: AgentDefinitionInput) -> Result<Self> {
        Self::compile_with_manifest(input, None)
    }

    /// Builds a definition bound to a specialist manifest hash.
    pub fn compile_with_manifest(
        mut input: AgentDefinitionInput,
        manifest_hash: Option<String>,
    ) -> Result<Self> {
        input
            .tools
            .sort_by(|left, right| left.name.cmp(&right.name));
        let mut definition = Self {
            definition_id: input.definition_id,
            definition_version: input.definition_version,
            definition_hash: String::new(),
            instructions_hash: sha256_hex(input.instructions.as_bytes()),
            model: input.model,
            tools: input.tools,
            policy_hash: input.policy_hash,
            middleware: input.middleware,
            runtime_profile_hash: input.runtime_profile_hash,
            manifest_hash,
        };
        definition.definition_hash = definition.compute_hash()?;
        Ok(definition)
    }

    /// Canonical SHA-256 of this definition, excluding `definition_hash`.
    pub fn compute_hash(&self) -> Result<String> {
        let mut payload = json!({
            "definition_id": self.definition_id,
            "definition_version": self.definition_version,
            "instructions_hash": self.instructions_hash,
            "model": self.model,
            "tools": self.tools,
            "policy_hash": self.policy_hash,
            "middleware": self.middleware,
            "runtime_profile_hash": self.runtime_profile_hash,
        });
        if let Some(manifest_hash) = &self.manifest_hash {
            payload["manifest_hash"] = json!(manifest_hash);
        }
        Ok(sha256_hex(&canonical_json_bytes(&payload)?))
    }
}

/// Canonical policy hash covering rules, attendance, TTLs, and reviewer flags.
pub fn policy_hash(policy: &PolicyEngine) -> Result<String> {
    let payload = json!({
        "rules": policy.rules(),
        "attendance": policy.attendance(),
        "bypass": policy.bypass(),
        "grant_ttl_ms": policy.grant_ttl_ms(),
        "approval_ttl_ms": policy.approval_ttl_ms(),
        "reviewer_enabled": policy.reviewer_enabled(),
        "reviewer_timeout_ms": policy.reviewer_timeout_ms(),
    });
    Ok(sha256_hex(&canonical_json_bytes(&payload)?))
}

/// Explicit migration that rebinds a session to the current definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefinitionMigration {
    /// Hash recorded on the old session. `None` migrates a session with no hash.
    pub from_hash: Option<String>,
    /// Why the caller is migrating. Recorded on the audit event.
    pub reason: String,
}

impl DefinitionMigration {
    /// Migrates a session that recorded `from_hash`.
    pub fn from_hash(from_hash: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            from_hash: Some(from_hash.into()),
            reason: reason.into(),
        }
    }

    /// Migrates a 0.1.x session that has no definition hash.
    pub fn unhashed(reason: impl Into<String>) -> Self {
        Self {
            from_hash: None,
            reason: reason.into(),
        }
    }
}

/// Definition identity recovered from session metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordedDefinition {
    /// The session has never started.
    Absent,
    /// A 0.1.x session exists but has no definition hash.
    Unhashed,
    /// A 0.2.0 session recorded this id and hash.
    Bound {
        /// Recorded definition id.
        definition_id: String,
        /// Recorded definition hash.
        definition_hash: String,
    },
}

/// Returns `Ok` when restore may continue under `current`.
pub fn check_restore_compatibility(
    recorded: &RecordedDefinition,
    current: &AgentDefinition,
) -> Result<()> {
    match recorded {
        RecordedDefinition::Absent => Ok(()),
        RecordedDefinition::Unhashed => Err(session_mismatch(
            "0.1.x session has no definition hash; migrate explicitly to continue",
        )),
        RecordedDefinition::Bound {
            definition_id,
            definition_hash,
        } => {
            if definition_id == &current.definition_id
                && definition_hash == &current.definition_hash
            {
                Ok(())
            } else {
                Err(session_mismatch(format!(
                    "session definition `{definition_id}`/`{definition_hash}` is incompatible with `{}`/`{}`",
                    current.definition_id, current.definition_hash
                )))
            }
        }
    }
}

/// Builds a `SESSION_EXECUTION_MISMATCH` error.
pub fn session_mismatch(message: impl Into<String>) -> GraphError {
    GraphError::SessionExecutionMismatch(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use nano_prebuilt::Effect;

    fn sample_tools() -> Vec<ToolDescriptor> {
        vec![ToolDescriptor::with_effects(
            "read_file",
            "read",
            vec![Effect::Read],
        )]
    }

    fn sample_input(instructions: &str, model: AgentDefinitionModel) -> AgentDefinitionInput {
        AgentDefinitionInput {
            definition_id: "nano-agent".into(),
            definition_version: "0.2.0".into(),
            instructions: instructions.into(),
            model,
            tools: sample_tools(),
            policy_hash: "policy".into(),
            middleware: vec!["policy".into()],
            runtime_profile_hash: None,
        }
    }

    #[test]
    fn definition_hash_is_canonical_sha256() {
        let definition =
            AgentDefinition::compile(sample_input("help", AgentDefinitionModel::default()))
                .expect("compile");
        assert_eq!(definition.definition_hash.len(), 64);
        assert_eq!(
            definition.definition_hash,
            definition.compute_hash().expect("hash")
        );
        let again = AgentDefinition::compile(sample_input("help", AgentDefinitionModel::default()))
            .expect("again");
        assert_eq!(definition.definition_hash, again.definition_hash);
    }

    #[test]
    fn content_changes_produce_new_hash() {
        let base = AgentDefinition::compile(sample_input("help", AgentDefinitionModel::default()))
            .expect("base");
        let changed_instructions =
            AgentDefinition::compile(sample_input("other", AgentDefinitionModel::default()))
                .expect("instructions");
        assert_ne!(base.definition_hash, changed_instructions.definition_hash);
        let changed_model = AgentDefinition::compile(sample_input(
            "help",
            AgentDefinitionModel::new("openai-compatible", "gpt-test", None),
        ))
        .expect("model");
        assert_ne!(base.definition_hash, changed_model.definition_hash);
    }
}
