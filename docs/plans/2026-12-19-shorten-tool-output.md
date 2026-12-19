# shorten-tool-output: Implementation Plan

**Spec:** docs/specs/2026-12-19-shorten-tool-output-design.md
**Goal:** Shorten large and old tool output in what the model sees during a run, while storage keeps the full output.
**Architecture:** A new private module, `src/agent/shorten.rs`, turns a transcript and two limits into the messages to send. The loop in `src/agent/run.rs` keeps the full transcript and builds every request from it through that module. Two builder methods on `Agent` set the limits, both off by default.

## Global constraints

- No change to the `Storage` and `Memory` traits, to any stored format, or to dependencies.
- No edit to an existing test's assertions.
- `send`, `resume` and `ask` futures stay `Send`.
- MSRV 1.88.
- No em dash, en dash, semicolon in prose, or curly quote in any comment, doc, changelog line or commit message. Commit messages carry no attribution trailer.

### Task 1: Tool output limits on every request → verify: `cargo test --all-features`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, `cargo fmt --all --check` and `RUSTDOCFLAGS="-D warnings" cargo doc --no-deps --all-features` exit 0, and `git diff --name-only HEAD~1 -- tests` lists no file other than `tests/tool_output.rs`

**Blocked by:** none

**Files:**
- Create: `src/agent/shorten.rs`
- Create: `tests/tool_output.rs`
- Modify: `src/agent/run.rs`
- Modify: `src/agent/mod.rs`
- Modify: `CHANGELOG.md`
- Modify: `README.md`

- [ ] Step 1: Create `tests/tool_output.rs`:

````rust
//! Tool output shortened in what the model sees, and whole in storage.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, AgentEvent, Context, Decision, Error, GenerateRequest, InMemoryStorage, InputContent,
    Message, Tool, ToolDefinition, ToolFuture,
};
use serde_json::json;
use std::sync::Arc;

/// A tool that returns the text it was asked for, repeated.
struct Read;

impl Tool for Read {
    fn name(&self) -> &str {
        "read"
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("read", "reads")
    }

    fn call<'a>(&'a self, arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments: serde_json::Value = serde_json::from_str(arguments).expect("JSON");
            Ok(full(arguments["text"].as_str().unwrap_or_default()))
        })
    }
}

/// What `Read` returns for `text`: 1,000 bytes for one letter.
fn full(text: &str) -> String {
    text.repeat(1_000)
}

fn note(bytes: usize) -> String {
    format!("[... {bytes} bytes of this tool output left out ...]")
}

/// `full(letter)` under a limit of 100 bytes.
fn cut(letter: &str) -> String {
    let end = letter.repeat(50);
    format!("{end}\n{}\n{end}", note(900))
}

/// A script that reads each of `letters` in its own turn.
fn reads(letters: &[&str]) -> ScriptedModel {
    letters.iter().fold(ScriptedModel::new(), |model, letter| {
        model.tool_call("read", json!({ "text": letter }))
    })
}

fn outputs(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|part| match part {
            InputContent::ToolResult { output, .. } => Some(output.clone()),
            _ => None,
        })
        .collect()
}

fn last_sent(requests: &[GenerateRequest]) -> Vec<String> {
    outputs(&requests.last().expect("a request").messages)
}

#[tokio::test]
async fn a_large_output_is_shortened_for_the_model_and_whole_everywhere_else() {
    let model = Arc::new(reads(&["a"]).text("done"));
    let agent = Agent::new(model.clone())
        .system("be brief")
        .tool(Read)
        .tool_output_limit(100);
    let mut chat = agent.conversation(InMemoryStorage::new());
    let mut seen = Vec::new();
    chat.send("go")
        .stream(|event| {
            if let AgentEvent::ToolResult { output, .. } = event {
                seen.push(output);
            }
        })
        .await
        .expect("answers");

    assert_eq!(last_sent(&model.requests()), [cut("a")]);
    assert_eq!(outputs(chat.storage().messages()), [full("a")]);
    assert_eq!(seen, [full("a")]);
}

#[tokio::test]
async fn an_output_within_the_limit_is_sent_unchanged() {
    for agent in [
        |agent: Agent| agent,
        |agent: Agent| agent.tool_output_limit(1_000),
    ] {
        let model = Arc::new(reads(&["a"]).text("done"));
        agent(Agent::new(model.clone()).tool(Read))
            .ask("go")
            .await
            .expect("answers");
        assert_eq!(last_sent(&model.requests()), [full("a")]);
    }
}

#[tokio::test]
async fn old_outputs_are_shortened_as_newer_ones_arrive() {
    // Keeping no turn still keeps the newest, which the model has not read.
    for keep in [0, 1] {
        let model = Arc::new(reads(&["a", "b", "c"]).text("done"));
        let agent = Agent::new(model.clone())
            .tool(Read)
            .old_tool_output_limit(keep, 0);
        let mut chat = agent.conversation(InMemoryStorage::new());
        chat.send("go").await.expect("answers");

        let sent: Vec<_> = model
            .requests()
            .iter()
            .map(|request| outputs(&request.messages))
            .collect();
        let gone = note(1_000);
        assert_eq!(
            sent,
            [
                vec![],
                vec![full("a")],
                vec![gone.clone(), full("b")],
                vec![gone.clone(), gone, full("c")],
            ]
        );
        assert_eq!(
            outputs(chat.storage().messages()),
            [full("a"), full("b"), full("c")]
        );
    }
}

#[tokio::test]
async fn the_smaller_limit_wins_on_an_old_output() {
    for (every, old) in [(100, 400), (400, 100)] {
        let model = Arc::new(reads(&["a", "b"]).text("done"));
        Agent::new(model.clone())
            .tool(Read)
            .tool_output_limit(every)
            .old_tool_output_limit(1, old)
            .ask("go")
            .await
            .expect("answers");
        assert_eq!(last_sent(&model.requests())[0], cut("a"));
    }
}

#[tokio::test]
async fn stored_output_is_shortened_on_the_next_send_and_on_resume() {
    let down = Error::RateLimit {
        endpoint: "scripted".into(),
        retry_after: None,
        body: "slow down".into(),
    };
    let model = Arc::new(reads(&["a"]).error(down).text("done").text("again"));
    let agent = Agent::new(model.clone()).tool(Read).tool_output_limit(100);
    let mut chat = agent.conversation(InMemoryStorage::new());

    chat.send("go").await.expect_err("the second call fails");
    chat.resume(|_| Decision::Allow).await.expect("answers");
    assert_eq!(last_sent(&model.requests()), [cut("a")]);

    chat.send("more").await.expect("answers");
    assert_eq!(last_sent(&model.requests()), [cut("a")]);
    assert_eq!(outputs(chat.storage().messages()), [full("a")]);
}
````

- [ ] Step 2: Run `cargo test --all-features --test tool_output` and see it fail to compile, since the two methods do not exist yet.
- [ ] Step 3: Create `src/agent/shorten.rs`:

````rust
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
pub(crate) fn visible(transcript: &[Message], limits: Limits) -> Vec<Message> {
    let mut messages = transcript.to_vec();
    let mut turns = 0;
    let mut in_turn = false;
    for message in messages.iter_mut().rev() {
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
                shorten_results(message, limit);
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

/// Shortens every tool output in `message` to `limit`. A message with nothing
/// over the limit keeps sharing its content with the transcript.
fn shorten_results(message: &mut Message, limit: usize) {
    let over = |part: &InputContent| matches!(part, InputContent::ToolResult { output, .. } if output.len() > limit);
    if !message.content.iter().any(over) {
        return;
    }
    message.content = message
        .content
        .iter()
        .map(|part| match part {
            InputContent::ToolResult { call_id, output } => InputContent::ToolResult {
                call_id: call_id.clone(),
                output: shorten(output, limit).unwrap_or_else(|| output.clone()),
            },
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
        let sent = visible(&transcript, limits);
        assert_ne!(sent[2], transcript[2]);
        assert_eq!(sent[3..], transcript[3..]);
        assert_eq!(visible(&transcript, Limits::default()), transcript);
    }
}
````

- [ ] Step 4: Change `src/agent/run.rs` as this diff says:

````diff
diff --git a/src/agent/run.rs b/src/agent/run.rs
index 8ca9b68..38777eb 100644
--- a/src/agent/run.rs
+++ b/src/agent/run.rs
@@ -112,7 +112,7 @@ impl Agent {
         result
     }
 
-    /// Runs the tool loop over `messages`, saving each step as it finishes.
+    /// Runs the tool loop over `transcript`, saving each step as it finishes.
     ///
     /// Crate-private: the public way in is [`crate::Conversation::send`]. A
     /// step is one model reply, or the results of the tools one reply asked
@@ -124,6 +124,9 @@ impl Agent {
     /// `ToolChoice::Auto` afterwards. Left in place it would force a tool call
     /// every round, and the model could never produce a final answer.
     ///
+    /// Each request holds `transcript` with its tool output shortened to the
+    /// agent's limits. `steps` saves the output whole.
+    ///
     /// `cx` is handed to every tool call and is never sent to the model.
     ///
     /// With a sink, every request streams and its events go to the sink as
@@ -136,7 +139,7 @@ impl Agent {
     /// call, so `Required` is sent as `Auto` from the first request.
     pub(crate) async fn run_inner(
         &self,
-        messages: Vec<Message>,
+        mut transcript: Vec<Message>,
         mut steps: Steps<'_>,
         cx: &Context,
         mut sink: Option<&mut (dyn FnMut(AgentEvent) + Send + '_)>,
@@ -147,7 +150,6 @@ impl Agent {
         if resumed && request.tool_choice == Some(ToolChoice::Required) {
             request.tool_choice = Some(ToolChoice::Auto);
         }
-        request.messages = messages;
         request.tools = self.definitions.clone();
 
         let mut usage = spent;
@@ -156,32 +158,22 @@ impl Agent {
         let mut turns = 0usize;
 
         for turn in 0..self.max_turns {
-            // Prepended to the transcript and taken off again, rather than
-            // swapped for a copy carrying it. The copy was a deep clone of
-            // every message on every turn, and this moves the same pointers
-            // twice instead.
-            //
-            // Taken off whether the request succeeded or failed, so no path
-            // hands the caller a vector with the instruction in it. Nothing
-            // returns between the two, which is what makes that true.
-            if let Some(system) = &self.system {
-                request
-                    .messages
-                    .insert(0, Message::text(crate::Role::System, system.clone()));
-            }
+            // Built anew from the whole transcript for every request. A message
+            // shares its content, so this copies pointers, and text only where
+            // an output is shortened.
+            request.messages = self
+                .system
+                .iter()
+                .map(|system| Message::text(crate::Role::System, system.clone()))
+                .chain(super::shorten::visible(&transcript, self.output_limits))
+                .collect();
 
             if shared_spent(cx) {
-                if self.system.is_some() {
-                    request.messages.remove(0);
-                }
                 stop = StopReason::OverBudget;
                 break;
             }
 
             if let Some(reason) = cx.get::<Cancel>().and_then(Cancel::reason) {
-                if self.system.is_some() {
-                    request.messages.remove(0);
-                }
                 stop = StopReason::Stopped(reason);
                 break;
             }
@@ -189,9 +181,6 @@ impl Agent {
             if let Some(reason) =
                 super::hook::first_stop(&self.hooks, |hook| hook.before_model(&request, cx))
             {
-                if self.system.is_some() {
-                    request.messages.remove(0);
-                }
                 stop = StopReason::Stopped(reason);
                 break;
             }
@@ -232,10 +221,6 @@ impl Agent {
                 None => Some(call.await),
             };
 
-            if self.system.is_some() {
-                request.messages.remove(0);
-            }
-
             let response = match response {
                 None => break,
                 Some(Ok(response)) => response,
@@ -262,7 +247,7 @@ impl Agent {
             // Saved before the hooks and the tools, so a run that dies from
             // here on leaves the reply in storage and its calls waiting.
             let reply = response.to_message();
-            request.messages.push(reply.clone());
+            transcript.push(reply.clone());
             steps.unsaved.push(reply);
             self.save(&mut steps).await?;
 
@@ -336,7 +321,7 @@ impl Agent {
             let (results, tool_stop) = self
                 .run_calls(&calls, denials, cx, &mut usage, sink.as_deref_mut())
                 .await;
-            request.messages.extend(results.iter().cloned());
+            transcript.extend(results.iter().cloned());
             steps.unsaved.extend(results);
             self.save(&mut steps).await?;
             if let Some(reason) = tool_stop {
````

- [ ] Step 5: Change `src/agent/mod.rs` as this diff says:

````diff
diff --git a/src/agent/mod.rs b/src/agent/mod.rs
index 3ecb281..fd7b24c 100644
--- a/src/agent/mod.rs
+++ b/src/agent/mod.rs
@@ -9,6 +9,7 @@ mod hook;
 mod otel;
 pub(crate) mod repair;
 mod run;
+mod shorten;
 mod team;
 mod tool;
 #[cfg(feature = "tracing")]
@@ -55,6 +56,7 @@ pub struct Agent {
     system: Option<String>,
     memory: Option<Arc<dyn crate::Memory>>,
     token_budget: Option<u64>,
+    output_limits: shorten::Limits,
     /// The members a team lets this agent hand the conversation to.
     pub(crate) transfers: Vec<String>,
 }
@@ -144,7 +146,8 @@ pub enum AgentEvent {
         id: String,
         /// The tool that ran.
         name: String,
-        /// What the model will read.
+        /// The whole output, even where [`Agent::tool_output_limit`] or
+        /// [`Agent::old_tool_output_limit`] sends the model less of it.
         output: String,
     },
     /// A team member handed the conversation to another, which is about to
@@ -249,6 +252,7 @@ impl Agent {
             system: None,
             memory: None,
             token_budget: None,
+            output_limits: shorten::Limits::default(),
             transfers: Vec::new(),
         }
     }
@@ -403,6 +407,48 @@ impl Agent {
         self
     }
 
+    /// Sends the model at most `bytes` of each tool output.
+    ///
+    /// A longer output is sent as its start and its end around a note saying
+    /// how many bytes are missing, so one large result cannot fill the
+    /// context. The note comes on top of `bytes`, and an output it would make
+    /// no shorter is sent whole. English text runs at about four bytes a
+    /// token. Unset, every output is sent whole.
+    ///
+    /// Only what the model sees is shortened. Storage, [`crate::Hook`]s that
+    /// watch tools and [`AgentEvent::ToolResult`] get the whole output, and a
+    /// [`crate::Memory`] is given it too.
+    ///
+    /// ```no_run
+    /// # fn build(client: freyja::Client) -> freyja::Agent {
+    /// freyja::Agent::new(client)
+    ///     .max_turns(100)
+    ///     .tool_output_limit(40_000)
+    ///     .old_tool_output_limit(5, 1_000)
+    /// # }
+    /// ```
+    pub fn tool_output_limit(mut self, bytes: usize) -> Self {
+        self.output_limits.every = Some(bytes);
+        self
+    }
+
+    /// Sends the model at most `bytes` of each old tool output, shortened as
+    /// [`Agent::tool_output_limit`] does.
+    ///
+    /// An output is old once `keep` later turns ran tools, where a turn is one
+    /// model reply and the results of every tool it asked for. The newest
+    /// turn's output is never old, even with a `keep` of 0, since the model
+    /// has not read it yet. With `bytes` of 0 only the note is sent. With both
+    /// limits set, the smaller one applies to an old output.
+    ///
+    /// Each turn makes one more turn's output old, which changes the request
+    /// from that point on. A provider's prompt cache still serves everything
+    /// before it, and the `keep` newest turns are read again at full price.
+    pub fn old_tool_output_limit(mut self, keep: usize, bytes: usize) -> Self {
+        self.output_limits.old = Some((keep, bytes));
+        self
+    }
+
     /// Decides what the model sees of each conversation.
     ///
     /// Unset, every stored turn is sent. Pass a [`crate::Window`] to bound
````

- [ ] Step 6: Change `CHANGELOG.md` and `README.md` as these diffs say:

````diff
diff --git a/CHANGELOG.md b/CHANGELOG.md
index 45d47b5..e375447 100644
--- a/CHANGELOG.md
+++ b/CHANGELOG.md
@@ -8,6 +8,7 @@ Notable changes per release. Freyja is pre-1.0, so a minor version may break.
 
 - `Conversation::resume` continues any unfinished run from its last saved step, not only one with tool calls waiting: a run whose model call failed, whose process died, or that stopped at its turn limit or budget. Finished tools are not run again.
 - `Conversation::unfinished` says whether there is a run to continue, for a program that restarts over the same storage.
+- `Agent::tool_output_limit` sends the model at most so many bytes of each tool output, as its start and its end around a note saying how much is missing. `Agent::old_tool_output_limit` does the same for output older than the newest few turns that ran tools. Both apply to every request of a run, both are off unless set, and storage keeps the whole output.
 
 ### Changed
 
diff --git a/README.md b/README.md
index ce1e110..5f52e66 100644
--- a/README.md
+++ b/README.md
@@ -86,7 +86,7 @@ async fn main() -> Result<(), freyja::Error> {
 | Area | What you get |
 |---|---|
 | Agents | Tools from plain functions or any MCP server, parallel tool calls, guards that approve or refuse a call, pausing for a human, hooks around every call |
-| Conversations | In-memory, file, Postgres, MySQL or SQLite storage, windows and summaries that keep long chats within the context, and runs that save each step and continue after a failure or a crash |
+| Conversations | In-memory, file, Postgres, MySQL or SQLite storage, windows, summaries and tool output limits that keep long chats within the context, and runs that save each step and continue after a failure or a crash |
 | Multi-agent | One agent as another's tool, and teams that hand a conversation to each other |
 | Control | Token budgets, dollar cost limits and a stop signal, each shared by every agent in a request, plus retries and a fallback model |
 | Retrieval | Embeddings on OpenAI and Gemini, and an index an agent can search by meaning and by words together, in memory, in SQLite or in Postgres with pgvector, filtered by metadata |
````

- [ ] Step 7: Run every command of the verify clause.
- [ ] Step 8: Commit these six files with the message `Shorten large and old tool output in what the model sees`.
