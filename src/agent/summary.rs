//! Replacing the older steps of a run with a summary in what the model sees.
//! Storage keeps every step.

use crate::memory::SUMMARY_PREFIX;
use crate::{HeuristicCounter, InputContent, Message, Role, Summarizer, TokenCounter};
use serde::{Deserialize, Serialize};

/// The state key a run keeps its summary under.
pub(crate) const KEY: &str = "freyja.run_summary";

/// When an [`crate::Agent`] summarizes a run, and with what.
#[derive(Clone)]
pub(crate) struct Setting {
    pub(crate) tokens: u64,
    pub(crate) summarizer: Summarizer,
}

/// A summary, and how many leading messages of the transcript it stands for.
/// Messages are only appended, so the same count means the same messages.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Summary {
    pub(crate) covers: usize,
    pub(crate) text: String,
}

impl Summary {
    /// Whether `transcript` goes on after what this covers, at a place where a
    /// cut is allowed. One that does not came from somewhere else.
    pub(crate) fn fits(&self, transcript: &[Message]) -> bool {
        transcript
            .get(self.covers)
            .is_some_and(|next| !has_result(next))
    }

    fn message(&self) -> Message {
        Message::text(Role::User, format!("{SUMMARY_PREFIX}{}", self.text))
    }
}

fn has_result(message: &Message) -> bool {
    message
        .content
        .iter()
        .any(|part| matches!(part, InputContent::ToolResult { .. }))
}

fn is_pinned(message: &Message) -> bool {
    matches!(message.role, Role::System | Role::Developer)
}

fn estimate(messages: &[Message]) -> u64 {
    messages
        .iter()
        .map(|message| HeuristicCounter.count(message) as u64)
        .sum()
}

/// How many leading `messages` a new summary should cover, or `None` while
/// the next request stays below `limit` or nothing older is left to cover.
///
/// `measured` is the tokens the provider reported for the last request and its
/// reply, and how many of `messages` they cover.
///
/// A cut falls before a message holding no tool result, which keeps every call
/// with its results, since the transcript was repaired. The last reply and
/// everything after it always stay, because the model has not answered them.
pub(crate) fn cut(
    system: &[Message],
    messages: &[Message],
    summary: Option<&Summary>,
    measured: Option<(u64, usize)>,
    limit: u64,
) -> Option<usize> {
    let from = summary.map_or(0, |summary| summary.covers);
    let estimated = estimate(system) + estimate(&condensed(messages.to_vec(), summary));
    let size = match measured {
        Some((tokens, held)) => tokens + estimate(&messages[held..]),
        None => estimated,
    };
    if size < limit {
        return None;
    }

    // Half the limit, in the estimate's own scale: it misses the tool
    // definitions and undercounts code and JSON.
    let budget = u128::from(estimated) * u128::from(limit / 2) / u128::from(size.max(1));
    let (mut kept, mut replied, mut at) = (0, false, None);
    for (index, message) in messages.iter().enumerate().skip(from).rev() {
        kept += HeuristicCounter.count(message) as u128;
        if kept > budget && at.is_some() {
            break;
        }
        replied |= message.role == Role::Assistant;
        if replied && !has_result(message) {
            at = Some(index);
        }
    }
    // Without a reply among them, the covered messages are sent again anyway.
    at.filter(|at| {
        messages[from..*at]
            .iter()
            .any(|message| message.role == Role::Assistant)
    })
}

/// What a summary covering the first `covers` of `messages` is made from: the
/// summary so far, then the messages it does not cover. Pinned ones are kept,
/// not summarized.
pub(crate) fn older(
    messages: &[Message],
    summary: Option<&Summary>,
    covers: usize,
) -> Vec<Message> {
    let from = summary.map_or(0, |summary| summary.covers);
    summary
        .map(Summary::message)
        .into_iter()
        .chain(
            messages[from..covers]
                .iter()
                .filter(|message| !is_pinned(message))
                .cloned(),
        )
        .collect()
}

/// `messages` as the model sees them under `summary`: the pinned ones it
/// covers, the latest user message when that is covered too, the summary, and
/// the rest.
pub(crate) fn condensed(messages: Vec<Message>, summary: Option<&Summary>) -> Vec<Message> {
    let Some(summary) = summary else {
        return messages;
    };
    let is_task = |message: &&Message| message.role == Role::User && !has_result(message);
    let (covered, rest) = messages.split_at(summary.covers);
    let task = match rest.iter().any(|message| is_task(&message)) {
        true => None,
        false => covered.iter().rfind(is_task),
    };
    covered
        .iter()
        .filter(|message| is_pinned(message))
        .chain(task)
        .cloned()
        .chain([summary.message()])
        .chain(rest.iter().cloned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Summary, condensed, cut};
    use crate::testing::fixtures::call;
    use crate::{Message, Role};

    /// A pinned message, a task, then `steps` calls each answered with 400
    /// bytes, so about 100 tokens a step.
    fn run(steps: usize) -> Vec<Message> {
        let mut messages = vec![
            Message::text(Role::Developer, "pinned"),
            Message::text(Role::User, "task"),
        ];
        for step in 0..steps {
            let id = step.to_string();
            messages.push(call(&id));
            messages.push(Message::tool_result(id, "x".repeat(400)));
        }
        messages
    }

    #[test]
    fn any_cut_keeps_calls_with_results_and_the_last_reply() {
        let mut messages = run(6);
        // A message the caller added after the last results.
        messages.push(Message::text(Role::User, "and hurry"));
        for limit in 0..1_000 {
            let Some(at) = cut(&[], &messages, None, None, limit) else {
                continue;
            };
            assert_eq!(messages[at].role, Role::Assistant);
            // The last reply is at 12, and the cut never passes it.
            assert!((3..=12).contains(&at));
        }
    }

    #[test]
    fn the_size_is_what_the_provider_reported_plus_what_came_after() {
        let messages = run(3);
        assert_eq!(cut(&[], &messages, None, None, 10_000), None);
        // The result after the last reply adds about 100 tokens.
        assert_eq!(cut(&[], &messages, None, Some((9_800, 7)), 10_000), None);
        assert!(cut(&[], &messages, None, Some((9_950, 7)), 10_000).is_some());
    }

    #[test]
    fn nothing_is_cut_when_nothing_older_is_left() {
        // Only the task is older than the one step, however large it is.
        assert_eq!(cut(&[], &run(1), None, None, 0), None);
        let summary = Summary {
            covers: 4,
            text: "done so far".into(),
        };
        assert_eq!(cut(&[], &run(2), Some(&summary), None, 0), None);
    }

    #[test]
    fn a_later_user_message_stands_in_place_and_is_not_repeated() {
        let mut messages = run(2);
        messages.push(Message::text(Role::User, "more"));
        let summary = Summary {
            covers: 4,
            text: "done so far".into(),
        };
        let sent = condensed(messages.clone(), Some(&summary));
        assert_eq!(sent[0], messages[0]);
        assert_eq!(sent[1], summary.message());
        assert_eq!(sent[2..], messages[4..]);
    }
}
