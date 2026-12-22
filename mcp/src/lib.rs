//! The tools of any [MCP](https://modelcontextprotocol.io) server, as
//! [freyja] tools, through the official [rmcp] SDK.
//!
//! [`Mcp::spawn`] starts a local server as a child process that speaks over
//! its standard input and output. [`Mcp::connect`] reaches a remote server
//! over Streamable HTTP. [`Mcp::tools`] lists the server's tools, ready for
//! [`freyja::Agent::tools`]:
//!
//! ```no_run
//! # async fn run(client: freyja::Client) -> Result<(), Box<dyn std::error::Error>> {
//! use freyja::Agent;
//! use freyja_mcp::Mcp;
//!
//! let files = Mcp::spawn("npx", ["-y", "@modelcontextprotocol/server-filesystem", "/srv/docs"]).await?;
//! let agent = Agent::new(client).tools(files.tools().await?);
//! # Ok(())
//! # }
//! ```
//!
//! [`Mcp::server`] goes the other way: it serves freyja tools, such as
//! `#[tool]` functions, to any MCP client over stdio:
//!
//! ```no_run
//! use freyja::tool;
//! use freyja_mcp::Mcp;
//!
//! #[tool(description = "Adds two numbers")]
//! fn add(a: i64, b: i64) -> i64 {
//!     a + b
//! }
//!
//! # async fn run() -> Result<(), freyja_mcp::McpError> {
//! Mcp::server("calculator", "0.1.0").tool(add).serve_stdio().await
//! # }
//! ```
//!
//! MCP runs background tasks and child processes, so this crate needs tokio.
//! The `stdio` and `http` features choose the client transports, and
//! `server` adds [`Mcp::server`]. All three are on by default.

#![deny(missing_docs)]

#[cfg(feature = "server")]
mod server;
#[cfg(feature = "server")]
pub use server::McpServer;

use freyja::{Context, Tool, ToolDefinition, ToolError, ToolFuture};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock, ResourceContents};
use rmcp::service::{RoleClient, RunningService};
use serde_json::{Map, Value};
use std::fmt;
use std::sync::Arc;

pub use rmcp;

/// A live connection to one MCP server.
///
/// Clones share the connection. It closes, and a spawned server's process
/// ends, once the last clone and the last tool from [`Mcp::tools`] are
/// dropped.
#[derive(Clone)]
pub struct Mcp {
    service: Arc<RunningService<RoleClient, ()>>,
    server: Arc<str>,
    prefix: Option<String>,
}

impl Mcp {
    /// Starts `program` with `args` and connects to it over its standard
    /// input and output.
    ///
    /// The server's standard error goes to this process's.
    #[cfg(feature = "stdio")]
    pub async fn spawn<I, S>(program: &str, args: I) -> Result<Self, McpError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        let mut command = tokio::process::Command::new(program);
        command.args(args);
        let transport = rmcp::transport::TokioChildProcess::new(command)
            .map_err(|error| McpError::new(program, "could not start the server", error))?;
        Self::with_transport(program, transport).await
    }

    /// Connects to the server at `url` over Streamable HTTP.
    ///
    /// Await the returned value, after [`Connect::bearer`] if the server
    /// wants a token.
    #[cfg(feature = "http")]
    pub fn connect(url: impl Into<String>) -> Connect {
        Connect {
            url: url.into(),
            bearer: None,
        }
    }

    /// Connects over any rmcp client transport, such as an in-memory pipe in
    /// a test. `server` names it in errors.
    pub async fn with_transport<T, E, A>(server: &str, transport: T) -> Result<Self, McpError>
    where
        T: rmcp::transport::IntoTransport<RoleClient, E, A>,
        E: std::error::Error + Send + Sync + 'static,
    {
        let service = ()
            .serve(transport)
            .await
            .map_err(|error| McpError::new(server, "the opening handshake failed", error))?;
        Ok(Self {
            service: Arc::new(service),
            server: server.into(),
            prefix: None,
        })
    }

    /// The same connection, naming its tools `prefix_tool`, so two servers
    /// with a tool of the same name can serve one agent.
    pub fn prefix(&self, prefix: impl Into<String>) -> Self {
        Self {
            prefix: Some(prefix.into()),
            ..self.clone()
        }
    }

    /// Every tool the server offers, as freyja tools.
    ///
    /// A tool name may hold only letters, digits, `_` and `-`, at most 64 of
    /// them, on every provider. Other characters become `_`, and a name that
    /// is still too long, or that two tools end up sharing, is an error
    /// naming the tool.
    pub async fn tools(&self) -> Result<Vec<Arc<dyn Tool>>, McpError> {
        let listed = self
            .service
            .list_all_tools()
            .await
            .map_err(|error| McpError::new(&self.server, "could not list the tools", error))?;
        let mut tools: Vec<Arc<dyn Tool>> = Vec::with_capacity(listed.len());
        let mut names = std::collections::HashSet::new();
        for remote in listed {
            let full = match &self.prefix {
                Some(prefix) => format!("{prefix}_{}", remote.name),
                None => remote.name.to_string(),
            };
            let name = sanitize(&full);
            if name.is_empty() || name.len() > 64 {
                return Err(McpError::message(
                    &self.server,
                    format!("the tool name {full:?} is empty or longer than 64 characters"),
                ));
            }
            if !names.insert(name.clone()) {
                return Err(McpError::message(
                    &self.server,
                    format!("two tools would both be named {name:?}"),
                ));
            }
            let definition =
                ToolDefinition::new(&name, remote.description.as_deref().unwrap_or_default())
                    .parameters(Value::Object(remote.input_schema.as_ref().clone()));
            tools.push(Arc::new(McpTool {
                mcp: self.clone(),
                remote: remote.name.to_string(),
                name,
                definition,
            }));
        }
        Ok(tools)
    }
}

impl fmt::Debug for Mcp {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Mcp")
            .field("server", &self.server)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

/// A connection to a Streamable HTTP server, waiting to be awaited. Made by
/// [`Mcp::connect`].
#[cfg(feature = "http")]
#[derive(Debug)]
#[must_use = "a connection does nothing until it is awaited"]
pub struct Connect {
    url: String,
    bearer: Option<String>,
}

#[cfg(feature = "http")]
impl Connect {
    /// Sends `token` as `Authorization: Bearer <token>` on every request.
    pub fn bearer(mut self, token: impl Into<String>) -> Self {
        self.bearer = Some(token.into());
        self
    }
}

#[cfg(feature = "http")]
impl std::future::IntoFuture for Connect {
    type Output = Result<Mcp, McpError>;
    type IntoFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Self::Output> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        use rmcp::transport::StreamableHttpClientTransport;
        use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;

        Box::pin(async move {
            let mut config = StreamableHttpClientTransportConfig::with_uri(self.url.as_str());
            if let Some(token) = self.bearer {
                config = config.auth_header(token);
            }
            let transport = StreamableHttpClientTransport::from_config(config);
            Mcp::with_transport(&self.url, transport).await
        })
    }
}

/// One tool of an MCP server. Made by [`Mcp::tools`].
struct McpTool {
    mcp: Mcp,
    /// The name the server knows it by.
    remote: String,
    /// The name the model sees, prefixed and cleaned.
    name: String,
    definition: ToolDefinition,
}

impl Tool for McpTool {
    fn name(&self) -> &str {
        &self.name
    }

    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn call<'a>(&'a self, arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments: Map<String, Value> = if arguments.trim().is_empty() {
                Map::new()
            } else {
                serde_json::from_str(arguments).map_err(ToolError::Arguments)?
            };
            let request = CallToolRequestParams::new(self.remote.clone()).with_arguments(arguments);
            let result = self.mcp.service.call_tool(request).await.map_err(|error| {
                ToolError::Execution(format!("mcp server {} failed: {error}", self.mcp.server))
            })?;
            let text = output(&result);
            if result.is_error == Some(true) {
                Err(ToolError::Execution(text))
            } else {
                Ok(text)
            }
        })
    }
}

/// A tool result as the text the model reads. Text parts are joined, and
/// structured content stands in when there is no text. Other parts become a
/// short note, since a tool's output is text.
fn output(result: &CallToolResult) -> String {
    let parts: Vec<String> = result.content.iter().map(part).collect();
    if parts.is_empty() {
        return match &result.structured_content {
            Some(value) => value.to_string(),
            None => String::new(),
        };
    }
    parts.join("\n")
}

fn part(block: &ContentBlock) -> String {
    match block {
        ContentBlock::Text(text) => text.text.clone(),
        ContentBlock::Resource(resource) => match &resource.resource {
            ResourceContents::TextResourceContents { text, .. } => text.clone(),
            ResourceContents::BlobResourceContents { uri, .. } => format!("[resource: {uri}]"),
            _ => "[resource]".to_string(),
        },
        ContentBlock::Image(image) => format!("[image: {}]", image.mime_type),
        ContentBlock::Audio(audio) => format!("[audio: {}]", audio.mime_type),
        ContentBlock::ResourceLink(link) => format!("[resource link: {}]", link.uri),
        _ => "[content this client does not read]".to_string(),
    }
}

/// `name` with every character a provider refuses in a tool name made `_`.
fn sanitize(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// What connecting to a server or listing its tools failed with.
#[derive(Debug)]
pub struct McpError {
    server: Arc<str>,
    message: String,
    source: Option<Box<dyn std::error::Error + Send + Sync>>,
}

impl McpError {
    fn new(
        server: &str,
        message: &str,
        source: impl std::error::Error + Send + Sync + 'static,
    ) -> Self {
        Self {
            server: server.into(),
            message: message.to_string(),
            source: Some(Box::new(source)),
        }
    }

    fn message(server: &str, message: String) -> Self {
        Self {
            server: server.into(),
            message,
            source: None,
        }
    }

    /// The server, as the program or URL it was reached by.
    pub fn server(&self) -> &str {
        &self.server
    }
}

impl fmt::Display for McpError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "mcp server {}: {}", self.server, self.message)?;
        if let Some(source) = &self.source {
            write!(formatter, ": {source}")?;
        }
        Ok(())
    }
}

impl std::error::Error for McpError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.source
            .as_deref()
            .map(|source| source as &(dyn std::error::Error + 'static))
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize;

    #[test]
    fn sanitize_keeps_what_providers_accept() {
        assert_eq!(sanitize("read_file-2"), "read_file-2");
        assert_eq!(sanitize("fs.read file/x"), "fs_read_file_x");
    }
}
