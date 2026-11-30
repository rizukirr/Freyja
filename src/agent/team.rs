//! Agents that hand one conversation to each other.

use crate::{Agent, Context, Conversation, Storage, Tool, ToolDefinition, ToolFuture};
use serde_json::json;
use std::fmt;

/// Agents that hand a conversation to each other.
///
/// Each member gets one tool per other member, named `transfer_to_<name>`,
/// that takes no arguments. When a member calls it and its guard allows it,
/// the turn's other calls run, and the named member then continues the same
/// send on the full history, under its own system prompt and tools. The
/// member that gave the final answer is [`crate::Run::agent`].
///
/// Later sends go to the member last handed to. It is read from the stored
/// transcript, so a conversation reopened on the same storage keeps it.
/// More than three handoffs in one send stop with
/// [`crate::StopReason::HandedOff`], and the next send goes to that member.
///
/// ```no_run
/// # async fn run(client: freyja::Client) -> Result<(), freyja::Error> {
/// use freyja::{Agent, InMemoryStorage, Team};
///
/// let team = Team::new()
///     .agent(
///         "desk",
///         "Greets users and routes them",
///         Agent::new(client.clone()).system("You are the front desk."),
///     )
///     .agent(
///         "billing",
///         "Answers questions about invoices",
///         Agent::new(client).system("You handle billing."),
///     );
/// let mut chat = team.conversation("desk", InMemoryStorage::new());
/// let run = chat.send("Why was I charged twice?").await?;
/// println!("{}: {}", run.agent.unwrap_or_default(), run.answer);
/// # Ok(())
/// # }
/// ```
#[derive(Clone, Default)]
pub struct Team {
    members: Vec<(String, String, Agent)>,
}

impl fmt::Debug for Team {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_list()
            .entries(self.members.iter().map(|(name, ..)| name))
            .finish()
    }
}

impl Team {
    /// A team with no members.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a member. `description` tells the other members when to hand over
    /// to it.
    ///
    /// # Panics
    ///
    /// When `name` is empty, has a character outside `[A-Za-z0-9_-]`, or is
    /// already a member.
    pub fn agent(
        mut self,
        name: impl Into<String>,
        description: impl Into<String>,
        agent: Agent,
    ) -> Self {
        let name = name.into();
        assert!(!name.is_empty(), "a team member needs a name");
        assert!(
            name.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
            "team member name '{name}' may only hold A-Z, a-z, 0-9, '_' and '-'"
        );
        assert!(
            !self.members.iter().any(|(taken, ..)| *taken == name),
            "team member '{name}' is already in the team"
        );
        self.members.push((name, description.into(), agent));
        self
    }

    /// A conversation whose first message goes to `start`.
    ///
    /// # Panics
    ///
    /// When `start` is not a member.
    pub fn conversation<S: Storage>(&self, start: &str, storage: S) -> Conversation<S> {
        assert!(
            self.members.iter().any(|(name, ..)| name == start),
            "team start '{start}' is not a member"
        );
        let prepared = self
            .members
            .iter()
            .map(|(name, _, agent)| {
                let mut agent = agent.clone();
                for (other, description, _) in &self.members {
                    if other != name {
                        agent = agent.tool(Transfer {
                            tool: format!("transfer_to_{other}"),
                            target: other.clone(),
                            description: description.clone(),
                        });
                        agent.transfers.push(other.clone());
                    }
                }
                (name.clone(), agent)
            })
            .collect();
        Conversation::with_team(prepared, start.to_string(), storage)
    }
}

/// The tool that names the member to hand over to. The loop does the handing.
struct Transfer {
    tool: String,
    target: String,
    description: String,
}

impl Tool for Transfer {
    fn name(&self) -> &str {
        &self.tool
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(
            &self.tool,
            format!(
                "Hand the conversation to {}: {}",
                self.target, self.description
            ),
        )
        .parameters(json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        }))
        .strict(true)
    }

    fn call<'a>(&'a self, _arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move { Ok(format!("transferred to {}", self.target)) })
    }
}
