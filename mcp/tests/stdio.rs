//! A real MCP server, MCP's own `server-everything`, started over stdio with
//! npx. It downloads from npm, so it runs only with `FREYJA_MCP_NPX=1`.

#![cfg(feature = "stdio")]

use freyja::Context;
use freyja_mcp::Mcp;

#[tokio::test]
async fn a_spawned_reference_server_answers() {
    if std::env::var("FREYJA_MCP_NPX").as_deref() != Ok("1") {
        eprintln!("FREYJA_MCP_NPX is not 1, skipping the npx server");
        return;
    }
    let mcp = Mcp::spawn("npx", ["-y", "@modelcontextprotocol/server-everything"])
        .await
        .unwrap();
    let tools = mcp.tools().await.unwrap();
    let echo = tools
        .iter()
        .find(|tool| tool.name() == "echo")
        .expect("server-everything has an echo tool");
    let output = echo
        .call(r#"{"message":"hi"}"#, &Context::new())
        .await
        .unwrap();
    assert!(output.contains("hi"), "{output}");
    eprintln!("{} tools, echo said {output:?}", tools.len());
}
