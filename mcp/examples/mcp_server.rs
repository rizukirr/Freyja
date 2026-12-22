//! freyja tools served as an MCP server over stdio. Any MCP client can run
//! it, for example Claude Code:
//!
//! ```text
//! cargo build --example mcp_server -p freyja-mcp
//! claude mcp add calculator ./target/debug/examples/mcp_server
//! ```

use freyja::tool;
use freyja_mcp::{Mcp, McpError};

#[tool(description = "Adds two numbers")]
fn add(a: i64, b: i64) -> i64 {
    a + b
}

#[tool(description = "Multiplies two numbers")]
fn multiply(a: i64, b: i64) -> i64 {
    a * b
}

#[tokio::main]
async fn main() -> Result<(), McpError> {
    Mcp::server("calculator", "0.1.0")
        .tool(add)
        .tool(multiply)
        .serve_stdio()
        .await
}
