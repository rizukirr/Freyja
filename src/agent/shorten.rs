//! Shortening tool output in what the model sees. Storage keeps all of it.

use crate::{InputContent, Message, Role};

/// The caps an [`crate::Agent`] puts on the tool output it sends.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Limits {
    /// Bytes kept of any output.
    pub(crate) every: Option<usize>,
    /// How many of the newest turns that ran tools are not old, and the bytes
    /// kept of an output older than those.
    pub(crate) old: Option<(usize, usize)>,
}

/// `transcript` as the model sees it under `limits`.
///
/// Always worked out from the full transcript, so a byte count in a note is
/// right however often an output was shortened before, and a resumed run
/// sends what the first one would have.
///
/// With `skills`, what `read_skill` returned is never shortened, because half
/// of an instruction can say the opposite of the whole.
pub(crate) fn visible(transcript: &[Message], limits: Limits, skills: bool) -> Vec<Message> {
    let mut messages = transcript.to_vec();
    if limits.every.is_none() && limits.old.is_none() {
        return messages;
    }
    let whole = match skills {
        true => super::skill::results(transcript),
        false => Vec::new(),
    };
    let mut turns = 0;
    let mut in_turn = false;
    for (index, message) in messages.iter_mut().enumerate().rev() {
        if message.content.iter().any(is_result) {
            if !in_turn {
                turns += 1;
                in_turn = true;
            }
            // The newest turn is never old: the model has not read it yet.
            let old = limits
                .old
                .filter(|(keep, _)| turns > (*keep).max(1))
                .map(|(_, bytes)| bytes);
            if let Some(limit) = limits.every.into_iter().chain(old).min() {
                shorten_results(message, limit, |id| {
                    whole
                        .iter()
                        .any(|(at, whole, _)| *at == index && *whole == id)
                });
            }
        }
        if message.role == Role::Assistant {
            in_turn = false;
        }
    }
    messages
}

fn is_result(part: &InputContent) -> bool {
    matches!(part, InputContent::ToolResult { .. })
}

/// Shortens every tool output in `message` to `limit`, except those of the
/// calls `whole` names. A message with nothing to shorten keeps sharing its
/// content with the transcript.
fn shorten_results(message: &mut Message, limit: usize, whole: impl Fn(&str) -> bool) {
    let over = |part: &InputContent| matches!(part, InputContent::ToolResult { call_id, output } if output.len() > limit && !whole(call_id));
    if !message.content.iter().any(over) {
        return;
    }
    message.content = message
        .content
        .iter()
        .map(|part| match part {
            InputContent::ToolResult { call_id, output } if over(part) => {
                InputContent::ToolResult {
                    call_id: call_id.clone(),
                    output: shorten(output, limit).unwrap_or_else(|| output.clone()),
                }
            }
            other => other.clone(),
        })
        .collect();
}

/// The first and last part of `output`, together at most `limit` bytes, around
/// a note saying how much is missing. `None` when that is not shorter.
fn shorten(output: &str, limit: usize) -> Option<String> {
    if output.len() <= limit {
        return None;
    }
    let tail = limit / 2;
    let head = (0..=limit - tail)
        .rev()
        .find(|at| output.is_char_boundary(*at))?;
    let tail = (output.len() - tail..=output.len()).find(|at| output.is_char_boundary(*at))?;
    let note = format!(
        "[... {} bytes of this tool output left out ...]",
        tail - head
    );
    let short = [&output[..head], &note, &output[tail..]]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    (short.len() < output.len()).then_some(short)
}

#[cfg(test)]
mod tests {
    use super::{Limits, shorten, visible};
    use crate::testing::fixtures::call;
    use crate::{InputContent, Message, Role};

    #[test]
    fn a_shortened_output_keeps_both_ends_and_says_what_is_missing() {
        let output = format!("{}{}{}", "a".repeat(50), "b".repeat(900), "c".repeat(50));
        assert_eq!(
            shorten(&output, 100).expect("over the limit"),
            format!(
                "{}\n[... 900 bytes of this tool output left out ...]\n{}",
                "a".repeat(50),
                "c".repeat(50)
            )
        );
        assert_eq!(shorten(&output, 1_000), None);
        assert_eq!(
            shorten(&output, 0).as_deref(),
            Some("[... 1000 bytes of this tool output left out ...]")
        );
    }

    #[test]
    fn any_limit_on_any_text_is_safe_and_never_longer() {
        for output in [
            "é".repeat(120),
            "日本語".repeat(40),
            "🦀".repeat(60),
            "short".into(),
            String::new(),
        ] {
            for limit in 0..=output.len() + 1 {
                let Some(short) = shorten(&output, limit) else {
                    continue;
                };
                assert!(short.len() < output.len());
                let (head, rest) = short.split_once("[... ").expect("a note");
                let (count, rest) = rest.split_once(" bytes").expect("a count");
                let (_, tail) = rest.split_once("...]").expect("a note");
                let (head, tail) = (head.trim_end(), tail.trim_start());
                assert!(output.starts_with(head) && output.ends_with(tail));
                assert!(head.len() + tail.len() <= limit);
                assert_eq!(
                    count.parse::<usize>().expect("a number"),
                    output.len() - head.len() - tail.len()
                );
            }
        }
    }

    #[test]
    fn results_of_one_turn_age_together() {
        let long = "x".repeat(200);
        let calls = Message::new(
            Role::Assistant,
            ["a", "b"]
                .map(|id| InputContent::ToolCall {
                    id: id.into(),
                    name: "t".into(),
                    arguments: "{}".into(),
                })
                .to_vec(),
        );
        let transcript = vec![
            Message::text(Role::User, "go"),
            call("old"),
            Message::tool_result("old", long.clone()),
            calls,
            Message::tool_result("a", long.clone()),
            Message::tool_result("b", long.clone()),
        ];
        let limits = Limits {
            every: None,
            old: Some((1, 0)),
        };
        let sent = visible(&transcript, limits, false);
        assert_ne!(sent[2], transcript[2]);
        assert_eq!(sent[3..], transcript[3..]);
        assert_eq!(visible(&transcript, Limits::default(), false), transcript);
    }
}
