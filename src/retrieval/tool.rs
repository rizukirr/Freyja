//! The search tool an `Index` offers an agent.

use super::Index;
use crate::{Budget, Context, Cost, MeteredFuture, Tool, ToolDefinition, ToolError, ToolFuture};
use serde::Deserialize;
use serde_json::json;

/// An [`Index`] offered to an agent as a search tool. Made with
/// [`Index::into_tool`].
#[derive(Debug, Clone)]
pub struct IndexTool {
    index: Index,
    name: String,
    description: String,
    k: usize,
    filter: Option<serde_json::Value>,
    hybrid: bool,
}

impl IndexTool {
    pub(super) fn new(index: Index, name: String, description: String, k: usize) -> Self {
        Self {
            index,
            name,
            description,
            k,
            filter: None,
            hybrid: false,
        }
    }

    /// Searches only the texts whose metadata matches `filter`, the way
    /// [`Index::search_filtered`] does. The model cannot see or change the
    /// filter, so `json!({"user": user_id})` keeps an agent inside one
    /// user's documents.
    pub fn filter(mut self, filter: serde_json::Value) -> Self {
        self.filter = Some(filter);
        self
    }

    /// Searches by meaning and by words together, the way
    /// [`Index::search_hybrid`] does, so the model finds a text by an exact
    /// name or code as well as by what it means.
    pub fn hybrid(mut self) -> Self {
        self.hybrid = true;
        self
    }
}

#[derive(Deserialize)]
struct Query {
    query: String,
}

impl Tool for IndexTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new(&self.name, &self.description)
            .parameters(json!({
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "What to look for, in plain words."
                    }
                },
                "required": ["query"],
                "additionalProperties": false
            }))
            .strict(true)
    }

    fn call<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move { self.call_metered(arguments, cx).await.0 })
    }

    fn call_metered<'a>(&'a self, arguments: &'a str, cx: &'a Context) -> MeteredFuture<'a> {
        Box::pin(async move {
            let query = match serde_json::from_str::<Query>(arguments) {
                Ok(parsed) => parsed.query,
                Err(error) => return (Err(ToolError::Arguments(error)), None),
            };
            let filter = self.filter.as_ref();
            let found = if self.hybrid {
                self.index
                    .search_hybrid_metered(&query, self.k, filter)
                    .await
            } else {
                self.index.search_metered(&query, self.k, filter).await
            };
            let (hits, usage) = match found {
                Ok(found) => found,
                Err(error) => {
                    return (
                        Err(ToolError::Execution(format!("search failed: {error}"))),
                        None,
                    );
                }
            };
            if let Some(usage) = &usage {
                if let Some(budget) = cx.get::<Budget>() {
                    budget.charge(usage);
                }
                if let Some(cost) = cx.get::<Cost>() {
                    cost.charge(self.index.model(), usage);
                }
            }
            let output = if hits.is_empty() {
                "no results".to_string()
            } else {
                hits.iter()
                    .enumerate()
                    .map(|(i, hit)| {
                        format!("{}. {}{}", i + 1, hit.text, metadata_lines(&hit.metadata))
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n")
            };
            (Ok(output), usage)
        })
    }
}

/// The metadata of a hit as the model reads it: one indented `key: value`
/// line per field of an object, or the JSON of anything else. Nothing for
/// an empty object or null.
fn metadata_lines(metadata: &serde_json::Value) -> String {
    use serde_json::Value;
    match metadata {
        Value::Null => String::new(),
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| match value {
                Value::String(text) => format!("\n   {key}: {text}"),
                other => format!("\n   {key}: {other}"),
            })
            .collect(),
        other => format!("\n   {other}"),
    }
}
