//! A stop signal shared by every agent run that carries it in its context.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll, Waker};

/// A stop signal shared by every run that carries it in its
/// [`crate::Context`].
///
/// Clones share one signal, so a handle inserted into a context reaches the
/// whole request: the agent, every helper made with
/// [`crate::Agent::into_tool`] and every [`crate::Team`] member. Once
/// [`Cancel::cancel`] is called, a model call in progress is dropped at once,
/// a tool call not yet started answers `stopped: <reason>` without running,
/// and the run returns [`crate::StopReason::Stopped`] with the reason and the
/// usage counted so far. A tool already running finishes, because cutting it
/// off could leave a half done side effect. A long tool can read the handle
/// from its context and stop early with [`Cancel::is_cancelled`] or
/// [`Cancel::cancelled`].
///
/// The first reason given is the one kept. The signal cannot be reset, so a
/// new request takes a new handle.
///
/// ```
/// use freyja::{Cancel, Context};
///
/// let cancel = Cancel::new();
/// let mut cx = Context::new();
/// cx.insert(cancel.clone());
///
/// cancel.cancel("user pressed stop");
/// assert!(cancel.is_cancelled());
/// assert_eq!(cancel.reason().as_deref(), Some("user pressed stop"));
/// ```
#[derive(Debug, Clone, Default)]
pub struct Cancel {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    reason: Option<String>,
    wakers: Vec<Waker>,
}

impl Cancel {
    /// A handle not yet cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Trips the signal for every clone. Later calls keep the first reason.
    pub fn cancel(&self, reason: impl Into<String>) {
        let wakers = {
            let mut state = self.lock();
            if state.reason.is_some() {
                return;
            }
            state.reason = Some(reason.into());
            core::mem::take(&mut state.wakers)
        };
        for waker in wakers {
            waker.wake();
        }
    }

    /// Whether the signal was tripped.
    pub fn is_cancelled(&self) -> bool {
        self.lock().reason.is_some()
    }

    /// The reason given to [`Cancel::cancel`], `None` before it is called.
    pub fn reason(&self) -> Option<String> {
        self.lock().reason.clone()
    }

    /// Resolves to the reason once the signal is tripped.
    pub fn cancelled(&self) -> impl Future<Output = String> + Send + 'static {
        Cancelled(self.clone())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        // A panic while the lock is held cannot leave the state half
        // written, so a poisoned lock is still safe to read.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct Cancelled(Cancel);

impl Future for Cancelled {
    type Output = String;

    fn poll(self: Pin<&mut Self>, task: &mut TaskContext<'_>) -> Poll<String> {
        let mut state = self.0.lock();
        if let Some(reason) = &state.reason {
            return Poll::Ready(reason.clone());
        }
        if !state
            .wakers
            .iter()
            .any(|waker| waker.will_wake(task.waker()))
        {
            state.wakers.push(task.waker().clone());
        }
        Poll::Pending
    }
}
