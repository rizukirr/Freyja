//! Messages for a run that is already going on.

use crate::Message;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// A way to talk to a conversation while it runs, made by
/// [`crate::Conversation::inbox`].
///
/// Clones share one queue, so take the handle before starting a run and use
/// it from another task:
///
/// ```no_run
/// # async fn run(agent: freyja::Agent) -> Result<(), freyja::Error> {
/// use freyja::InMemoryStorage;
///
/// let mut chat = agent.conversation(InMemoryStorage::new());
/// let inbox = chat.inbox();
/// let running = tokio::spawn(async move { chat.send("Fix the failing test").await });
///
/// inbox.send("The bug is in the parser, leave the lexer alone");
/// inbox.follow_up("Now write the changelog entry");
/// println!("{}", running.await.expect("the run does not panic")?.answer);
/// # Ok(())
/// # }
/// ```
///
/// A delivered message is saved to storage before the model sees it, and the
/// model calls it leads to count against the same turn limit and budget.
/// [`crate::Run::answer`] answers the message delivered last, and storage
/// holds the answers before it.
///
/// A message the run ended without delivering stays here. The next run
/// delivers it, ahead of the message given to
/// [`crate::Conversation::send`], or [`Inbox::take`] hands it back. Waiting
/// messages live in this process only, so one that was never delivered does
/// not survive a restart.
#[derive(Debug, Clone, Default)]
pub struct Inbox {
    queues: Arc<Mutex<Queues>>,
}

#[derive(Debug, Default)]
struct Queues {
    sent: Vec<Message>,
    follow_ups: VecDeque<Message>,
}

impl Inbox {
    /// Gives the running agent a message with its next model call.
    ///
    /// Tools already running finish first, and the message follows their
    /// results. When the model was about to stop with an answer, the run goes
    /// on instead. Nothing in progress is cut off: use [`crate::Cancel`] for
    /// that.
    pub fn send(&self, message: impl Into<Message>) {
        self.lock().sent.push(message.into());
    }

    /// Queues a message for when the agent would stop with an answer.
    ///
    /// Follow-ups are delivered one at a time, in the order they were queued,
    /// each once the model has answered what came before it. A run that stops
    /// for any other reason than [`crate::StopReason::Answered`], or that has
    /// no turns left, leaves them queued.
    pub fn follow_up(&self, message: impl Into<Message>) {
        self.lock().follow_ups.push_back(message.into());
    }

    /// Takes back every message not delivered yet, those from [`Inbox::send`]
    /// before those from [`Inbox::follow_up`].
    pub fn take(&self) -> Vec<Message> {
        let mut queues = self.lock();
        let mut messages = core::mem::take(&mut queues.sent);
        messages.extend(queues.follow_ups.drain(..));
        messages
    }

    /// What goes in the next model call.
    pub(crate) fn take_sent(&self) -> Vec<Message> {
        core::mem::take(&mut self.lock().sent)
    }

    /// What keeps a run going that would stop now: the sent messages, or the
    /// oldest follow-up when there are none.
    pub(crate) fn take_next(&self) -> Vec<Message> {
        let mut queues = self.lock();
        if queues.sent.is_empty() {
            return queues.follow_ups.pop_front().into_iter().collect();
        }
        core::mem::take(&mut queues.sent)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queues> {
        // A panic while the lock is held cannot leave the queues half
        // written, so a poisoned lock is still safe to read.
        self.queues
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
