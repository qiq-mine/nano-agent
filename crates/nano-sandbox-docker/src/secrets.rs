//! Secret filtering for sandbox environment variables.

use std::collections::BTreeMap;

use nano_runtime::RuntimeProfile;

/// Returns `true` when `name` looks like a secret or credential key.
pub fn looks_like_secret_name(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    if upper.is_empty() {
        return false;
    }
    const NEEDLES: &[&str] = &[
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "TOKEN",
        "CREDENTIAL",
        "API_KEY",
        "APIKEY",
        "PRIVATE_KEY",
        "ACCESS_KEY",
        "AUTH",
    ];
    if NEEDLES.iter().any(|needle| upper.contains(needle)) {
        return true;
    }
    upper.starts_with("AWS_")
        || upper.starts_with("AZURE_")
        || upper.starts_with("GOOGLE_")
        || upper.contains("SSH")
}

/// Drops secret-looking keys from a request `env` map.
///
/// Sandbox execution defaults to not passing secrets. Profile secret names are
/// also stripped so a tool call cannot smuggle them in through `ExecRequest`.
pub fn filter_request_env(
    env: &BTreeMap<String, String>,
    profile: &RuntimeProfile,
) -> BTreeMap<String, String> {
    let secret_names: Vec<String> = profile
        .secrets
        .iter()
        .map(|secret| secret.name.to_ascii_uppercase())
        .collect();
    env.iter()
        .filter(|(key, value)| {
            let trimmed = key.trim();
            !trimmed.is_empty()
                && !trimmed.contains('\0')
                && !trimmed.contains('=')
                && !value.contains('\0')
                && !looks_like_secret_name(trimmed)
                && !secret_names
                    .iter()
                    .any(|name| name == &trimmed.to_ascii_uppercase())
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Returns the non-secret environment declared on `profile`.
pub fn profile_non_secret_env(profile: &RuntimeProfile) -> BTreeMap<String, String> {
    profile
        .env
        .iter()
        .filter(|(key, _)| !looks_like_secret_name(key))
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nano_runtime::SecretInjection;

    #[test]
    fn default_filter_strips_secret_request_env() {
        let mut env = BTreeMap::new();
        env.insert("LANG".into(), "C".into());
        env.insert("API_TOKEN".into(), "super-secret".into());
        env.insert("AWS_SECRET_ACCESS_KEY".into(), "aws".into());
        let filtered = filter_request_env(&env, &RuntimeProfile::new());
        assert_eq!(filtered.get("LANG").map(String::as_str), Some("C"));
        assert!(!filtered.contains_key("API_TOKEN"));
        assert!(!filtered.contains_key("AWS_SECRET_ACCESS_KEY"));
    }

    #[test]
    fn profile_secret_names_are_stripped_from_request_env() {
        let profile = RuntimeProfile::new().with_secret(SecretInjection {
            name: "DEPLOY_KEY".into(),
            source: "vault:deploy".into(),
        });
        let mut env = BTreeMap::new();
        env.insert("DEPLOY_KEY".into(), "should-not-pass".into());
        env.insert("TERM".into(), "dumb".into());
        let filtered = filter_request_env(&env, &profile);
        assert!(!filtered.contains_key("DEPLOY_KEY"));
        assert_eq!(filtered.get("TERM").map(String::as_str), Some("dumb"));
    }
}
