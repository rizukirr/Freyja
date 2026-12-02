//! An agent offered to another agent as a tool.

use crate::{
    Agent, Context, MeteredFuture, StopReason, Tool, ToolDefinition, ToolError, ToolFuture,
};
use serde::Deserialize;
use serde_json::json;
use std::fmt;

/// An [`Agent`] another agent can call, made by [`Agent::into_tool`].
///
/// The calling model passes one string, `task`. Each call runs the inner agent
/// on it with no history, so the inner agent sees nothing of the outer
/// conversation and remembers nothing between calls. Only its final answer
/// goes back. The outer run's [`Context`] reaches the inner agent's tools.
///
/// When the inner run ends any way but [`StopReason::Answered`], or fails, the
/// calling model gets an `error:` result saying why and its run carries on.
/// The inner run's tokens are added to the outer run's usage and count against
/// its budget, except for a run that failed with an [`crate::Error`].
///
/// The outer agent's guard and hooks see only this one call. To vet the inner
/// agent's tools, set a guard on the inner agent.
#[derive(Clone)]
pub struct AgentTool {
    agent: Agent,
    name: String,
    description: String,
}

#[derive(Deserialize)]
struct Task {
    task: String,
}

impl AgentTool {
    pub(crate) fn new(agent: Agent, name: String, description: String) -> Self {
        Self {
            agent,
            name,
            description,
        }
    }
}

impl fmt::Debug for AgentTool {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AgentTool")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl Tool for AgentTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(&self.name, &self.description)
            .parameters(json!({
                "type": "object",
                "properties": {
                    "task": {
                        "type": "string",
                        "description": "What to do, with everything needed to do it."
                    }
                },
                "required": ["task"],
                "additionalProperties": false
            }))
            .strict(true)
    }

    fn call<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move { self.call_metered(arguments, cx).await.0 })
    }

    fn call_metered<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> MeteredFuture<'a> {
        Box::pin(async move {
            let task = match serde_json::from_str::<Task>(arguments) {
                Ok(parsed) => parsed.task,
                Err(error) => return (Err(ToolError::Arguments(error)), None),
            };
            match self
                .agent
                .conversation(Vec::new())
                .send(task)
                .context(cx)
                .await
            {
                Ok(run) => {
                    let result = if run.stop == StopReason::Answered {
                        Ok(run.answer)
                    } else {
                        Err(ToolError::Execution(format!(
                            "the {} agent stopped without answering: {:?}",
                            self.name, run.stop
                        )))
                    };
                    (result, Some(run.usage))
                }
                Err(error) => (
                    Err(ToolError::Execution(format!(
                        "the {} agent failed: {error}",
                        self.name
                    ))),
                    None,
                ),
            }
        })
    }
}
