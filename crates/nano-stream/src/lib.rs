//! Streaming modes, stream parts, and runtime fan-out plumbing.
//!
//! The wire-level types live in `nano-types` and are re-exported here.
//! This crate adds [`StreamModes`] selection, a mode-aware [`StreamWriter`]
//! that the engine hands to node contexts, and a [`StreamHandle`] that yields
//! events from a background graph run.
//!
//! Events flow through a bounded channel with non-blocking pushes. If the
//! buffer is full or the receiver has been dropped, the event is discarded
//! instead of blocking graph execution; `StreamWriter` send methods return
//! `false` in that case. Critical callers can use the `try_send_*` variants,
//! which report [`StreamSendError`] (mode disabled, buffer full, or
//! disconnected). Consumers should drain the handle promptly for
//! long-running or chatty graphs.
//!
//! ```
//! use nano_stream::{StreamMode, stream_channel};
//! use serde_json::json;
//!
//! # async fn demo() {
//! let (writer, mut receiver) = stream_channel([StreamMode::Custom]);
//! assert!(writer.send(json!({ "progress": 50 })));
//! let part = receiver.recv().await.expect("stream part");
//! assert_eq!(part.mode(), StreamMode::Custom);
//! # }
//! ```

use std::collections::BTreeMap;
use std::fmt;

use nano_types::{GraphError, Interrupt, Result};
use serde_json::Value;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

pub use nano_types::{
    CheckpointPayload, DebugEvent, DebugEventKind, StreamEnvelope, StreamMode, StreamPart,
    TaskPayload, TaskResultPayload, TaskStreamEvent, ToolStreamEvent, UnknownStreamMode,
    stream_commit_flags,
};

/// Default buffer size for [`stream_channel`].
pub const DEFAULT_STREAM_BUFFER: usize = 1024;

const fn mode_bit(mode: StreamMode) -> u16 {
    match mode {
        StreamMode::Values => 1 << 0,
        StreamMode::Updates => 1 << 1,
        StreamMode::Checkpoints => 1 << 2,
        StreamMode::Tasks => 1 << 3,
        StreamMode::Debug => 1 << 4,
        StreamMode::Messages => 1 << 5,
        StreamMode::Custom => 1 << 6,
        StreamMode::Tools => 1 << 7,
        StreamMode::A2ui => 1 << 8,
    }
}

const fn all_mode_bits() -> u16 {
    let mut bits = 0u16;
    let mut index = 0;
    while index < StreamMode::ALL.len() {
        bits |= mode_bit(StreamMode::ALL[index]);
        index += 1;
    }
    bits
}

/// A compact set of enabled [`StreamMode`] values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct StreamModes {
    bits: u16,
}

impl StreamModes {
    /// An empty mode set.
    pub const NONE: Self = Self { bits: 0 };
    /// All stream modes.
    pub const ALL: Self = Self {
        bits: all_mode_bits(),
    };

    /// Returns an empty mode set.
    pub const fn none() -> Self {
        Self::NONE
    }

    /// Returns a mode set containing every mode.
    pub const fn all() -> Self {
        Self::ALL
    }

    /// Creates a mode set containing a single mode.
    pub const fn new(mode: StreamMode) -> Self {
        Self {
            bits: mode_bit(mode),
        }
    }

    /// Adds a mode to the set.
    pub const fn with(mut self, mode: StreamMode) -> Self {
        self.bits |= mode_bit(mode);
        self
    }

    /// Inserts a mode, returning `true` when it was not already present.
    pub fn insert(&mut self, mode: StreamMode) -> bool {
        let bit = mode_bit(mode);
        let inserted = self.bits & bit == 0;
        self.bits |= bit;
        inserted
    }

    /// Removes a mode, returning `true` when it was present.
    pub fn remove(&mut self, mode: StreamMode) -> bool {
        let bit = mode_bit(mode);
        let removed = self.bits & bit != 0;
        self.bits &= !bit;
        removed
    }

    /// Returns `true` when the mode is enabled.
    pub const fn contains(self, mode: StreamMode) -> bool {
        self.bits & mode_bit(mode) != 0
    }

    /// Returns `true` when no mode is enabled.
    pub const fn is_empty(self) -> bool {
        self.bits == 0
    }

    /// Returns the number of enabled modes.
    pub const fn len(self) -> usize {
        self.bits.count_ones() as usize
    }

    /// Iterates over enabled modes in declaration order.
    pub fn iter(self) -> impl Iterator<Item = StreamMode> {
        StreamMode::ALL
            .into_iter()
            .filter(move |mode| self.contains(*mode))
    }
}

impl From<StreamMode> for StreamModes {
    fn from(mode: StreamMode) -> Self {
        Self::new(mode)
    }
}

impl<const N: usize> From<[StreamMode; N]> for StreamModes {
    fn from(modes: [StreamMode; N]) -> Self {
        modes.into_iter().collect()
    }
}

impl<const N: usize> From<&[StreamMode; N]> for StreamModes {
    fn from(modes: &[StreamMode; N]) -> Self {
        modes.iter().copied().collect()
    }
}

impl From<&[StreamMode]> for StreamModes {
    fn from(modes: &[StreamMode]) -> Self {
        modes.iter().copied().collect()
    }
}

impl From<Vec<StreamMode>> for StreamModes {
    fn from(modes: Vec<StreamMode>) -> Self {
        modes.into_iter().collect()
    }
}

impl FromIterator<StreamMode> for StreamModes {
    fn from_iter<T: IntoIterator<Item = StreamMode>>(iter: T) -> Self {
        iter.into_iter().fold(Self::none(), Self::with)
    }
}

impl Extend<StreamMode> for StreamModes {
    fn extend<T: IntoIterator<Item = StreamMode>>(&mut self, iter: T) {
        for mode in iter {
            self.insert(mode);
        }
    }
}

/// Cloneable cancellation signal shared between a run and its tasks.
///
/// A token starts uncancelled. Calling [`cancel`](Self::cancel) flips every
/// clone to cancelled and wakes all tasks awaiting [`cancelled`](Self::cancelled).
/// Cancellation is cooperative: callers must drop or stop work they own.
#[derive(Clone, Debug)]
pub struct CancellationToken {
    inner: std::sync::Arc<watch::Sender<bool>>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    /// Creates a new uncancelled token.
    pub fn new() -> Self {
        let (sender, _) = watch::channel(false);
        Self {
            inner: std::sync::Arc::new(sender),
        }
    }

    /// Requests cancellation, returning `true` when this call transitioned the
    /// token from uncancelled to cancelled.
    pub fn cancel(&self) -> bool {
        if *self.inner.borrow() {
            return false;
        }
        self.inner.send_replace(true);
        true
    }

    /// Returns `true` when cancellation has been requested.
    pub fn is_cancelled(&self) -> bool {
        *self.inner.borrow()
    }

    /// Resolves once cancellation has been requested.
    ///
    /// If the token is already cancelled this returns immediately.
    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let mut receiver = self.inner.subscribe();
        if *receiver.borrow() {
            return;
        }
        while receiver.changed().await.is_ok() {
            if *receiver.borrow() {
                return;
            }
        }
    }
}

/// Error returned when polling a stream without awaiting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TryStreamError {
    /// No event is currently buffered.
    Empty,
    /// The run finished and all writers have been dropped.
    Disconnected,
}

impl From<mpsc::error::TryRecvError> for TryStreamError {
    fn from(error: mpsc::error::TryRecvError) -> Self {
        match error {
            mpsc::error::TryRecvError::Empty => Self::Empty,
            mpsc::error::TryRecvError::Disconnected => Self::Disconnected,
        }
    }
}

/// Reason a stream event could not be delivered to the bounded channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamSendError {
    /// The stream mode was not enabled on the writer.
    ModeDisabled(StreamMode),
    /// No receiver is connected to the writer.
    Disconnected,
    /// The bounded channel is full; the event was not queued.
    Full(StreamMode),
}

impl fmt::Display for StreamSendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ModeDisabled(mode) => write!(f, "stream mode `{mode}` is not enabled"),
            Self::Disconnected => f.write_str("stream receiver is not connected"),
            Self::Full(mode) => write!(f, "stream buffer is full while emitting `{mode}`"),
        }
    }
}

impl std::error::Error for StreamSendError {}

/// Mode-filtered event writer shared between the engine and node contexts.
#[derive(Clone)]
pub struct StreamWriter {
    sender: Option<mpsc::Sender<StreamPart>>,
    modes: StreamModes,
    namespace: Vec<String>,
    cancel_token: CancellationToken,
}

impl fmt::Debug for StreamWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamWriter")
            .field("active", &self.sender.is_some())
            .field("modes", &self.modes)
            .field("namespace", &self.namespace)
            .field("cancelled", &self.cancel_token.is_cancelled())
            .finish()
    }
}

impl StreamWriter {
    /// Creates a writer that discards every event.
    pub fn noop() -> Self {
        Self {
            sender: None,
            modes: StreamModes::none(),
            namespace: Vec::new(),
            cancel_token: CancellationToken::new(),
        }
    }

    fn with_sender(
        sender: mpsc::Sender<StreamPart>,
        modes: StreamModes,
        namespace: Vec<String>,
    ) -> Self {
        Self {
            sender: Some(sender),
            modes,
            namespace,
            cancel_token: CancellationToken::new(),
        }
    }

    /// Returns `true` when the writer is connected to a receiver.
    pub fn is_active(&self) -> bool {
        self.sender.is_some()
    }

    /// Returns the enabled stream modes.
    pub fn modes(&self) -> StreamModes {
        self.modes
    }

    /// Returns the namespace attached to emitted parts.
    pub fn namespace(&self) -> &[String] {
        &self.namespace
    }

    /// Returns the cancellation token associated with this stream writer.
    ///
    /// Model providers read this token so in-flight HTTP requests and retry
    /// delays can stop when the graph run is cancelled.
    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel_token
    }

    /// Returns a writer that shares the stream settings with a new cancellation
    /// token.
    pub fn with_cancel_token(mut self, token: CancellationToken) -> Self {
        self.cancel_token = token;
        self
    }

    /// Returns `true` when the given mode is enabled and connected.
    pub fn enabled(&self, mode: StreamMode) -> bool {
        self.sender.is_some() && self.modes.contains(mode)
    }

    /// Returns a writer that appends one namespace segment to emitted parts.
    pub fn with_namespace(&self, segment: impl Into<String>) -> Self {
        let mut namespace = self.namespace.clone();
        namespace.push(segment.into());
        Self {
            sender: self.sender.clone(),
            modes: self.modes,
            namespace,
            cancel_token: self.cancel_token.clone(),
        }
    }

    /// Emits an already constructed stream part when its mode is enabled.
    ///
    /// Returns `false` when the mode is disabled, the receiver is gone, or the
    /// bounded buffer is full.
    pub fn send_part(&self, part: StreamPart) -> bool {
        self.try_send_part(part).is_ok()
    }

    /// Emits an already constructed stream part, reporting why delivery failed.
    ///
    /// Unlike [`send_part`](Self::send_part), callers that cannot tolerate a
    /// dropped event (for example A2UI pause messages) can distinguish a
    /// disabled mode from a full or disconnected buffer.
    pub fn try_send_part(&self, part: StreamPart) -> Result<(), StreamSendError> {
        let mode = part.mode();
        if !self.modes.contains(mode) {
            return Err(StreamSendError::ModeDisabled(mode));
        }
        let Some(sender) = &self.sender else {
            return Err(StreamSendError::Disconnected);
        };
        sender.try_send(part).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => StreamSendError::Full(mode),
            mpsc::error::TrySendError::Closed(_) => StreamSendError::Disconnected,
        })
    }

    /// Emits caller-defined data in `custom` mode.
    ///
    /// This is the method used from node code as `ctx.writer().send(...)`.
    pub fn send(&self, data: impl Into<Value>) -> bool {
        self.send_custom(data)
    }

    /// Emits caller-defined data in `custom` mode.
    pub fn send_custom(&self, data: impl Into<Value>) -> bool {
        self.try_send_custom(data).is_ok()
    }

    /// Emits caller-defined data in `custom` mode, reporting delivery failure.
    pub fn try_send_custom(&self, data: impl Into<Value>) -> Result<(), StreamSendError> {
        self.try_send_part(StreamPart::Custom {
            ns: self.namespace.clone(),
            data: data.into(),
        })
    }

    /// Emits an A2UI agent-to-renderer envelope in `a2ui` mode.
    pub fn send_a2ui(&self, data: impl Into<Value>) -> bool {
        self.try_send_a2ui(data).is_ok()
    }

    /// Emits an A2UI agent-to-renderer envelope in `a2ui` mode, reporting
    /// delivery failure.
    pub fn try_send_a2ui(&self, data: impl Into<Value>) -> Result<(), StreamSendError> {
        self.try_send_part(StreamPart::A2ui {
            ns: self.namespace.clone(),
            data: data.into(),
        })
    }

    /// Emits a message chunk and metadata in `messages` mode.
    pub fn send_message(&self, chunk: impl Into<Value>, metadata: impl Into<Value>) -> bool {
        if !self.enabled(StreamMode::Messages) {
            return false;
        }
        self.send_part(StreamPart::Messages {
            ns: self.namespace.clone(),
            data: (chunk.into(), metadata.into()),
        })
    }

    /// Emits a tool lifecycle event in `tools` mode.
    pub fn send_tool(&self, event: ToolStreamEvent) -> bool {
        if !self.enabled(StreamMode::Tools) {
            return false;
        }
        self.send_part(StreamPart::Tools {
            ns: self.namespace.clone(),
            data: event,
        })
    }

    /// Emits a full state snapshot in `values` mode.
    pub fn send_values(&self, data: Value, interrupts: Vec<Interrupt>) -> bool {
        if !self.enabled(StreamMode::Values) {
            return false;
        }
        self.send_part(StreamPart::Values {
            ns: self.namespace.clone(),
            data,
            interrupts,
        })
    }

    /// Emits one node update map in `updates` mode.
    pub fn send_updates(&self, data: BTreeMap<String, Value>) -> bool {
        if !self.enabled(StreamMode::Updates) {
            return false;
        }
        self.send_part(StreamPart::Updates {
            ns: self.namespace.clone(),
            data,
        })
    }

    /// Emits a checkpoint payload in `checkpoints` mode.
    pub fn send_checkpoint(&self, payload: CheckpointPayload) -> bool {
        if !self.enabled(StreamMode::Checkpoints) {
            return false;
        }
        self.send_part(StreamPart::Checkpoints {
            ns: self.namespace.clone(),
            data: Box::new(payload),
        })
    }

    /// Emits a task start event in `tasks` mode.
    pub fn send_task_started(&self, payload: TaskPayload) -> bool {
        if !self.enabled(StreamMode::Tasks) {
            return false;
        }
        self.send_part(StreamPart::Tasks {
            ns: self.namespace.clone(),
            data: TaskStreamEvent::Started(payload),
        })
    }

    /// Emits a task result event in `tasks` mode.
    pub fn send_task_finished(&self, payload: TaskResultPayload) -> bool {
        if !self.enabled(StreamMode::Tasks) {
            return false;
        }
        self.send_part(StreamPart::Tasks {
            ns: self.namespace.clone(),
            data: TaskStreamEvent::Finished(payload),
        })
    }

    /// Emits a debug event in `debug` mode.
    pub fn send_debug(&self, event: DebugEvent) -> bool {
        if !self.enabled(StreamMode::Debug) {
            return false;
        }
        self.send_part(StreamPart::Debug {
            ns: self.namespace.clone(),
            data: event,
        })
    }
}

/// Receiving half of an event stream.
pub struct StreamReceiver {
    inner: mpsc::Receiver<StreamPart>,
}

impl fmt::Debug for StreamReceiver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamReceiver")
            .field("buffered", &self.inner.len())
            .finish()
    }
}

impl StreamReceiver {
    /// Awaits the next stream part, returning `None` once all writers are gone.
    pub async fn recv(&mut self) -> Option<StreamPart> {
        self.inner.recv().await
    }

    /// Polls the next stream part without awaiting.
    pub fn try_recv(&mut self) -> std::result::Result<StreamPart, TryStreamError> {
        self.inner.try_recv().map_err(Into::into)
    }

    /// Closes the receiving side while still allowing buffered parts to drain.
    pub fn close(&mut self) {
        self.inner.close();
    }
}

/// Creates a bounded stream channel using [`DEFAULT_STREAM_BUFFER`].
pub fn stream_channel(modes: impl Into<StreamModes>) -> (StreamWriter, StreamReceiver) {
    stream_channel_with_capacity(modes, DEFAULT_STREAM_BUFFER)
}

/// Creates a bounded stream channel with an explicit buffer capacity.
///
/// A capacity of zero is clamped to one because the underlying channel
/// requires a positive bound.
pub fn stream_channel_with_capacity(
    modes: impl Into<StreamModes>,
    capacity: usize,
) -> (StreamWriter, StreamReceiver) {
    let (sender, receiver) = mpsc::channel(capacity.max(1));
    (
        StreamWriter::with_sender(sender, modes.into(), Vec::new()),
        StreamReceiver { inner: receiver },
    )
}

/// Handle to a running streamed graph invocation.
///
/// Events can be consumed incrementally with [`next`](Self::next), or all at
/// once together with the final state using [`collect`](Self::collect).
pub struct StreamHandle {
    receiver: StreamReceiver,
    completion: Option<JoinHandle<Result<Value>>>,
    cancel_token: CancellationToken,
}

impl fmt::Debug for StreamHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamHandle")
            .field("receiver", &self.receiver)
            .field("finished", &self.completion.is_none())
            .field("cancelled", &self.cancel_token.is_cancelled())
            .finish()
    }
}

impl StreamHandle {
    /// Creates a handle from a receiver and the background run handle.
    pub fn new(receiver: StreamReceiver, completion: JoinHandle<Result<Value>>) -> Self {
        Self::new_with_cancel(receiver, completion, CancellationToken::new())
    }

    /// Creates a handle whose background run shares `cancel_token`.
    pub fn new_with_cancel(
        receiver: StreamReceiver,
        completion: JoinHandle<Result<Value>>,
        cancel_token: CancellationToken,
    ) -> Self {
        Self {
            receiver,
            completion: Some(completion),
            cancel_token,
        }
    }

    /// Requests cancellation of the background graph run.
    ///
    /// The run stops at the next cooperative cancellation point and completes
    /// with [`GraphError::NodeCancelled`]. Dropping the handle also requests
    /// cancellation when the run has not been awaited.
    pub fn cancel(&self) -> bool {
        self.cancel_token.cancel()
    }

    /// Returns the cancellation token shared with the background run.
    pub fn cancel_token(&self) -> &CancellationToken {
        &self.cancel_token
    }

    /// Returns `true` when cancellation has been requested for this stream.
    pub fn is_cancelled(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    /// Awaits the next stream part.
    pub async fn next(&mut self) -> Option<StreamPart> {
        self.receiver.recv().await
    }

    /// Polls the next stream part without awaiting.
    pub fn try_next(&mut self) -> std::result::Result<StreamPart, TryStreamError> {
        self.receiver.try_recv()
    }

    /// Drains every stream part and returns them with the final state value.
    pub async fn collect(mut self) -> Result<(Vec<StreamPart>, Value)> {
        let mut parts = Vec::new();
        while let Some(part) = self.receiver.recv().await {
            parts.push(part);
        }
        let value = self.await_completion().await?;
        Ok((parts, value))
    }

    /// Discards remaining stream parts and waits for the run to finish.
    pub async fn finish(mut self) -> Result<Value> {
        self.finish_in_place().await
    }

    /// Closes the receiver, drains buffered parts, and awaits completion
    /// without consuming the handle.
    pub async fn finish_in_place(&mut self) -> Result<Value> {
        self.receiver.close();
        while self.receiver.recv().await.is_some() {}
        self.await_completion().await
    }

    /// Waits for the background run to finish and returns its final state.
    ///
    /// After [`next`](Self::next) returns `None`, callers can use this to
    /// observe whether the run finished, was cancelled, or failed.
    pub async fn await_completion(&mut self) -> Result<Value> {
        let Some(completion) = self.completion.take() else {
            return Err(GraphError::Internal(
                "stream completion handle already consumed".into(),
            ));
        };
        match completion.await {
            Ok(result) => result,
            Err(error) => Err(GraphError::Internal(format!(
                "stream task join error: {error}"
            ))),
        }
    }
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        if self.completion.is_some() {
            self.cancel_token.cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nano_types::{NodeId, RunnableConfig};
    use serde_json::json;

    #[test]
    fn stream_modes_form_a_compact_set() {
        let mut modes = StreamModes::none();
        assert!(modes.is_empty());
        assert_eq!(modes.len(), 0);
        assert!(!modes.contains(StreamMode::Values));

        assert!(modes.insert(StreamMode::Values));
        assert!(!modes.insert(StreamMode::Values));
        modes.extend([StreamMode::Updates, StreamMode::Custom]);
        assert_eq!(modes.len(), 3);
        assert!(modes.contains(StreamMode::Values));
        assert!(modes.contains(StreamMode::Custom));
        assert!(!modes.contains(StreamMode::Debug));

        let collected: Vec<StreamMode> = modes.iter().collect();
        assert_eq!(
            collected,
            vec![StreamMode::Values, StreamMode::Updates, StreamMode::Custom]
        );

        assert!(modes.remove(StreamMode::Updates));
        assert!(!modes.remove(StreamMode::Updates));
        assert_eq!(StreamModes::from(StreamMode::Debug).len(), 1);
        assert_eq!(StreamModes::from([StreamMode::Values; 2]).len(), 1);
        assert_eq!(StreamModes::all().len(), StreamMode::ALL.len());
        assert!(StreamModes::all().iter().eq(StreamMode::ALL));
    }

    #[tokio::test]
    async fn writer_filters_by_mode_and_emits_helpers() {
        let (writer, mut receiver) = stream_channel([StreamMode::Custom, StreamMode::Messages]);

        assert!(!writer.send_values(json!({ "x": 1 }), Vec::new()));
        assert!(writer.send(json!({ "progress": 50 })));
        assert!(writer.send_message(json!("hi"), json!({ "node": "a" })));

        let first = receiver.recv().await.expect("custom part");
        assert_eq!(
            first,
            StreamPart::Custom {
                ns: Vec::new(),
                data: json!({ "progress": 50 }),
            }
        );
        let second = receiver.recv().await.expect("message part");
        assert_eq!(
            second,
            StreamPart::Messages {
                ns: Vec::new(),
                data: (json!("hi"), json!({ "node": "a" })),
            }
        );

        drop(writer);
        assert!(receiver.recv().await.is_none());
        assert_eq!(receiver.try_recv(), Err(TryStreamError::Disconnected));
    }

    #[tokio::test]
    async fn writer_emits_tasks_checkpoints_debug_and_tools() {
        let (writer, mut receiver) = stream_channel(StreamModes::all());
        let task = TaskPayload {
            id: "t-1".into(),
            name: NodeId::new("worker"),
            input: json!({ "x": 1 }),
            triggers: vec!["start".into()],
        };
        let result = TaskResultPayload {
            id: "t-1".into(),
            name: NodeId::new("worker"),
            error: None,
            interrupts: Vec::new(),
            result: BTreeMap::from([("out".to_owned(), json!(2))]),
        };
        let checkpoint = CheckpointPayload {
            config: Some(RunnableConfig::new().with_checkpoint_id("c-1")),
            metadata: json!({ "step": 0 }),
            values: json!({ "x": 2 }),
            next: vec![NodeId::new("worker")],
            parent_config: None,
            tasks: Vec::new(),
        };
        let debug = DebugEvent {
            step: 0,
            timestamp: "2026-01-01T00:00:00Z".into(),
            event: DebugEventKind::Task(task.clone()),
        };

        assert!(writer.send_task_started(task.clone()));
        assert!(writer.send_task_finished(result.clone()));
        assert!(writer.send_checkpoint(checkpoint.clone()));
        assert!(writer.send_debug(debug.clone()));
        assert!(writer.send_tool(ToolStreamEvent::ToolStarted {
            tool_call_id: "call-1".into(),
            tool_name: "search".into(),
            input: None,
        }));

        let mut modes = Vec::new();
        while let Ok(part) = receiver.try_recv() {
            modes.push(part.mode());
        }
        assert_eq!(
            modes,
            vec![
                StreamMode::Tasks,
                StreamMode::Tasks,
                StreamMode::Checkpoints,
                StreamMode::Debug,
                StreamMode::Tools,
            ]
        );
    }

    #[tokio::test]
    async fn namespace_is_appended_to_emitted_parts() {
        let (writer, mut receiver) = stream_channel([StreamMode::Custom]);
        let child = writer.with_namespace("child");
        assert!(child.send(json!(1)));
        let part = receiver.recv().await.expect("namespaced part");
        assert_eq!(part.namespace(), &["child".to_owned()]);
    }

    #[tokio::test]
    async fn writer_emits_a2ui_parts_when_enabled() {
        let (writer, mut receiver) = stream_channel([StreamMode::A2ui]);
        assert!(!writer.send_custom(json!({ "version": "1.0" })));
        assert!(writer.send_a2ui(json!({
            "version": "1.0",
            "deleteSurface": { "surfaceId": "s1" }
        })));
        let part = receiver.recv().await.expect("a2ui part");
        assert_eq!(part.mode(), StreamMode::A2ui);
        assert_eq!(StreamModes::all().len(), StreamMode::ALL.len());
    }

    #[tokio::test]
    async fn full_buffer_drops_instead_of_blocking() {
        let (writer, mut receiver) = stream_channel_with_capacity([StreamMode::Custom], 1);
        assert!(writer.send(json!(1)));
        assert!(!writer.send(json!(2)), "second event dropped while full");
        assert_eq!(
            receiver.recv().await.expect("first event"),
            StreamPart::Custom {
                ns: Vec::new(),
                data: json!(1),
            }
        );
        assert!(writer.send(json!(3)));
        assert_eq!(
            receiver.try_recv().expect("third event").mode(),
            StreamMode::Custom
        );
    }

    #[tokio::test]
    async fn cancellation_token_wakes_all_clones() {
        let token = CancellationToken::new();
        let clone = token.clone();
        assert!(!token.is_cancelled());
        let waiter = tokio::spawn(async move {
            clone.cancelled().await;
            clone.is_cancelled()
        });
        tokio::task::yield_now().await;
        assert!(token.cancel());
        assert!(!token.cancel(), "second cancel is not a new transition");
        assert!(waiter.await.expect("waiter"));
        token.cancelled().await;
    }

    #[tokio::test]
    async fn stream_handle_cancel_and_drop_cancel_background_run() {
        let token = CancellationToken::new();
        let (writer, receiver) = stream_channel([StreamMode::Custom]);
        let task_writer = writer.with_cancel_token(token.clone());
        let task_token = token.clone();
        let completion = tokio::spawn(async move {
            task_token.cancelled().await;
            drop(task_writer);
            Err(GraphError::NodeCancelled {
                node: "slow".into(),
            })
        });
        let handle = StreamHandle::new_with_cancel(receiver, completion, token);
        assert!(handle.cancel());
        assert!(handle.is_cancelled());
        let error = handle.finish().await.expect_err("cancelled stream");
        assert_eq!(error.error_code(), nano_types::ErrorCode::NodeCancelled);

        let drop_token = CancellationToken::new();
        let (writer, receiver) = stream_channel([StreamMode::Custom]);
        let task_writer = writer.with_cancel_token(drop_token.clone());
        let completion = tokio::spawn(async move {
            task_writer.cancel_token().cancelled().await;
            drop(task_writer);
            Err(GraphError::NodeCancelled {
                node: "dropped".into(),
            })
        });
        let handle = StreamHandle::new_with_cancel(receiver, completion, drop_token.clone());
        drop(handle);
        tokio::time::timeout(std::time::Duration::from_secs(1), drop_token.cancelled())
            .await
            .expect("drop cancels background token");
    }

    #[tokio::test]
    async fn try_send_reports_mode_full_and_disconnected() {
        let (writer, receiver) = stream_channel_with_capacity([StreamMode::Custom], 1);
        assert_eq!(
            writer.try_send_a2ui(json!({ "version": "1.0" })),
            Err(StreamSendError::ModeDisabled(StreamMode::A2ui))
        );
        writer.try_send_custom(json!(1)).expect("first queued");
        assert_eq!(
            writer.try_send_custom(json!(2)),
            Err(StreamSendError::Full(StreamMode::Custom))
        );
        drop(receiver);
        assert_eq!(
            writer.try_send_custom(json!(3)),
            Err(StreamSendError::Disconnected)
        );
    }
}
