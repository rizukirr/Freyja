//! What the model sees of a conversation, decided apart from where the
//! conversation is kept.

mod counter;
mod summarize;
mod window;

pub use counter::{HeuristicCounter, TokenCounter};
pub use summarize::Summarizer;
pub(crate) use window::SUMMARY_PREFIX;
pub use window::{Summarize, Window, window_by_groups, window_by_tokens};

use crate::{Message, Storage, StorageError};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

/// What a [`Memory`] failed with.
pub type MemoryError = Box<dyn std::error::Error + Send + Sync>;

/// The future returned by every [`Memory`] method.
pub type MemoryFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, MemoryError>> + Send + 'a>>;

/// The state key [`Summarize`] keeps its summary under.
pub(crate) const SUMMARY_KEY: &str = "freyja.summary";

/// Decides what the model sees of a conversation on each send.
///
/// Set on an agent with [`crate::Agent::memory`]. It works with any
/// [`Storage`]: the backend keeps every turn, and a memory chooses which of
/// them, or what in their place, reaches the model. What a memory keeps
/// between sends goes in the conversation's state slot through [`State`],
/// never in the memory value, so one value serves every conversation.
///
/// Boxed rather than `async fn` in the trait, for the reason
/// [`crate::ToolFuture`] gives.
pub trait Memory: Send + Sync {
    /// What to send of `messages`, the whole stored conversation, oldest
    /// first. The caller's new turn is added after this returns.
    fn recall<'a>(
        &'a self,
        messages: &'a [Message],
        state: &'a mut State<'_>,
    ) -> MemoryFuture<'a, Vec<Message>>;

    /// Summarizes the older part of `messages` now, keeping the newest `keep`
    /// turn groups as they are, or this memory's own choice when `keep` is
    /// `None`. The next [`Memory::recall`] sends the summary in their place.
    ///
    /// The default refuses: only a memory that summarizes can compact.
    fn compact<'a>(
        &'a self,
        messages: &'a [Message],
        state: &'a mut State<'_>,
        keep: Option<usize>,
    ) -> MemoryFuture<'a, ()> {
        let _ = (messages, state, keep);
        Box::pin(async {
            Err("this memory does not summarize, so it cannot compact; \
                 build one with Window::summarize"
                .into())
        })
    }
}

/// A conversation's state slot, as a [`Memory`] sees it.
///
/// Reads come from [`Storage::state`] first and fall back to a cache in this
/// process, which holds only what a backend keeping no state could not keep.
/// So one summary serves many sends within one [`crate::Conversation`]
/// either way, a backend that keeps state lets it outlive the process, and a
/// clear made through another handle on a shared backend that keeps state is
/// seen at once.
pub struct State<'a> {
    storage: &'a mut dyn Storage,
    cache: Cache<'a>,
}

enum Cache<'a> {
    Owned(HashMap<String, Value>),
    Borrowed(&'a mut HashMap<String, Value>),
}

impl<'a> State<'a> {
    /// A handle over `storage` with an empty cache of its own.
    ///
    /// What a memory's own tests call. A [`crate::Conversation`] passes one
    /// whose cache lives as long as the conversation does.
    pub fn new(storage: &'a mut dyn Storage) -> Self {
        Self {
            storage,
            cache: Cache::Owned(HashMap::new()),
        }
    }

    pub(crate) fn cached(
        storage: &'a mut dyn Storage,
        cache: &'a mut HashMap<String, Value>,
    ) -> Self {
        Self {
            storage,
            cache: Cache::Borrowed(cache),
        }
    }

    fn map(&mut self) -> &mut HashMap<String, Value> {
        match &mut self.cache {
            Cache::Owned(map) => map,
            Cache::Borrowed(map) => map,
        }
    }

    /// The value under `key`, from the backend, or else from this
    /// conversation's cache when the backend keeps no state.
    pub async fn get(&mut self, key: &str) -> Result<Option<Value>, StorageError> {
        if let Some(value) = self.storage.state(key).await? {
            return Ok(Some(value));
        }
        Ok(self.map().get(key).cloned())
    }

    /// Stores `value` under `key` in the backend. If reading it back finds
    /// nothing, the backend keeps no state, and the value goes in this
    /// conversation's cache instead.
    pub async fn set(&mut self, key: &str, value: Value) -> Result<(), StorageError> {
        self.storage.set_state(key, value.clone()).await?;
        if self.storage.state(key).await?.is_some() {
            self.map().remove(key);
        } else {
            self.map().insert(key.to_string(), value);
        }
        Ok(())
    }
}
