//! freyja tools served to any MCP client. See [`Mcp::server`].

use crate::{Mcp, McpError};
use freyja::{Context, Tool, ToolDefinition};
use rmcp::ServiceExt;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    JsonObject, ListToolsResult, PaginatedRequestParams, ServerCapabilities, ServerConfig,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::{ErrorData, ServerHandler};
use std::sync::Arc;

impl Mcp {
    /// Starts an MCP server that offers freyja tools to any MCP client, such
    /// as Claude Code or another freyja agent through [`Mcp::spawn`].
    ///
    /// `name` and `version` are what clients see. Add tools, then serve:
    ///
    /// ```no_run
    /// use freyja::tool;
    /// use freyja_mcp::Mcp;
    ///
    /// /// Adds two numbers
    /// #[tool]
    /// fn add(a: i64, b: i64) -> i64 {
    ///     a + b
    /// }
    ///
    /// # async fn run() -> Result<(), freyja_mcp::McpError> {
    /// Mcp::server("calculator", "0.1.0").tool(add).serve_stdio().await
    /// # }
    /// ```
    pub fn server(name: impl Into<String>, version: impl Into<String>) -> McpServer {
        McpServer {
            info: Implementation::new(name, version),
            tools: Vec::new(),
            context: Arc::new(Context::new()),
        }
    }
}

/// An MCP server made of freyja tools, waiting to be served. Made by
/// [`Mcp::server`].
#[must_use = "a server does nothing until it is served"]
pub struct McpServer {
    info: Implementation,
    /// Each tool with its MCP listing, built once when it is added, so a
    /// listing copies no schema.
    tools: Vec<(Arc<dyn Tool>, rmcp::model::Tool)>,
    context: Arc<Context>,
}

impl McpServer {
    /// Adds a tool, replacing any already added under the same name.
    pub fn tool(self, tool: impl Tool + 'static) -> Self {
        self.tools([Arc::new(tool) as Arc<dyn Tool>])
    }

    /// Adds several tools: `#[tool]` functions, as in `.tools([read, write])`,
    /// or another server's from [`Mcp::tools`]. Each replaces any already
    /// added under the same name.
    pub fn tools(mut self, tools: impl IntoIterator<Item = impl Into<Arc<dyn Tool>>>) -> Self {
        for tool in tools {
            let tool: Arc<dyn Tool> = tool.into();
            let listing = describe(tool.definition());
            self.tools
                .retain(|(existing, _)| existing.name() != tool.name());
            self.tools.push((tool, listing));
        }
        self
    }

    /// The context every tool call gets, for shared state such as a
    /// database pool. Empty unless set.
    pub fn context(mut self, context: Context) -> Self {
        self.context = Arc::new(context);
        self
    }

    /// Serves over standard input and output until the client disconnects.
    /// This is how a client that spawns the server, like Claude Code or
    /// [`Mcp::spawn`], talks to it.
    pub async fn serve_stdio(self) -> Result<(), McpError> {
        self.serve(rmcp::transport::stdio()).await
    }

    /// Serves over any rmcp server transport, such as an in-memory pipe in a
    /// test, until the client disconnects.
    pub async fn serve<T, E, A>(self, transport: T) -> Result<(), McpError>
    where
        T: rmcp::transport::IntoTransport<RoleServer, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let name = self.info.name.clone();
        let running = Handler(Arc::new(self))
            .serve(transport)
            .await
            .map_err(|error| McpError::new(&name, "the opening handshake failed", error))?;
        running
            .waiting()
            .await
            .map_err(|error| McpError::new(&name, "the server stopped unexpectedly", error))?;
        Ok(())
    }
}

impl std::fmt::Debug for McpServer {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names: Vec<&str> = self.tools.iter().map(|(tool, _)| tool.name()).collect();
        formatter
            .debug_struct("McpServer")
            .field("name", &self.info.name)
            .field("version", &self.info.version)
            .field("tools", &names)
            .finish_non_exhaustive()
    }
}

/// rmcp clones its handler, so the server sits behind an `Arc`.
#[derive(Clone)]
struct Handler(Arc<McpServer>);

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(self.0.info.clone())
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        // A clone shares the schema, which sits behind an `Arc`.
        let tools = self
            .0
            .tools
            .iter()
            .map(|(_, listing)| listing.clone())
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some((tool, _)) = self
            .0
            .tools
            .iter()
            .find(|(tool, _)| tool.name() == request.name)
        else {
            return Err(ErrorData::invalid_params(
                format!("no tool named {}", request.name),
                None,
            ));
        };
        let arguments =
            serde_json::Value::Object(request.arguments.unwrap_or_default()).to_string();
        let result = match tool.call(&arguments, &self.0.context).await {
            Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
            // The model on the other side reads this, so it is a result, not a protocol error.
            Err(error) => CallToolResult::error(vec![ContentBlock::text(error.to_string())]),
        };
        Ok(result.into())
    }
}

/// A freyja tool definition as the MCP tool a client lists.
fn describe(definition: ToolDefinition) -> rmcp::model::Tool {
    let schema: JsonObject = match definition.parameters {
        serde_json::Value::Object(schema) => schema,
        _ => JsonObject::from_iter([("type".to_string(), "object".into())]),
    };
    rmcp::model::Tool::new_with_raw(
        definition.name,
        definition.description.map(Into::into),
        schema,
    )
}
