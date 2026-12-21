use std::sync::Arc;

use nano_provider::{
    CommandKeychainBackend, CredentialRef, CredentialResolver, CredentialSource,
    EnvCredentialResolver, FileCredentialResolver, KeychainCredentialResolver,
    MemoryCredentialResolver, ProviderError, SecretManagerBackend, SecretManagerResolver,
    SecretValue,
};

#[test]
fn secret_value_redacts_debug_display_and_serialization() {
    let secret = SecretValue::new("top-secret-value");
    assert_eq!(format!("{secret:?}"), "SecretValue(***)");
    assert_eq!(format!("{secret}"), "***");
    assert_eq!(
        serde_json::to_string(&secret).expect("serialize"),
        "\"***\""
    );
    assert_eq!(secret.expose_secret(), "top-secret-value");
}

#[test]
fn memory_resolver_supports_names_keys_and_fails_closed() {
    let resolver = MemoryCredentialResolver::new()
        .with_secret("api-key", "memory-secret")
        .with_keyed_secret("database", "password", "db-secret");
    let secret = resolver
        .resolve(&CredentialRef::memory("api-key"))
        .expect("memory secret");
    assert_eq!(secret.expose_secret(), "memory-secret");
    let keyed = resolver
        .resolve(&CredentialRef::memory("database").with_key("password"))
        .expect("keyed secret");
    assert_eq!(keyed.expose_secret(), "db-secret");
    let fallback = resolver
        .resolve(&CredentialRef::memory("api-key").with_key("ignored"))
        .expect("fallback secret");
    assert_eq!(fallback.expose_secret(), "memory-secret");

    let missing = resolver
        .resolve(&CredentialRef::memory("missing"))
        .expect_err("missing memory secret");
    assert!(matches!(missing, ProviderError::MissingCredential(_)));
    assert!(!missing.to_string().contains("memory-secret"));

    let wrong_source = resolver
        .resolve(&CredentialRef::env("api-key"))
        .expect_err("wrong source");
    assert!(matches!(
        wrong_source,
        ProviderError::UnsupportedCredentialSource {
            credential_source: CredentialSource::Env,
            ..
        }
    ));
}

#[test]
fn env_resolver_reads_process_environment_and_fails_closed() {
    let resolver = EnvCredentialResolver::new();
    let path_value = std::env::var("PATH").expect("PATH is set in test environment");
    let resolved = resolver
        .resolve(&CredentialRef::env("PATH"))
        .expect("PATH credential");
    assert_eq!(resolved.expose_secret(), path_value);
    let via_key = resolver
        .resolve(&CredentialRef::env("ignored-name").with_key("PATH"))
        .expect("PATH via key");
    assert_eq!(via_key.expose_secret(), path_value);

    let missing = resolver
        .resolve(&CredentialRef::env(
            "NANO_PROVIDER_TEST_MISSING_ENV_7c1f2e9a",
        ))
        .expect_err("missing env");
    assert!(matches!(missing, ProviderError::MissingCredential(_)));
    assert!(
        missing
            .to_string()
            .contains("NANO_PROVIDER_TEST_MISSING_ENV")
    );
    assert!(!format!("{missing:?}").contains(&path_value));

    let invalid = resolver
        .resolve(&CredentialRef::env("bad name"))
        .expect_err("invalid env name");
    assert!(matches!(invalid, ProviderError::InvalidConfig(_)));
}

#[test]
fn keychain_resolver_reports_unavailable_and_uses_command_backend() {
    let unavailable = KeychainCredentialResolver::new()
        .resolve(&CredentialRef::keychain("api-key"))
        .expect_err("no keychain backend");
    assert!(matches!(unavailable, ProviderError::KeychainUnavailable(_)));
    assert!(
        unavailable
            .to_string()
            .contains("no system keychain backend")
    );

    let command = CommandKeychainBackend::new("sh")
        .with_arg("-c")
        .with_arg("printf 'keychain-secret\\n'");
    let resolver = KeychainCredentialResolver::with_backend(command);
    let secret = resolver
        .resolve(&CredentialRef::keychain("api-key"))
        .expect("command keychain");
    assert_eq!(secret.expose_secret(), "keychain-secret");
    assert!(!format!("{resolver:?}").contains("keychain-secret"));
    assert!(!format!("{secret:?}").contains("keychain-secret"));

    let missing_command = KeychainCredentialResolver::with_backend(CommandKeychainBackend::new(
        "nano-provider-definitely-missing-keychain-command",
    ))
    .resolve(&CredentialRef::keychain("api-key"))
    .expect_err("missing command");
    assert!(matches!(
        missing_command,
        ProviderError::KeychainUnavailable(_)
    ));
    assert!(!missing_command.to_string().contains("keychain-secret"));
}

#[test]
fn secret_manager_resolver_adapts_backend_and_fails_closed() {
    struct StaticBackend;

    impl SecretManagerBackend for StaticBackend {
        fn get_secret(
            &self,
            reference: &CredentialRef,
        ) -> Result<Option<SecretValue>, ProviderError> {
            Ok((reference.name == "present").then(|| SecretValue::new("manager-secret")))
        }
    }

    let resolver = SecretManagerResolver::from_shared(Arc::new(StaticBackend));
    let secret = resolver
        .resolve(&CredentialRef::secret_manager("present").with_key("field"))
        .expect("present secret");
    assert_eq!(secret.expose_secret(), "manager-secret");
    let missing = resolver
        .resolve(&CredentialRef::secret_manager("absent"))
        .expect_err("missing secret");
    assert!(matches!(missing, ProviderError::MissingCredential(_)));
    assert!(!missing.to_string().contains("manager-secret"));
}

#[test]
fn file_resolver_reads_trimmed_secret_and_fails_closed() {
    let path = std::env::temp_dir().join(format!(
        "nano-provider-file-secret-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("time")
            .as_nanos()
    ));
    std::fs::write(&path, "file-secret\n").expect("write temp secret");
    let resolver = FileCredentialResolver::new();
    let secret = resolver
        .resolve(&CredentialRef::file("file-key").with_key(path.to_string_lossy()))
        .expect("file secret");
    assert_eq!(secret.expose_secret(), "file-secret");

    let missing_path = path.with_extension("missing");
    let missing = resolver
        .resolve(&CredentialRef::file("missing").with_key(missing_path.to_string_lossy()))
        .expect_err("missing file");
    assert!(matches!(missing, ProviderError::FileUnavailable(_)));
    assert!(!missing.to_string().contains("file-secret"));
    let _ = std::fs::remove_file(path);
}
