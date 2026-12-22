//! Provider retry policy and per-attempt diagnostics.

use std::time::{Duration, Instant};

use nano_prebuilt::{ProviderDiagnostics, ProviderUsageState};
use nano_stream::CancellationToken;
use serde::{Deserialize, Serialize};

use crate::error::ProviderError;

/// Default maximum number of attempts, including the first one.
pub const DEFAULT_MAX_ATTEMPTS: u32 = 3;
/// Default delay before the first retry, in milliseconds.
pub const DEFAULT_BASE_DELAY_MS: u64 = 250;
/// Default cap on exponential retry delays, in milliseconds.
pub const DEFAULT_MAX_DELAY_MS: u64 = 5_000;

/// Retry configuration for provider HTTP attempts.
///
/// The delay after failed attempt `n` (1-based) is
/// `min(base_delay_ms * 2^(n-1), max_delay_ms)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetryPolicy {
    /// Maximum number of attempts, including the first one.
    pub max_attempts: u32,
    /// Delay before the first retry, in milliseconds.
    pub base_delay_ms: u64,
    /// Maximum delay between retries, in milliseconds.
    pub max_delay_ms: u64,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: DEFAULT_MAX_ATTEMPTS,
            base_delay_ms: DEFAULT_BASE_DELAY_MS,
            max_delay_ms: DEFAULT_MAX_DELAY_MS,
        }
    }
}

impl RetryPolicy {
    /// Creates a retry policy with the default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the maximum number of attempts.
    pub const fn with_max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts;
        self
    }

    /// Sets the base retry delay in milliseconds.
    pub const fn with_base_delay_ms(mut self, base_delay_ms: u64) -> Self {
        self.base_delay_ms = base_delay_ms;
        self
    }

    /// Sets the maximum retry delay in milliseconds.
    pub const fn with_max_delay_ms(mut self, max_delay_ms: u64) -> Self {
        self.max_delay_ms = max_delay_ms;
        self
    }

    /// Validates the retry policy.
    pub fn validate(&self) -> Result<(), ProviderError> {
        if self.max_attempts == 0 {
            return Err(ProviderError::InvalidConfig(
                "retry max_attempts must be at least 1".into(),
            ));
        }
        Ok(())
    }

    /// Returns the capped exponential delay after failed attempt `attempt`.
    pub fn delay_ms(&self, attempt: u32) -> u64 {
        let exponent = attempt.saturating_sub(1);
        let factor = 1u64.checked_shl(exponent).unwrap_or(u64::MAX);
        self.base_delay_ms
            .saturating_mul(factor)
            .min(self.max_delay_ms)
    }
}

pub(crate) struct AttemptSuccess<T> {
    pub(crate) value: T,
    pub(crate) request_id: Option<String>,
    pub(crate) finish_reason: Option<String>,
    pub(crate) usage_state: ProviderUsageState,
}

fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis().try_into().unwrap_or(u64::MAX)
}

fn error_diagnostics(
    provider: &str,
    model: &str,
    attempt: u32,
    latency_ms: u64,
    error: &ProviderError,
) -> ProviderDiagnostics {
    let message = error.to_string();
    let truncated: String = message.chars().take(300).collect();
    ProviderDiagnostics {
        provider: provider.to_owned(),
        model: model.to_owned(),
        request_id: None,
        attempt,
        status_code: error.status_code(),
        retryable: error.is_retryable(),
        latency_ms,
        finish_reason: None,
        usage_state: ProviderUsageState::Unknown,
        error_code: Some(error.error_code()),
        error_message: Some(truncated),
    }
}

pub(crate) async fn execute_with_retry<T, F, Fut>(
    provider: &str,
    model: &str,
    policy: &RetryPolicy,
    cancel: &CancellationToken,
    mut operation: F,
) -> Result<(T, ProviderDiagnostics), ProviderError>
where
    F: FnMut(u32) -> Fut,
    Fut: std::future::Future<Output = Result<AttemptSuccess<T>, ProviderError>>,
{
    policy.validate()?;
    let max_attempts = policy.max_attempts.max(1);
    let mut failed_attempts = Vec::new();
    for attempt in 1..=max_attempts {
        if cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        let started = Instant::now();
        let attempt_result = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(ProviderError::Cancelled),
            result = operation(attempt) => result,
        };
        match attempt_result {
            Ok(success) => {
                let diagnostics = ProviderDiagnostics {
                    provider: provider.to_owned(),
                    model: model.to_owned(),
                    request_id: success.request_id,
                    attempt,
                    status_code: Some(200),
                    retryable: false,
                    latency_ms: elapsed_ms(started),
                    finish_reason: success.finish_reason,
                    usage_state: success.usage_state,
                    error_code: None,
                    error_message: None,
                };
                return Ok((success.value, diagnostics));
            }
            Err(ProviderError::Cancelled) => return Err(ProviderError::Cancelled),
            Err(error) => {
                let diagnostics =
                    error_diagnostics(provider, model, attempt, elapsed_ms(started), &error);
                let retryable = error.is_retryable();
                failed_attempts.push(diagnostics);
                if retryable && attempt < max_attempts {
                    let delay = policy.delay_ms(attempt);
                    if delay > 0 {
                        tokio::select! {
                            biased;
                            () = cancel.cancelled() => return Err(ProviderError::Cancelled),
                            () = tokio::time::sleep(Duration::from_millis(delay)) => {}
                        }
                    }
                    if cancel.is_cancelled() {
                        return Err(ProviderError::Cancelled);
                    }
                    continue;
                }
                return Err(error.with_diagnostics(failed_attempts));
            }
        }
    }
    unreachable!("max_attempts is validated to be at least 1")
}
