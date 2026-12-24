//! freyja tools served by `Mcp::server` over an in-memory pipe, reached by a
//! freyja MCP client: listing, calling, failures, a missing tool, context.

use freyja::{Context, Tool, tool};
use freyja_mcp::{Mcp, McpServer};
use std::sync::Arc;

/// Adds two numbers
#[tool]
fn add(a: i64, b: i64) -> i64 {
    a + b
}

/// Always fails
#[tool]
fn broken() -> Result<String, String> {
    Err("the disk is full".to_string())
}

struct User(&'static str);

/// Says who is asking
#[tool]
fn whoami(cx: &Context) -> Result<String, String> {
    cx.get::<User>()
        .map(|user| user.0.to_string())
        .ok_or_else(|| "nobody".to_string())
}

/// Serves `server` on one end of a pipe and returns a client on the other.
async fn connect(server: McpServer) -> Mcp {
    let (client, served) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move { server.serve(served).await });
    Mcp::with_transport("test", client).await.unwrap()
}

async fn tool_named(mcp: &Mcp, name: &str) -> Arc<dyn Tool> {
    let tools = mcp.tools().await.unwrap();
    tools.into_iter().find(|tool| tool.name() == name).unwrap()
}

#[tokio::test]
async fn a_served_tool_is_listed_with_its_schema_and_answers() {
    let mcp = connect(Mcp::server("calc", "0.1.0").tool(add)).await;

    let served = tool_named(&mcp, "add").await;
    let definition = served.definition();
    assert_eq!(definition.description.as_deref(), Some("Adds two numbers"));
    assert!(
        definition.parameters["properties"]["a"].is_object(),
        "{}",
        definition.parameters
    );

    let answer = served
        .call(r#"{"a":2,"b":3}"#, &Context::new())
        .await
        .unwrap();
    assert_eq!(answer, "5");
}

#[tokio::test]
async fn a_tool_error_reaches_the_client_as_its_message() {
    let mcp = connect(Mcp::server("calc", "0.1.0").tool(broken)).await;

    let error = tool_named(&mcp, "broken")
        .await
        .call("{}", &Context::new())
        .await
        .unwrap_err();
    assert!(error.to_string().contains("the disk is full"), "{error}");
}

#[tokio::test]
async fn bad_arguments_are_an_error_result_not_a_hang() {
    let mcp = connect(Mcp::server("calc", "0.1.0").tool(add)).await;

    let error = tool_named(&mcp, "add")
        .await
        .call(r#"{"a":"two"}"#, &Context::new())
        .await;
    assert!(error.is_err());
}

#[tokio::test]
async fn the_servers_context_reaches_its_tools() {
    let mut cx = Context::new();
    cx.insert(User("ada"));
    let mcp = connect(Mcp::server("who", "0.1.0").tool(whoami).context(cx)).await;

    let answer = tool_named(&mcp, "whoami")
        .await
        .call("{}", &Context::new())
        .await
        .unwrap();
    assert_eq!(answer, "ada");
}

#[tokio::test]
async fn a_later_tool_replaces_one_of_the_same_name() {
    let tools: Vec<Arc<dyn Tool>> = vec![Arc::new(add), Arc::new(broken)];
    let mcp = connect(Mcp::server("calc", "0.1.0").tools(tools).tool(add)).await;

    let names: Vec<String> = mcp
        .tools()
        .await
        .unwrap()
        .iter()
        .map(|t| t.name().to_string())
        .collect();
    assert_eq!(
        names.iter().filter(|name| *name == "add").count(),
        1,
        "{names:?}"
    );
    assert!(names.contains(&"broken".to_string()));
}

#[tokio::test]
async fn an_array_of_tool_functions_is_served() {
    let mcp = connect(Mcp::server("calc", "0.1.0").tools([add, broken, whoami])).await;

    let tools = mcp.tools().await.unwrap();
    let mut names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    names.sort_unstable();
    assert_eq!(names, ["add", "broken", "whoami"]);
}

#[tokio::test]
async fn a_tool_the_server_lacks_is_an_error_not_a_hang() {
    use rmcp::ServiceExt;
    use rmcp::model::CallToolRequestParams;

    let (client, served) = tokio::io::duplex(64 * 1024);
    tokio::spawn(async move { Mcp::server("calc", "0.1.0").tool(add).serve(served).await });
    let service = ().serve(client).await.unwrap();

    let result = service
        .call_tool(CallToolRequestParams::new("missing"))
        .await;
    assert!(result.is_err());
}
