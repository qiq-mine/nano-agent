//! Hard-floor path and command protection.

use std::path::{Path, PathBuf};

use nano_types::{GraphError, Result};

use crate::backend::ExecRequest;
use crate::canonical::normalize_policy_path;

/// Returns `true` when `path` names a hard-floor object.
pub fn path_hits_hard_floor(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let lowered = normalized.to_ascii_lowercase();
    let file_name = lowered
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or(lowered.as_str());

    if file_name == ".env" || file_name.starts_with(".env.") {
        return true;
    }
    if matches!(
        file_name,
        ".bashrc"
            | ".bash_profile"
            | ".profile"
            | ".zshrc"
            | ".zprofile"
            | ".zlogin"
            | ".cshrc"
            | "id_rsa"
            | "id_dsa"
            | "id_ecdsa"
            | "id_ed25519"
            | "authorized_keys"
            | "known_hosts"
            | "credentials"
            | "mcp.json"
            | ".mcp.json"
            | "crontab"
            | "policy.json"
            | "policy.toml"
    ) {
        return true;
    }
    let store_file = lowered.ends_with(".sqlite") || lowered.ends_with(".db");
    if lowered.contains("/.ssh/")
        || lowered.ends_with("/.ssh")
        || lowered.contains("/.aws/")
        || lowered.ends_with("/.aws")
        || lowered.contains("/.kube/")
        || lowered.ends_with("/.kube")
        || lowered.contains("/.git/hooks/")
        || lowered.ends_with("/.git/hooks")
        || lowered.contains("/.github/workflows/")
        || lowered.ends_with("/.github/workflows")
        || lowered.contains("/skills/")
        || lowered.contains("/.nano-agent/")
        || lowered.contains("/.nano-harness/")
        || lowered.contains("/cron.")
        || lowered.contains("/etc/cron")
        || (store_file
            && (lowered.contains("checkpoint")
                || lowered.contains("audit")
                || lowered.contains("journal")
                || lowered.contains("grant")
                || lowered.contains("pending")
                || lowered.contains("execution")))
    {
        return true;
    }
    if file_name == "skill.md" || lowered.ends_with("/skill.md") {
        return true;
    }
    if lowered.contains("mcp") && (file_name.ends_with(".json") || file_name.ends_with(".toml")) {
        return true;
    }
    false
}

/// Returns `true` when a command may mutate a hard-floor object.
pub fn command_hits_hard_floor(argv: &[String], command: Option<&str>) -> bool {
    if argv
        .iter()
        .any(|arg| path_hits_hard_floor(arg) || looks_like_hard_floor_token(arg))
    {
        return true;
    }
    command.is_some_and(|script| {
        script
            .split(|ch: char| ch.is_whitespace() || matches!(ch, ';' | '|' | '&' | '>' | '<'))
            .any(|token| path_hits_hard_floor(token) || looks_like_hard_floor_token(token))
    })
}

fn looks_like_hard_floor_token(token: &str) -> bool {
    let lowered = token.to_ascii_lowercase();
    lowered.contains(".env")
        || lowered.contains(".ssh")
        || lowered.contains(".aws")
        || lowered.contains(".kube")
        || lowered.contains("git/hooks")
        || lowered.contains("github/workflows")
        || lowered.contains("crontab")
        || lowered.contains("mcp.json")
}

/// Canonicalizes `path` against an optional workspace root.
pub fn canonicalize_hard_floor_path(path: &str, workspace_root: Option<&Path>) -> Result<String> {
    let virtual_path = if path.contains('\0') {
        return Err(GraphError::InvalidToolArguments("path contains NUL".into()));
    } else if Path::new(path).is_absolute() && workspace_root.is_none() {
        path.replace('\\', "/")
    } else {
        normalize_policy_path(path).unwrap_or_else(|_| path.replace('\\', "/"))
    };

    if let Some(root) = workspace_root {
        let joined = if Path::new(path).is_absolute() && Path::new(path).exists() {
            PathBuf::from(path)
        } else {
            root.join(virtual_path.trim_start_matches('/'))
        };
        if let Some(real) = real_path(&joined) {
            return Ok(real.to_string_lossy().replace('\\', "/"));
        }
    }
    Ok(virtual_path)
}

fn real_path(path: &Path) -> Option<PathBuf> {
    if path.exists() {
        return path.canonicalize().ok();
    }
    let parent = path.parent()?;
    let file_name = path.file_name()?;
    let canonical_parent = parent.canonicalize().ok()?;
    Some(canonical_parent.join(file_name))
}

/// Denies a write or edit against a hard-floor path.
pub fn enforce_write_path(path: &str, workspace_root: Option<&Path>) -> Result<()> {
    let canonical = canonicalize_hard_floor_path(path, workspace_root)?;
    if path_hits_hard_floor(path) || path_hits_hard_floor(&canonical) {
        return Err(GraphError::HardFloorDenied(format!(
            "refusing to modify hard-floor path `{canonical}`"
        )));
    }
    Ok(())
}

/// Denies a filesystem mutation using a resolved host path.
pub fn enforce_resolved_path(path: &Path) -> Result<()> {
    let display = path.to_string_lossy();
    if path_hits_hard_floor(&display) {
        return Err(GraphError::HardFloorDenied(format!(
            "refusing to modify hard-floor path `{display}`"
        )));
    }
    if let Some(real) = real_path(path) {
        let real_display = real.to_string_lossy();
        if path_hits_hard_floor(&real_display) {
            return Err(GraphError::HardFloorDenied(format!(
                "refusing to modify hard-floor path `{real_display}`"
            )));
        }
    }
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_symlink()
        && let Ok(target) = std::fs::read_link(path)
    {
        let resolved = if target.is_absolute() {
            target
        } else {
            path.parent().unwrap_or(path).join(target)
        };
        return enforce_resolved_path(&resolved);
    }
    Ok(())
}

/// Denies process execution that targets a hard-floor object.
pub fn enforce_exec(req: &ExecRequest, workspace_root: Option<&Path>) -> Result<()> {
    if let Some(cwd) = &req.cwd {
        enforce_write_path(cwd, workspace_root)?;
    }
    if command_hits_hard_floor(&req.argv, req.command.as_deref()) {
        return Err(GraphError::HardFloorDenied(
            "refusing to execute a command that targets a hard-floor object".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hard_floor_matches_secret_and_config_paths() {
        assert!(path_hits_hard_floor("/workspace/.env"));
        assert!(path_hits_hard_floor("/workspace/.env.local"));
        assert!(path_hits_hard_floor("/home/me/.ssh/id_ed25519"));
        assert!(path_hits_hard_floor("/repo/.git/hooks/pre-commit"));
        assert!(path_hits_hard_floor("/repo/.github/workflows/ci.yml"));
        assert!(path_hits_hard_floor("/workspace/mcp.json"));
        assert!(path_hits_hard_floor("/home/me/.nano-agent/state.sqlite"));
        assert!(path_hits_hard_floor("/home/me/.nano-harness/state.sqlite"));
        assert!(!path_hits_hard_floor("/workspace/src/main.rs"));
    }
}
