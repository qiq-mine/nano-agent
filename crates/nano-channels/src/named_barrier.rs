//! Barrier channel that becomes ready when every named writer has arrived.

use std::collections::BTreeSet;

use crate::channel::Channel;
use crate::error::ChannelError;

/// Waits until every configured name has been written before exposing a value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamedBarrier {
    names: BTreeSet<String>,
    seen: BTreeSet<String>,
}

impl NamedBarrier {
    /// Creates a barrier expecting the given set of names.
    pub fn new<I, S>(names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            names: names.into_iter().map(Into::into).collect(),
            seen: BTreeSet::new(),
        }
    }

    /// Returns the configured names that must arrive.
    pub fn names(&self) -> &BTreeSet<String> {
        &self.names
    }

    /// Returns the names that have arrived so far.
    pub fn seen(&self) -> &BTreeSet<String> {
        &self.seen
    }
}

impl Default for NamedBarrier {
    fn default() -> Self {
        Self::new(std::iter::empty::<String>())
    }
}

impl Channel for NamedBarrier {
    type Value = ();
    type Update = String;
    type Checkpoint = BTreeSet<String>;

    fn get(&self) -> Result<&Self::Value, ChannelError> {
        if self.seen == self.names {
            static UNIT: () = ();
            Ok(&UNIT)
        } else {
            Err(ChannelError::EmptyChannel)
        }
    }

    fn is_available(&self) -> bool {
        self.seen == self.names
    }

    fn update(&mut self, values: &[Self::Update]) -> Result<(), ChannelError> {
        self.apply(values).map(|_| ())
    }

    fn apply(&mut self, values: &[Self::Update]) -> Result<bool, ChannelError> {
        let mut next = self.seen.clone();
        let mut updated = false;
        for value in values {
            if !self.names.contains(value) {
                return Err(ChannelError::InvalidUpdate(format!(
                    "barrier value `{value}` is not in the expected name set"
                )));
            }
            if next.insert(value.clone()) {
                updated = true;
            }
        }
        self.seen = next;
        Ok(updated)
    }

    fn checkpoint(&self) -> Self::Checkpoint {
        self.seen.clone()
    }

    fn from_checkpoint(&self, checkpoint: Self::Checkpoint) -> Self {
        Self {
            names: self.names.clone(),
            seen: checkpoint,
        }
    }

    fn consume(&mut self) -> bool {
        if self.seen == self.names {
            self.seen.clear();
            true
        } else {
            false
        }
    }
}
