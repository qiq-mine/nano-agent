//! Channel trait and built-in state merge units.
//!
//! A channel owns one field of graph state and defines how concurrent writes
//! within a super-step are merged and how the field is checkpointed. Built-in
//! channels cover last value, binary reducers, topics, ephemeral values,
//! arbitrary values, named barriers, and untracked values.
//!
//! Concurrent writes for one channel are merged by the engine in a single
//! place at the end of a super-step; channels do not lock internally. See
//! `docs/通道合并规则.md` for the full merge rules.
//!
//! ```
//! use nano_agent_channels::{Channel, LastValue};
//! use nano_agent_types::ErrorCode;
//!
//! let mut channel = LastValue::<i64>::new();
//! assert!(!channel.is_available());
//! channel.update(&[1]).expect("write");
//! assert_eq!(channel.get().copied(), Ok(1));
//!
//! let restored = channel.from_checkpoint(channel.checkpoint());
//! assert_eq!(restored.get().copied(), Ok(1));
//!
//! let error = channel.apply(&[2, 3]).unwrap_err();
//! assert_eq!(error.error_code(), ErrorCode::InvalidConcurrentGraphUpdate);
//! ```

pub mod any_value;
pub mod binop;
pub mod channel;
pub mod checkpoint_value;
pub mod ephemeral;
pub mod error;
pub mod last_value;
pub mod named_barrier;
pub mod topic;
pub mod untracked;

pub use any_value::AnyValue;
pub use binop::{BinaryOpAggregate, OVERWRITE_KEY, overwrite_value};
pub use channel::{Channel, ErasedChannel};
pub use checkpoint_value::CheckpointValue;
pub use ephemeral::EphemeralValue;
pub use error::ChannelError;
pub use last_value::LastValue;
pub use named_barrier::NamedBarrier;
pub use topic::{Topic, TopicUpdate};
pub use untracked::{Untracked, UntrackedValue};
