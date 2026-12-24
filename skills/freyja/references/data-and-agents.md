# Retrieval, storage, MCP and several agents

## Retrieval (RAG)

`Index` embeds texts and searches them. `into_tool` gives the search to an agent. Split long documents into paragraphs first, for example with the `text-splitter` crate, because Freyja has no splitter.

```rust,no_run
use freyja::{Agent, Client, Preset, Error, Index};

async fn docs_agent() -> Result<Agent, Error> {
    // Anthropic has no embeddings, so embed with OpenAI or Gemini.
    let embedder = Client::from_preset(Preset::OpenAI);
    let index = Index::new(embedder, "text-embedding-3-small");
    index
        .add([
            "Refunds go back to the original payment method within 5 business days.",
            "Standard shipping takes 3 to 5 business days.",
        ])
        .await?;

    Ok(Agent::new(Client::from_preset(Preset::Anthropic))
        .system("Answer only from the help articles. Search them before answering.")
        // 3 results for each search. `hybrid` matches words as well as meaning.
        .tool(index.into_tool("search_help", "Searches the help articles", 3).hybrid()))
}
```

To keep one user's documents apart from another's, add texts with metadata and put `.filter(json!({"user": id}))` on the tool. The model cannot see or change the filter. It can see the metadata, so keep secrets out of it.

## SQL storage

`freyja-sqlx` has `SqliteStorage`, `PostgresStorage` and `MySqlStorage` for conversations, and `SqliteVectorStore` and `PgVectorStore` for an index. `migrate` is safe to run on every start.

```rust,no_run
use freyja::{Agent, Client, Index};
use freyja_sqlx::{SqliteStorage, SqliteVectorStore};

async fn persistent(agent: Agent, embedder: Client) -> Result<(), Box<dyn std::error::Error>> {
    let pool = sqlx::SqlitePool::connect("sqlite://app.db?mode=rwc").await?;
    SqliteStorage::migrate(&pool).await?;
    SqliteVectorStore::migrate(&pool).await?;

    // One storage is one conversation, named by its id.
    let mut chat = agent.conversation(SqliteStorage::new(pool.clone(), "chat-42"));
    println!("{}", chat.send("Hi").await?.answer);

    // Search an index with the same embedding model that filled it.
    let store = SqliteVectorStore::new(pool, "help-pages");
    let index = Index::with_store(embedder, "text-embedding-3-small", store);
    if index.is_empty().await? {
        index.add(["Support is open 9 to 5 on weekdays."]).await?;
    }
    Ok(())
}
```

## MCP servers

```rust,no_run
use freyja::{Agent, Client};
use freyja_mcp::Mcp;

async fn with_mcp(client: Client) -> Result<Agent, Box<dyn std::error::Error>> {
    let files = Mcp::spawn("npx", ["-y", "@modelcontextprotocol/server-filesystem", "/srv/docs"])
        .await?;
    let crm = Mcp::connect("https://mcp.example.com/mcp")
        .bearer(std::env::var("CRM_TOKEN")?)
        .await?;

    Ok(Agent::new(client)
        // A prefix keeps two servers' tools from sharing a name.
        .tools(files.prefix("files").tools().await?)
        .tools(crm.prefix("crm").tools().await?))
}
```

Guards, budgets and `Cancel` work on MCP tools too. Put a guard on the ones that write or delete.

### Serving tools as an MCP server

`Mcp::server` serves freyja tools to any MCP client, such as Claude Code, over stdio. The same `#[tool]` functions work in an agent and in the server.

```rust,no_run
use freyja::tool;
use freyja_mcp::{Mcp, McpError};

/// Adds two numbers
#[tool]
fn add(a: i64, b: i64) -> i64 {
    a + b
}

#[tokio::main]
async fn main() -> Result<(), McpError> {
    Mcp::server("calculator", "0.1.0").tool(add).serve_stdio().await
}
```

`.tools(...)` takes an array of `#[tool]` functions, as in `.tools([add, search])`, or `Arc<dyn Tool>` values, and `.context(cx)` gives every call the same `Context` an agent would. A tool's `Err` reaches the client as an error result its model can read. Nothing may print to stdout in a stdio server, because stdout carries the protocol. Log to stderr.

## Several agents

Start with one agent. Add more only when one prompt or one set of tools no longer fits the job.

Use `into_tool` when one agent stays in charge and needs a result back. Use a `Team` when the user should end up talking to another specialist.

```rust,no_run
use freyja::{Agent, Client, Error, InMemoryStorage, Team};

async fn helper(client: Client) -> Result<String, Error> {
    let research = Agent::new(client.clone())
        .system("You research one question and report what you found.")
        .into_tool("research", "Researches a question and returns the findings");
    let run = Agent::new(client).tool(research).ask("Compare SQLite and Postgres").await?;
    Ok(run.answer)
}

async fn team(client: Client) -> Result<(), Error> {
    let desk = Agent::new(client.clone()).system("You greet people and route them.");
    let billing = Agent::new(client).system("You handle invoices and refunds.");

    // The descriptions are what the other members read when they hand over.
    let team = Team::new()
        .agent("desk", "Greets people and answers general questions", desk)
        .agent("billing", "Handles invoices, charges and refunds", billing);

    let mut chat = team.conversation("desk", InMemoryStorage::new());
    let run = chat.send("I was charged twice").await?;
    println!("{}: {}", run.agent.unwrap_or_default(), run.answer);
    Ok(())
}
```

A guard on the outer agent does not see the inner agent's tools. Put one on the inner agent as well. Steps in a fixed order need no framework: call one agent, then pass its answer to the next in plain async Rust.

More: https://rizukirr.github.io/freyja-web/docs/guides/retrieval/, https://rizukirr.github.io/freyja-web/docs/guides/mcp/ and https://rizukirr.github.io/freyja-web/docs/guides/multi-agent/
