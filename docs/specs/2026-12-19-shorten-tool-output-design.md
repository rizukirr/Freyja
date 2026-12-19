---
title: shorten-tool-output
date: 2026-12-19
status: approved
---

# shorten-tool-output: Design

## Problem

Every model call of a run sends the whole output of every tool call so far. One large file read, or many turns of ordinary results, fills the model's context and is paid for again on each call. A `Memory` cannot help during a run, since it decides once, before the run's first model call.

## Goals

1. A caller can cap every tool output the model sees. Criterion: with `Agent::tool_output_limit(n)`, the request after a tool returned more than `n` bytes holds the first and last part of the output, together at most `n` bytes, around a note with the number of bytes left out. An output of at most `n` bytes is sent unchanged.
2. A caller can cap old tool output harder. Criterion: with `Agent::old_tool_output_limit(keep, n)`, outputs outside the newest `keep` turns that ran tools are shortened to `n`, and newer ones are not. With `n` of 0 only the note is sent.
3. Output the model has not read yet is never treated as old. Criterion: with `keep` of 0 the newest tool turn's outputs are sent as with `keep` of 1.
4. Storage keeps the full output. Criterion: after a run with both limits, storage holds each output byte for byte, and so does the `AgentEvent::ToolResult` event.
5. The limits hold on every request, during a run and for turns loaded from storage, on `send`, `ask` and `resume`. Criterion: a second `send` and a `resume` over a stored large output send it shortened, with a byte count measured from the full output.
6. Shortening is safe on any text. Criterion: a limit inside a multi-byte character neither panics nor splits it, and no output is ever replaced by something as long or longer.
7. Nothing changes without the settings. Criterion: every existing test passes unedited, and a request without limits holds the full output.

## Non-goals

- Shortening anything other than tool results: messages, tool call arguments, media.
- Summarizing old steps, which is the next task of this run.
- A tool with which the model reads the part left out.
- Counting tokens. Limits are bytes, about four to a token in English text.
- Changing what a `Memory` is given. It still sees, and a token window still counts, the full stored output.

## Constraints

Run limits: at most 3 verify rounds, at most $0 on paid runs.

- No change to the `Storage` and `Memory` traits, to any stored format, or to dependencies.
- No edit to an existing test's assertions.
- `send`, `resume` and `ask` futures stay `Send`.
- MSRV 1.88.

## Approach

Pushback outcome: the smaller framing. Two settings on the agent, applied when a request is built, meet the need without a new memory type.

New public methods, named here on purpose:

- `Agent::tool_output_limit(self, bytes: usize) -> Self`
- `Agent::old_tool_output_limit(self, keep: usize, bytes: usize) -> Self`

Both are off by default, following the crate's rule of no silent degradation. When both apply to one output, the smaller limit wins.

A new private module, `src/agent/shorten.rs`, holds one pure function from a transcript and the limits to the messages to send. It clones messages, which copies pointers, and builds new content only for a message it shortens. A turn's results are those between two assistant messages, whatever role carries them, and turns are counted from the newest.

A shortened output is the start, a note on its own line, and the end. The start and the end share the limit equally, cut back to character boundaries. The note reads `[... 1234 bytes of this tool output left out ...]`. When the result would not be shorter than the output, the output is sent as it is.

The loop in `src/agent/run.rs` keeps the full transcript in its own vector and builds each request's messages from it: the system instruction, then the shortened transcript. Working from the full text every time keeps the byte counts right and makes a resumed run send what the first run would have. Hooks see the request as it is sent.

The documentation says that moving an output past `keep` changes the request at that point, so a provider's prompt cache is read up to there and rewritten after it.

## Alternatives considered

- A `Memory` wrapper. It matches the existing windows, but a memory runs once per send, so output made during a run would never be shortened.
- Shortening inside each tool, or through a hook. It works today, but storage would then hold the shortened text.
- On by default with a large limit. It protects callers who do not know the setting, but it would drop content without being asked.

## Testing

Offline tests with `ScriptedModel` in a new `tests/tool_output.rs` for goals 1 to 5 and 7, and unit tests beside the function for goal 6. The existing suite, clippy with all features, rustfmt, and docs with warnings denied all pass.

## Open questions

N/A: every question was answered by a ruling in the decision log.
