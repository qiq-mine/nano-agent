//! Execution policies: retry, timeout, and cache configuration.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::errors::{GraphError, Result};

fn is_positive_finite(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

/// Configuration for retrying node attempts.
///
/// Interval fields are expressed in seconds. The delay before retry number
/// `attempt` (1-based) is `initial_interval * backoff_factor^(attempt - 1)`,
/// capped at `max_interval`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RetryPolicy {
    /// Delay before the first retry, in seconds.
    pub initial_interval: f64,
    /// Multiplier applied to the delay after each retry.
    pub backoff_factor: f64,
    /// Maximum delay between retries, in seconds.
    pub max_interval: f64,
    /// Maximum number of attempts, including the first one.
    pub max_attempts: u32,
    /// Whether the engine should add random jitter to retry delays.
    pub jitter: bool,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            initial_interval: 0.5,
            backoff_factor: 2.0,
            max_interval: 128.0,
            max_attempts: 3,
            jitter: true,
        }
    }
}

impl RetryPolicy {
    /// Creates a policy with the default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates the numeric fields of the policy.
    pub fn validate(&self) -> Result<()> {
        if !self.initial_interval.is_finite() || self.initial_interval < 0.0 {
            return Err(GraphError::InvalidPolicy(
                "retry initial_interval must be a non-negative finite number".into(),
            ));
        }
        if !is_positive_finite(self.backoff_factor) {
            return Err(GraphError::InvalidPolicy(
                "retry backoff_factor must be a positive finite number".into(),
            ));
        }
        if !is_positive_finite(self.max_interval) {
            return Err(GraphError::InvalidPolicy(
                "retry max_interval must be a positive finite number".into(),
            ));
        }
        if self.max_attempts == 0 {
            return Err(GraphError::InvalidPolicy(
                "retry max_attempts must be at least 1".into(),
            ));
        }
        Ok(())
    }

    /// Returns the base delay before retry number `attempt` (1-based), without
    /// jitter and capped at `max_interval`.
    pub fn delay_seconds(&self, attempt: u32) -> f64 {
        let exponent = attempt.saturating_sub(1);
        let factor = self
            .backoff_factor
            .powi(i32::try_from(exponent).unwrap_or(i32::MAX));
        let delay = self.initial_interval * factor;
        if delay.is_finite() {
            delay.min(self.max_interval)
        } else {
            self.max_interval
        }
    }

    /// Returns the base delay before retry number `attempt` as a `Duration`.
    pub fn delay(&self, attempt: u32) -> Duration {
        Duration::from_secs_f64(self.delay_seconds(attempt).max(0.0))
    }
}

/// Which progress signals refresh the idle timeout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshOn {
    /// Refresh on standard graph progress signals and explicit heartbeats.
    #[default]
    Auto,
    /// Refresh only on explicit heartbeat calls.
    Heartbeat,
}

/// Configuration for timing out node attempts.
///
/// Timeouts are optional and expressed in seconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TimeoutPolicy {
    /// Hard wall-clock cap for a single node attempt, in seconds.
    pub run_timeout: Option<f64>,
    /// Maximum time a node attempt may go without observable progress, in seconds.
    pub idle_timeout: Option<f64>,
    /// Which signals refresh `idle_timeout`.
    pub refresh_on: RefreshOn,
}

impl TimeoutPolicy {
    /// Creates a policy with only a hard run timeout.
    pub fn run(run_timeout: f64) -> Self {
        Self {
            run_timeout: Some(run_timeout),
            ..Self::default()
        }
    }

    /// Creates a policy with only an idle timeout.
    pub fn idle(idle_timeout: f64) -> Self {
        Self {
            idle_timeout: Some(idle_timeout),
            ..Self::default()
        }
    }

    /// Sets the hard wall-clock cap.
    pub fn with_run_timeout(mut self, seconds: f64) -> Self {
        self.run_timeout = Some(seconds);
        self
    }

    /// Sets the idle timeout.
    pub fn with_idle_timeout(mut self, seconds: f64) -> Self {
        self.idle_timeout = Some(seconds);
        self
    }

    /// Sets which signals refresh the idle timeout.
    pub fn with_refresh_on(mut self, refresh_on: RefreshOn) -> Self {
        self.refresh_on = refresh_on;
        self
    }

    /// Returns `true` when neither timeout is configured.
    pub fn is_empty(&self) -> bool {
        self.run_timeout.is_none() && self.idle_timeout.is_none()
    }

    /// Validates that configured timeouts are positive finite numbers.
    pub fn validate(&self) -> Result<()> {
        if let Some(run_timeout) = self.run_timeout
            && !is_positive_finite(run_timeout)
        {
            return Err(GraphError::InvalidPolicy(
                "timeout run_timeout must be a positive finite number".into(),
            ));
        }
        if let Some(idle_timeout) = self.idle_timeout
            && !is_positive_finite(idle_timeout)
        {
            return Err(GraphError::InvalidPolicy(
                "timeout idle_timeout must be a positive finite number".into(),
            ));
        }
        Ok(())
    }
}

/// Configuration for caching node results.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CachePolicy {
    /// Time-to-live for cache entries in seconds; `None` means no expiry.
    pub ttl: Option<u64>,
}

impl CachePolicy {
    /// Creates a policy without an expiry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a policy with the given time-to-live in seconds.
    pub fn with_ttl(ttl_seconds: u64) -> Self {
        Self {
            ttl: Some(ttl_seconds),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn retry_policy_defaults_and_roundtrip() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.initial_interval, 0.5);
        assert_eq!(policy.backoff_factor, 2.0);
        assert_eq!(policy.max_interval, 128.0);
        assert_eq!(policy.max_attempts, 3);
        assert!(policy.jitter);

        let json = serde_json::to_value(&policy).expect("serialize retry policy");
        assert_eq!(
            json,
            json!({
                "initial_interval": 0.5,
                "backoff_factor": 2.0,
                "max_interval": 128.0,
                "max_attempts": 3,
                "jitter": true
            })
        );
        let decoded: RetryPolicy = serde_json::from_value(json).expect("deserialize policy");
        assert_eq!(decoded, policy);
    }

    #[test]
    fn retry_policy_delay_backoff_and_cap() {
        let policy = RetryPolicy {
            initial_interval: 1.0,
            backoff_factor: 2.0,
            max_interval: 5.0,
            max_attempts: 6,
            jitter: false,
        };
        assert_eq!(policy.delay_seconds(1), 1.0);
        assert_eq!(policy.delay_seconds(2), 2.0);
        assert_eq!(policy.delay_seconds(3), 4.0);
        assert_eq!(policy.delay_seconds(4), 5.0);
        assert_eq!(policy.delay(2), Duration::from_secs(2));
    }

    #[test]
    fn retry_policy_validation() {
        assert!(RetryPolicy::default().validate().is_ok());
        let bad = RetryPolicy {
            max_attempts: 0,
            ..RetryPolicy::default()
        };
        assert_eq!(
            bad.validate().unwrap_err().error_code(),
            crate::ErrorCode::InvalidPolicy
        );
        let bad = RetryPolicy {
            backoff_factor: 0.0,
            ..RetryPolicy::default()
        };
        assert!(bad.validate().is_err());
    }

    #[test]
    fn timeout_policy_defaults_and_roundtrip() {
        let policy = TimeoutPolicy::run(30.0)
            .with_idle_timeout(5.0)
            .with_refresh_on(RefreshOn::Heartbeat);
        let json = serde_json::to_value(&policy).expect("serialize timeout policy");
        assert_eq!(
            json,
            json!({
                "run_timeout": 30.0,
                "idle_timeout": 5.0,
                "refresh_on": "heartbeat"
            })
        );
        let decoded: TimeoutPolicy = serde_json::from_value(json).expect("deserialize policy");
        assert_eq!(decoded, policy);
        assert!(!policy.is_empty());
        assert!(TimeoutPolicy::default().is_empty());
        assert!(policy.validate().is_ok());
        assert!(TimeoutPolicy::run(0.0).validate().is_err());
        assert!(TimeoutPolicy::run(f64::NAN).validate().is_err());
    }

    #[test]
    fn cache_policy_roundtrip() {
        let policy = CachePolicy::with_ttl(60);
        let json = serde_json::to_value(&policy).expect("serialize cache policy");
        assert_eq!(json, json!({ "ttl": 60 }));
        let decoded: CachePolicy = serde_json::from_value(json).expect("deserialize policy");
        assert_eq!(decoded, policy);
        let default_policy = CachePolicy::default();
        assert_eq!(
            serde_json::to_value(&default_policy).unwrap(),
            json!({ "ttl": null })
        );
    }
}
