//! Persistent, session-bound grants with argument hash and scope matching.

use nano_prebuilt::{Effect, ToolDescriptor};
use nano_types::{GraphError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::builtin::policy::Principal;
use crate::canonical::normalize_policy_path;

/// Default grant lifetime: one hour.
pub const DEFAULT_GRANT_TTL_MS: u64 = 60 * 60 * 1000;
/// Maximum grant lifetime: twenty-four hours.
pub const MAX_GRANT_TTL_MS: u64 = 24 * 60 * 60 * 1000;

/// Structured argv prefix used as a command grant scope.
pub type ArgvPattern = Vec<String>;

/// Path, host, and command bounds for a grant.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantScope {
    /// Normalized POSIX path prefixes. Empty means the grant is not widened by path.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Hosts or domains. Empty means the grant is not widened by host.
    #[serde(default)]
    pub hosts: Vec<String>,
    /// Structured argv prefixes. Empty means the grant is not widened by command.
    #[serde(default)]
    pub commands: Vec<ArgvPattern>,
}

impl GrantScope {
    /// Returns `true` when every scope dimension is empty.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.hosts.is_empty() && self.commands.is_empty()
    }

    /// Normalizes path prefixes. Invalid paths make the grant illegal.
    pub fn canonicalize(mut self) -> Result<Self> {
        let mut paths = Vec::new();
        for path in self.paths {
            paths.push(normalize_policy_path(&path)?);
        }
        self.paths = paths;
        self.hosts = self
            .hosts
            .into_iter()
            .map(|host| host.trim().trim_end_matches('.').to_ascii_lowercase())
            .filter(|host| !host.is_empty())
            .collect();
        self.commands.retain(|pattern| !pattern.is_empty());
        Ok(self)
    }

    /// Returns `true` when `self` is equal to or narrower than `offer`.
    pub fn is_within(&self, offer: &Self) -> bool {
        dimension_within(&self.paths, &offer.paths, path_covered_by)
            && dimension_within(&self.hosts, &offer.hosts, host_covered_by)
            && command_dimension_within(&self.commands, &offer.commands)
    }
}

/// Persistent grant bound to a session, tool, and arguments or scope.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    /// Stable grant identifier.
    pub grant_id: String,
    /// Session that owns the grant.
    pub session_id: String,
    /// Tool the grant applies to.
    pub tool_name: String,
    /// Exact canonical argument hash, when the grant is call-specific.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args_hash: Option<String>,
    /// Optional widening scope.
    #[serde(default)]
    pub scope: GrantScope,
    /// Creation timestamp.
    pub created_at_ms: u64,
    /// Expiry timestamp.
    pub expires_at_ms: u64,
    /// Revocation timestamp, when revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at_ms: Option<u64>,
    /// Principal that created the grant.
    pub created_by: Principal,
    /// Approval that produced the grant, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_approval_id: Option<String>,
    /// Execution that produced the grant, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_execution_id: Option<String>,
}

impl Grant {
    /// Validates bindings, TTL, and high-risk tool constraints.
    pub fn validate(&self, descriptor: &ToolDescriptor) -> Result<()> {
        if self.session_id.is_empty() || self.tool_name.is_empty() {
            return Err(GraphError::GrantInvalid(
                "grant must bind session_id and tool_name".into(),
            ));
        }
        let args_hash = self
            .args_hash
            .as_deref()
            .map(str::trim)
            .filter(|hash| !hash.is_empty());
        if args_hash.is_none() && self.scope.is_empty() {
            return Err(GraphError::GrantInvalid(
                "grant must bind args_hash and/or a non-empty scope".into(),
            ));
        }
        if self.expires_at_ms <= self.created_at_ms {
            return Err(GraphError::GrantInvalid(
                "grant expiry must be after creation".into(),
            ));
        }
        let ttl = self.expires_at_ms.saturating_sub(self.created_at_ms);
        if ttl > MAX_GRANT_TTL_MS {
            return Err(GraphError::GrantInvalid(
                "grant TTL cannot exceed 24 hours".into(),
            ));
        }
        if is_high_risk_tool(descriptor) && args_hash.is_none() && self.scope.is_empty() {
            return Err(GraphError::GrantInvalid(
                "high-risk tools cannot receive an any-argument grant".into(),
            ));
        }
        Ok(())
    }

    /// Returns `true` when the grant is unrevoked and unexpired at `now_ms`.
    pub fn is_active(&self, now_ms: u64) -> bool {
        self.revoked_at_ms.is_none() && now_ms < self.expires_at_ms
    }
}

/// Returns `true` when `grant` covers this session, tool, and arguments.
pub fn grant_matches(
    grant: &Grant,
    session_id: &str,
    tool_name: &str,
    args_hash: &str,
    arguments: &Value,
    descriptor: &ToolDescriptor,
    now_ms: u64,
) -> bool {
    if grant.session_id != session_id || grant.tool_name != tool_name || !grant.is_active(now_ms) {
        return false;
    }
    if grant
        .args_hash
        .as_deref()
        .is_some_and(|expected| expected == args_hash)
    {
        return true;
    }
    if grant.scope.is_empty() {
        return false;
    }
    scope_covers(&grant.scope, arguments, descriptor)
}

/// Returns `true` for tools that cannot receive an unbounded grant.
pub fn is_high_risk_tool(descriptor: &ToolDescriptor) -> bool {
    matches!(
        descriptor.name.as_str(),
        "execute" | "write" | "write_file" | "edit" | "edit_file" | "task"
    ) || descriptor.effective_effects().iter().any(|effect| {
        matches!(
            effect,
            Effect::Exec | Effect::WriteLocal | Effect::Egress | Effect::External
        )
    })
}

/// Builds a default offer for `allow_session`.
pub fn grant_scope_offer(arguments: &Value, descriptor: &ToolDescriptor) -> GrantScope {
    let mut scope = GrantScope::default();
    if let Some(path) = first_path(arguments, descriptor) {
        scope.paths.push(path);
    }
    for host in hosts_of(arguments, descriptor) {
        scope.hosts.push(host);
    }
    let argv = argv_of(arguments);
    if !argv.is_empty() {
        scope.commands.push(argv);
    }
    scope
}

/// Clamps a requested TTL to the configured default and 24-hour maximum.
pub fn clamp_grant_ttl(requested: Option<u64>, default_ttl_ms: u64) -> Result<u64> {
    let ttl = requested.unwrap_or(default_ttl_ms);
    if ttl == 0 {
        return Err(GraphError::GrantInvalid(
            "grant TTL must be positive".into(),
        ));
    }
    if ttl > MAX_GRANT_TTL_MS {
        return Err(GraphError::GrantInvalid(
            "grant TTL cannot exceed 24 hours".into(),
        ));
    }
    Ok(ttl)
}

fn scope_covers(scope: &GrantScope, arguments: &Value, descriptor: &ToolDescriptor) -> bool {
    if !scope.paths.is_empty() {
        let Some(path) = first_path(arguments, descriptor) else {
            return false;
        };
        if !scope
            .paths
            .iter()
            .any(|prefix| path_covered_by(&path, prefix))
        {
            return false;
        }
    }
    if !scope.hosts.is_empty() {
        let hosts = hosts_of(arguments, descriptor);
        if hosts.is_empty()
            || !hosts.iter().any(|host| {
                scope
                    .hosts
                    .iter()
                    .any(|allowed| host_covered_by(host, allowed))
            })
        {
            return false;
        }
    }
    if !scope.commands.is_empty() {
        if arguments.get("shell").and_then(Value::as_bool) == Some(true) {
            return false;
        }
        let argv = argv_of(arguments);
        if argv.is_empty()
            || !scope
                .commands
                .iter()
                .any(|pattern| argv_has_prefix(&argv, pattern))
        {
            return false;
        }
    }
    true
}

fn first_path(arguments: &Value, descriptor: &ToolDescriptor) -> Option<String> {
    let mut keys = descriptor.argument_paths.clone();
    for key in ["path", "cwd", "base"] {
        if !keys.iter().any(|existing| existing == key) {
            keys.push(key.to_owned());
        }
    }
    keys.into_iter().find_map(|key| {
        arguments
            .get(&key)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
    })
}

fn hosts_of(arguments: &Value, descriptor: &ToolDescriptor) -> Vec<String> {
    descriptor
        .argument_hosts
        .iter()
        .filter_map(|key| {
            arguments
                .get(key)
                .and_then(Value::as_str)
                .map(|host| host.trim().trim_end_matches('.').to_ascii_lowercase())
        })
        .collect()
}

fn argv_of(arguments: &Value) -> Vec<String> {
    arguments
        .get("argv")
        .and_then(Value::as_array)
        .map(|argv| {
            argv.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn path_covered_by(path: &str, prefix: &str) -> bool {
    path == prefix
        || prefix == "/"
        || path.starts_with(&format!("{}/", prefix.trim_end_matches('/')))
}

fn host_covered_by(host: &str, allowed: &str) -> bool {
    host == allowed || host.ends_with(&format!(".{allowed}"))
}

fn argv_has_prefix(argv: &[String], prefix: &[String]) -> bool {
    argv.len() >= prefix.len() && argv.iter().zip(prefix).all(|(left, right)| left == right)
}

fn dimension_within(
    requested: &[String],
    offer: &[String],
    covered: fn(&str, &str) -> bool,
) -> bool {
    if requested.is_empty() {
        return true;
    }
    if offer.is_empty() {
        return false;
    }
    requested
        .iter()
        .all(|item| offer.iter().any(|bound| covered(item, bound)))
}

fn command_dimension_within(requested: &[ArgvPattern], offer: &[ArgvPattern]) -> bool {
    if requested.is_empty() {
        return true;
    }
    if offer.is_empty() {
        return false;
    }
    requested.iter().all(|pattern| {
        offer
            .iter()
            .any(|bound| argv_has_prefix(pattern, bound) || pattern == bound)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::builtin::descriptors::descriptor_for;
    use serde_json::json;

    fn grant(args_hash: Option<&str>, scope: GrantScope) -> Grant {
        Grant {
            grant_id: "g1".into(),
            session_id: "s1".into(),
            tool_name: "write_file".into(),
            args_hash: args_hash.map(ToOwned::to_owned),
            scope,
            created_at_ms: 1,
            expires_at_ms: 10_000,
            revoked_at_ms: None,
            created_by: Principal::default(),
            source_approval_id: None,
            source_execution_id: None,
        }
    }

    #[test]
    fn tool_name_only_grant_is_invalid() {
        let descriptor = descriptor_for("write_file");
        let error = grant(None, GrantScope::default())
            .validate(&descriptor)
            .expect_err("name only");
        assert_eq!(error.error_code(), nano_types::ErrorCode::GrantInvalid);
    }

    #[test]
    fn path_scope_does_not_match_sibling_prefix() {
        let descriptor = descriptor_for("write_file");
        let scoped = grant(
            None,
            GrantScope {
                paths: vec!["/workspace/notes".into()],
                ..GrantScope::default()
            },
        );
        assert!(grant_matches(
            &scoped,
            "s1",
            "write_file",
            "abc",
            &json!({ "path": "/workspace/notes/a.txt" }),
            &descriptor,
            2,
        ));
        assert!(!grant_matches(
            &scoped,
            "s1",
            "write_file",
            "abc",
            &json!({ "path": "/workspace/notes-old/a.txt" }),
            &descriptor,
            2,
        ));
        assert!(!grant_matches(
            &scoped,
            "other",
            "write_file",
            "abc",
            &json!({ "path": "/workspace/notes/a.txt" }),
            &descriptor,
            2,
        ));
    }
}
