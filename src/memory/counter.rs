//! Counting the tokens a message will cost, and an estimate that needs no tokenizer.

use crate::{InputContent, Message};

/// Approximates the tokens one message contributes to a request.
///
/// Counting exactly is provider-specific: a BPE table for OpenAI, a different
/// one for Gemini, a network call for Anthropic. Freyja takes no tokenizer
/// dependency, so the count comes from you. [`crate::HeuristicCounter`] is the
/// default for a caller who does not care.
///
/// Per message rather than per transcript, for two reasons. A trimmer can walk
/// backwards and stop early instead of recounting a shrinking slice. And a
/// counter handed a slice is handed partial transcripts mid-trim, where a tool
/// result has lost the call it answers, which is a shape some provider
/// counting endpoints reject outright.
///
/// The trait asks only for `Send`, which is enough for
/// [`crate::window_by_tokens`], since it borrows a counter for one call.
/// [`crate::Window::tokens`] also asks for `Sync`, because the window belongs
/// to an [`crate::Agent`], which its conversations share.
pub trait TokenCounter: Send {
    /// Approximates the tokens `message` contributes.
    ///
    /// Must be cheap. It runs over the history, message by message, each time
    /// a window decides what to keep.
    ///
    /// Infallible on purpose. A trimmer cannot ask anyone what to do about a
    /// failed estimate, and failing a conversation over one is worse than a
    /// bad estimate, so a counter that could fail returns its own guess
    /// instead.
    fn count(&self, message: &Message) -> usize;
}

/// Any closure of the right shape is a counter, so a caller wiring up a real
/// tokenizer writes a closure rather than a struct.
impl<F: Fn(&Message) -> usize + Send> TokenCounter for F {
    fn count(&self, message: &Message) -> usize {
        self(message)
    }
}

/// Bytes per token. English prose sits near four, code and JSON below it, so
/// this undercounts exactly the content a token budget exists to bound. That
/// is why the budget wants a margin and why [`TokenCounter`] is a trait.
const BYTES_PER_TOKEN: usize = 4;

/// An image or a one-page file, whatever its size in bytes. Measured on
/// Anthropic: a 1024x768 PNG cost 1,047 tokens, and one-page PDFs of 576
/// bytes and 13 KB cost 1,626 and 1,615. Cost follows pixels and pages, so
/// counting the bytes of a data URI is wrong both ways: a small PNG read as
/// 2,000 tokens and a large photo as a million.
const MEDIA_TOKENS: usize = 1_600;

/// Decoded audio bytes per token: about 32 tokens a second, Gemini's rate, at
/// 32 KB a second, between MP3 and WAV.
const AUDIO_BYTES_PER_TOKEN: usize = 1_000;

/// The role marker and delimiters every provider wraps a turn in. Without it a
/// transcript of many short turns undercounts badly.
const PER_MESSAGE_OVERHEAD: usize = 4;

/// Approximates a token count from UTF-8 byte length, with no tokenizer, no
/// dependency and no network call.
///
/// An estimate, not a bound. It undercounts code, JSON and CJK, so size a
/// budget below the model's real limit rather than at it. When the margin has
/// to be tight, pass a real tokenizer as a closure instead.
///
/// An image or a file counts as 1,600 tokens, about one image or one PDF
/// page, and audio about 32 tokens a second. A long PDF counts as one page,
/// so pass a counter of your own when transcripts carry long documents.
///
/// ```
/// use freyja::{HeuristicCounter, Message, Role, TokenCounter};
///
/// let counter = HeuristicCounter;
/// let short = counter.count(&Message::text(Role::User, "hi"));
/// let long = counter.count(&Message::text(Role::User, "hi".repeat(400)));
///
/// assert!(long > short);
/// ```
pub struct HeuristicCounter;

impl TokenCounter for HeuristicCounter {
    fn count(&self, message: &Message) -> usize {
        // Exhaustive with no wildcard arm. `non_exhaustive` binds only other
        // crates, so a new variant is a compile error here rather than a
        // silent zero.
        let (mut bytes, mut media) = (0, 0);
        for part in message.content.iter() {
            match part {
                InputContent::Text(text) => bytes += text.len(),
                InputContent::ImageUrl(_) | InputContent::FileUrl(_) => media += MEDIA_TOKENS,
                // A data URI's payload is base64, four characters for three
                // bytes. A link says nothing about length.
                InputContent::AudioUrl(url) => {
                    media += match url.split_once(";base64,") {
                        Some((_, data)) => data.len() * 3 / 4 / AUDIO_BYTES_PER_TOKEN,
                        None => MEDIA_TOKENS,
                    }
                }
                InputContent::ToolCall {
                    id,
                    name,
                    arguments,
                } => bytes += id.len() + name.len() + arguments.len(),
                InputContent::ToolResult { call_id, output } => {
                    bytes += call_id.len() + output.len()
                }
                InputContent::Reasoning { data } => bytes += data.to_string().len(),
            }
        }

        bytes / BYTES_PER_TOKEN + media + PER_MESSAGE_OVERHEAD
    }
}

#[cfg(test)]
mod tests {
    use super::{HeuristicCounter, PER_MESSAGE_OVERHEAD, TokenCounter};
    use crate::{InputContent, Message, Role};

    #[test]
    fn closure_satisfies_token_counter() {
        let counter: &dyn TokenCounter = &|_: &Message| 7usize;
        assert_eq!(counter.count(&Message::text(Role::User, "hi")), 7);
    }

    #[test]
    fn media_costs_what_it_shows_not_what_it_weighs() {
        let counter = HeuristicCounter;
        let small = Message::new(Role::User, [InputContent::image([0u8; 6_000], "image/png")]);
        let photo = Message::new(
            Role::User,
            [InputContent::image(vec![0u8; 3_000_000], "image/jpeg")],
        );
        let pdf = Message::new(
            Role::User,
            [InputContent::file(vec![0u8; 1_000_000], "application/pdf")],
        );
        for message in [&small, &photo, &pdf] {
            assert_eq!(counter.count(message), 1_600 + PER_MESSAGE_OVERHEAD);
        }

        // Ten seconds of 32 KB a second is about 320 tokens.
        let clip = Message::new(
            Role::User,
            [InputContent::audio(vec![0u8; 320_000], "audio/wav")],
        );
        assert_eq!(counter.count(&clip), 320 + PER_MESSAGE_OVERHEAD);
    }

    #[test]
    fn heuristic_counter_counts_every_variant_above_overhead() {
        let messages = vec![
            Message::new(Role::User, vec![InputContent::Text("hello there".into())]),
            Message::new(
                Role::User,
                vec![InputContent::ImageUrl("https://example.com/a.png".into())],
            ),
            Message::new(
                Role::Assistant,
                vec![InputContent::ToolCall {
                    id: "call_1".into(),
                    name: "search".into(),
                    arguments: "{\"q\":\"x\"}".into(),
                }],
            ),
            Message::new(
                Role::User,
                vec![InputContent::ToolResult {
                    call_id: "call_1".into(),
                    output: "result text".into(),
                }],
            ),
            Message::new(
                Role::Assistant,
                vec![InputContent::Reasoning {
                    data: serde_json::json!({"steps": ["a", "b"]}),
                }],
            ),
        ];

        let counter = HeuristicCounter;
        for message in &messages {
            assert!(counter.count(message) > PER_MESSAGE_OVERHEAD);
        }
    }
}
