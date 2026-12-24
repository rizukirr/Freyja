//! `#[tool]` functions share one type, so an array of them is a tool list.

use freyja::{Agent, Client, Context, Dialect, Tool, tool};
use std::sync::Arc;

/// Reads a file
#[tool]
fn read(path: String) -> String {
    format!("read {path}")
}

/// Writes a file
#[tool]
async fn write(_cx: &Context, path: String, text: String) -> Result<String, String> {
    Ok(format!("wrote {text} to {path}"))
}

/// Runs a command
#[tool]
fn execute(command: String) -> String {
    format!("ran {command}")
}

#[tokio::test]
async fn an_array_of_tool_functions_is_a_tool_list() {
    let erased: Vec<Arc<dyn Tool>> = vec![Arc::new(read)];
    let _agent = Agent::new(Client::new(Dialect::OpenAIChat, "http://localhost"))
        .tools([read, write, execute])
        .tools(erased)
        .tool(read);

    let cx = Context::new();
    let mut outputs = Vec::new();
    for tool in [read, write, execute] {
        let arguments = r#"{"path":"a","text":"b","command":"c"}"#;
        outputs.push(tool.call(arguments, &cx).await.unwrap());
    }
    assert_eq!(outputs, ["read a", "wrote b to a", "ran c"]);
}
