//! Session stream envelopes with monotonic seq and provisional/committed flags.

use nano_stream::{StreamHandle, StreamPart};
use nano_types::{Result, StreamEnvelope};

use crate::canonical::sha256_hex;
use crate::clock::Clock;

/// Wraps graph [`StreamPart`] values in [`StreamEnvelope`] records.
pub struct EnvelopeStream {
    inner: StreamHandle,
    session_id: String,
    submission_id: Option<String>,
    run_id: Option<String>,
    attempt_id: Option<String>,
    next_seq: u64,
    clock_now_ms: u64,
}

impl EnvelopeStream {
    /// Creates an envelope stream that continues from `last_seq`.
    pub fn new(
        inner: StreamHandle,
        session_id: impl Into<String>,
        submission_id: Option<String>,
        attempt_id: Option<String>,
        last_seq: u64,
        clock: &dyn Clock,
    ) -> Self {
        Self {
            inner,
            session_id: session_id.into(),
            submission_id,
            run_id: None,
            attempt_id,
            next_seq: last_seq.saturating_add(1),
            clock_now_ms: clock.now_ms(),
        }
    }

    /// Attaches the stable public run identifier to every emitted envelope.
    pub fn with_run_id(mut self, run_id: Option<String>) -> Self {
        self.run_id = run_id;
        self
    }

    /// Returns the stable public run identifier attached to this stream.
    pub fn run_id(&self) -> Option<&str> {
        self.run_id.as_deref()
    }

    /// Last sequence number that will have been issued after the previous event.
    pub fn last_seq(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    /// Yields the next enveloped event.
    pub async fn next(&mut self) -> Option<StreamEnvelope> {
        let part = self.inner.next().await?;
        Some(self.wrap(part))
    }

    /// Collects every envelope and the final state.
    pub async fn collect(mut self) -> Result<(Vec<StreamEnvelope>, serde_json::Value)> {
        let mut events = Vec::new();
        while let Some(event) = self.next().await {
            events.push(event);
        }
        let value = self.inner.finish().await?;
        Ok((events, value))
    }

    fn wrap(&mut self, part: StreamPart) -> StreamEnvelope {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let event_id = sha256_hex(format!("{}:{seq}", self.session_id).as_bytes());
        StreamEnvelope::new(
            event_id,
            seq,
            self.session_id.clone(),
            self.submission_id.clone(),
            self.attempt_id.clone(),
            execution_id_from_part(&part),
            self.clock_now_ms,
            part,
        )
        .with_run_id(self.run_id.clone())
    }
}

/// Drops duplicate envelopes by `(session_id, seq)` or `event_id`.
pub fn dedup_envelopes(events: Vec<StreamEnvelope>) -> Vec<StreamEnvelope> {
    let mut seen_seq = std::collections::BTreeSet::new();
    let mut seen_ids = std::collections::BTreeSet::new();
    let mut kept = Vec::new();
    for event in events {
        let seq_key = (event.session_id.clone(), event.seq);
        if !seen_seq.insert(seq_key) || !seen_ids.insert(event.event_id.clone()) {
            continue;
        }
        kept.push(event);
    }
    kept
}

fn execution_id_from_part(part: &StreamPart) -> Option<String> {
    match part {
        StreamPart::Tools { .. } => None,
        _ => None,
    }
}
