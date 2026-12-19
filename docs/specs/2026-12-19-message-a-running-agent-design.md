---
title: message-a-running-agent
date: 2026-12-19
status: approved
---

# message-a-running-agent: Design

## Problem

While a run is going on, `Conversation::send` holds the conversation exclusively, so a caller cannot tell the agent anything until it stops. A user who sees a long run going the wrong way can only cancel it, and a user with a next request has to wait for the end to hand it over.

## Goals

1. A caller can send a message to a running agent. Criterion: a message sent with `Inbox::send` while a tool runs is in the next model request, after that turn's tool results, and the run carries on.
2. A message waiting when the model answers is not left behind. Criterion: a message sent during the model call that answers leads to one more model call in the same run, whose request ends in that message.
3. A caller can queue a follow-up. Criterion: with two messages queued through `Inbox::follow_up`, no request holds a follow-up before the model has answered what came before it, each is delivered in its own request in the order queued, and `Run::answer` is the answer to the last one.
4. Delivered messages are saved in the place the model saw them, before the request that carries them. Criterion: when that request fails, storage holds the message after the steps before it, `unfinished` is true, and `resume` makes a request ending in it.
5. No message is lost when a run stops first. Criterion: after a run ends on its turn limit, a budget or a cancel, or with its turns used up by an answer, an undelivered message is still returned by `Inbox::take`, or reaches the model in the next run. A run that answers on its last allowed turn still returns `Answered` with that answer.
6. The rules of `send` hold when messages were waiting before it. Criterion: messages left in the inbox are delivered ahead of the new message, a failed first call still does not store the new message, and a `send` that answers a waiting tool call still reaches the model with its result directly after the call.
7. A resumed run keeps every message of its run. Criterion: with a `Window` too small for the run, the request `resume` makes holds both the message that began the run and one sent during it, in that order, each once.
8. The handle works across a team's handoffs and `clear`. Criterion: a message sent during a handoff's tool call reaches the next member's first request, and `clear` empties the inbox.
9. Nothing else changes. Criterion: every existing test passes unedited.

## Non-goals

- Interrupting a model call or a tool in progress. `Cancel` does that.
- An inbox for `Agent::ask`, which keeps no conversation. A caller uses `agent.conversation(Vec::new())`.
- Reaching an agent called as a tool. The inbox belongs to one conversation.
- Saving undelivered messages. They live in the process until delivered.
- A new event when a message is delivered.

## Constraints

Run limits: at most 3 verify rounds, at most $0 on paid runs.

- No change to the `Storage` trait, to any stored format, or to dependencies.
- No edit to an existing test's assertions.
- `send`, `resume` and `ask` futures stay `Send`.
- MSRV 1.88.

## Approach

Pushback outcome: the smaller framing. One handle that belongs to the conversation, instead of a new option on every run builder.

`Conversation::inbox` returns an `Inbox`, a cheap clone sharing one queue with the conversation. It has three methods: `send`, `follow_up`, and `take`, which takes back everything not delivered, sent messages first. A caller takes the handle before it starts a run, and uses it from any task.

The loop in `src/agent/run.rs` delivers at two points. Before each model call, once the budget and cancel checks have passed, it delivers every sent message. When the model answers, and turns are left and the run was not cancelled, it delivers the waiting sent messages, or else the oldest follow-up, and goes round again instead of stopping. Delivering means adding to the request and appending to storage in one step, so a later failure cannot lose the message.

A fresh `send` keeps its rule that a failed first call stores nothing of its message. So the messages waiting before it are saved and placed ahead of the new one, and a message that arrives between the start and the first call waits for the second. If the conversation has tool calls waiting for an answer, nothing goes ahead of the new message, because it may be their result.

Only an `Answered` stop delivers a follow-up. Every other stop leaves both queues as they are, for the next run or `take`.

`resume` puts back every user message since the last answer, not only the newest, because a run can now hold several.

`ToolChoice::Required` stays a first-request setting: a message delivered later in the run does not force a call again. A `resume` whose last stored message is the user's sends it as given, as today.

Each model call counts against the same turn limit and budget as the rest of the run.

## Alternatives considered

- A handle in `Context`, like `Cancel`. An agent called as a tool gets the same context, so it would take messages meant for the main agent.
- An `.inbox(&inbox)` option on `send`, `resume` and `ask`. It needs an option in three builders, and a caller who forgets it on `resume` leaves messages undelivered.
- One queue with a flag per message. It saves one field and makes both delivery points filter.

## Testing

Offline tests with `ScriptedModel` in a new `tests/inbox.rs`, at least one per goal. The existing suite, clippy with all features, rustfmt, and docs with warnings denied all pass.

## Open questions

N/A: every question was answered by a ruling in the decision log.
