//! An MCP server's tools, served in this process over an in-memory pipe, as
//! freyja tools: listing, calling, failures, names, and an agent using them.

use freyja::testing::ScriptedModel;
use freyja::{Agent, Context, InputContent, ToolError};
use freyja_mcp::Mcp;
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{CallToolResult, ContentBlock, ServerCapabilities, ServerConfig};
use rmcp::{ErrorData, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use serde_json::json;
use std::sync::Arc;

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
struct AddRequest {
    a: i64,
    b: i64,
}

#[derive(Clone)]
struct TestServer {
    tool_router: ToolRouter<Self>,
}

#[tool_router]
impl TestServer {
    fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
        }
    }

    #[tool(description = "adds two numbers")]
    fn add(&self, Parameters(AddRequest { a, b }): Parameters<AddRequest>) -> String {
        (a + b).to_string()
    }

    #[tool(description = "always fails")]
    fn broken(&self) -> Result<CallToolResult, ErrorData> {
        Ok(CallToolResult::error(vec![ContentBlock::text(
            "the disk is full",
        )]))
    }

    #[tool(name = "fs.read", description = "a name with a dot")]
    fn read(&self) -> String {
        "file contents".to_string()
    }

    #[tool(description = "returns an image and some text")]
    fn picture(&self) -> Result<CallToolResult, ErrorData> {
        Ok(CallToolResult::success(vec![
            ContentBlock::text("a cat"),
            ContentBlock::image("aGk=", "image/png"),
        ]))
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for TestServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}

/// A connection to a new test server.
async fn connect() -> Mcp {
    let (client, server) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move {
        let running = TestServer::new().serve(server).await.unwrap();
        let _ = running.waiting().await;
    });
    Mcp::with_transport("test", client).await.unwrap()
}

fn find(tools: &[Arc<dyn freyja::Tool>], name: &str) -> Arc<dyn freyja::Tool> {
    tools
        .iter()
        .find(|tool| tool.name() == name)
        .unwrap_or_else(|| panic!("no tool named {name}"))
        .clone()
}

#[tokio::test]
async fn lists_every_tool_with_its_schema() {
    let tools = connect().await.tools().await.unwrap();
    let mut names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    names.sort();
    assert_eq!(names, ["add", "broken", "fs_read", "picture"]);

    let add = find(&tools, "add").definition();
    assert_eq!(add.description.as_deref(), Some("adds two numbers"));
    assert_eq!(add.parameters["properties"]["a"]["type"], "integer");
}

#[tokio::test]
async fn a_call_reaches_the_server_and_returns_its_text() {
    let tools = connect().await.tools().await.unwrap();
    let cx = Context::new();
    let add = find(&tools, "add");
    assert_eq!(add.call(r#"{"a":20,"b":22}"#, &cx).await.unwrap(), "42");
    // The model's name was cleaned, and the server still gets its own.
    let read = find(&tools, "fs_read");
    assert_eq!(read.call("{}", &cx).await.unwrap(), "file contents");
}

#[tokio::test]
async fn a_failed_call_is_text_the_model_reads() {
    let tools = connect().await.tools().await.unwrap();
    let cx = Context::new();
    match find(&tools, "broken").call("", &cx).await {
        Err(ToolError::Execution(text)) => assert_eq!(text, "the disk is full"),
        other => panic!("expected an execution error, got {other:?}"),
    }
    match find(&tools, "add").call("not json", &cx).await {
        Err(ToolError::Arguments(_)) => {}
        other => panic!("expected an arguments error, got {other:?}"),
    }
}

#[tokio::test]
async fn non_text_content_becomes_a_note() {
    let tools = connect().await.tools().await.unwrap();
    let output = find(&tools, "picture")
        .call("{}", &Context::new())
        .await
        .unwrap();
    assert_eq!(output, "a cat\n[image: image/png]");
}

#[tokio::test]
async fn a_prefix_names_the_tools_and_still_calls_them() {
    let tools = connect().await.prefix("calc").tools().await.unwrap();
    let mut names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    names.sort();
    assert_eq!(
        names,
        ["calc_add", "calc_broken", "calc_fs_read", "calc_picture"]
    );
    let output = find(&tools, "calc_add")
        .call(r#"{"a":1,"b":2}"#, &Context::new())
        .await
        .unwrap();
    assert_eq!(output, "3");
}

#[tokio::test]
async fn a_name_too_long_for_providers_is_refused() {
    let long = "p".repeat(60);
    let error = connect().await.prefix(long).tools().await.err().unwrap();
    assert!(
        error.to_string().contains("longer than 64 characters"),
        "{error}"
    );
    assert_eq!(error.server(), "test");
}

#[tokio::test]
async fn an_agent_calls_an_mcp_tool() {
    let tools = connect().await.tools().await.unwrap();
    let model = ScriptedModel::new()
        .tool_call("add", json!({"a": 2, "b": 3}))
        .text("5");
    let model = Arc::new(model);
    let run = Agent::new(model.clone())
        .tools(tools)
        .ask("hi")
        .await
        .unwrap();

    assert_eq!(run.answer, "5");
    let second = &model.requests()[1];
    let result = second.messages.last().unwrap();
    match &result.content[0] {
        InputContent::ToolResult { output, .. } => assert_eq!(output, "5"),
        other => panic!("expected a tool result, got {other:?}"),
    }
}

#[tokio::test]
async fn a_call_after_the_server_is_gone_is_an_error_not_a_hang() {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let serving = tokio::spawn(async move {
        let running = TestServer::new().serve(server).await.unwrap();
        let _ = running.waiting().await;
    });
    let tools = Mcp::with_transport("test", client)
        .await
        .unwrap()
        .tools()
        .await
        .unwrap();
    serving.abort();
    let _ = serving.await;

    let add = find(&tools, "add");
    let cx = Context::new();
    let call = add.call(r#"{"a":1,"b":1}"#, &cx);
    match tokio::time::timeout(std::time::Duration::from_secs(5), call).await {
        Ok(Err(ToolError::Execution(text))) => {
            assert!(text.starts_with("mcp server test failed"), "{text}")
        }
        other => panic!("expected a prompt execution error, got {other:?}"),
    }
}
