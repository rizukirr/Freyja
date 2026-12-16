//! Search by meaning over an in-memory index, and the tool that offers it.

use freyja::testing::ScriptedModel;
use freyja::{
    Agent, Budget, Context, Cost, EmbedFuture, EmbedRequest, Embedder, Embeddings,
    GenerateResponse, Hit, InMemoryVectors, Index, OutputContent, ResponseStatus, StopReason,
    Usage,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Puts each text on an axis per keyword, so meaning is predictable. Reads one
/// token per input.
#[derive(Default)]
struct Keywords {
    requests: AtomicUsize,
}

fn vector(text: &str) -> Vec<f32> {
    let text = text.to_lowercase();
    ["refund", "ship", "weather"]
        .iter()
        .map(|word| if text.contains(word) { 1.0 } else { 0.01 })
        .collect()
}

impl Embedder for Keywords {
    fn embed<'a>(&'a self, request: &'a EmbedRequest) -> EmbedFuture<'a> {
        self.requests.fetch_add(1, Ordering::Relaxed);
        Box::pin(async move {
            Ok(Embeddings::new(
                request.inputs.iter().map(|text| vector(text)).collect(),
                Some(Usage::new(request.inputs.len() as u64, 0)),
            ))
        })
    }
}

fn index() -> (Index, Arc<Keywords>) {
    let embedder = Arc::new(Keywords::default());
    (Index::new(embedder.clone(), "kw-1"), embedder)
}

#[tokio::test]
async fn search_returns_the_closest_texts_first() {
    let (index, _) = index();
    index
        .add([
            "Refunds take five days.",
            "We ship to the EU.",
            "Sunny weather today.",
        ])
        .await
        .unwrap();
    let hits = index.search("when is my refund coming", 2).await.unwrap();

    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].text, "Refunds take five days.");
    assert!(hits[0].score > hits[1].score);
}

#[tokio::test]
async fn add_sends_a_hundred_texts_a_request_and_sums_usage() {
    let (index, embedder) = index();
    let usage = index
        .add((0..250).map(|i| format!("text {i}")))
        .await
        .unwrap();

    assert_eq!(index.len().await.unwrap(), 250);
    assert_eq!(embedder.requests.load(Ordering::Relaxed), 3);
    assert_eq!(usage.unwrap().input_tokens, 250);
}

#[tokio::test]
async fn an_empty_index_finds_nothing() {
    let (index, embedder) = index();
    assert!(index.is_empty().await.unwrap());
    assert!(index.search("anything", 3).await.unwrap().is_empty());
    assert!(index.search("anything", 0).await.unwrap().is_empty());
    // k of 0 embeds nothing. Any other k embeds the query, because asking a
    // store whether it is empty would cost a round trip on every search.
    assert_eq!(embedder.requests.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn insert_and_search_vector_need_no_embedder_call() {
    let (index, embedder) = index();
    index
        .insert("about shipping", vec![0.0, 1.0, 0.0])
        .await
        .unwrap();
    index
        .insert("about refunds", vec![1.0, 0.0, 0.0])
        .await
        .unwrap();
    let hits = index.search_vector(&[0.9, 0.1, 0.0], 1).await.unwrap();

    assert_eq!(hits[0].text, "about refunds");
    assert_eq!(hits[0], Hit::new("about refunds", hits[0].score));
    assert_eq!(embedder.requests.load(Ordering::Relaxed), 0);
}

fn reply(content: OutputContent, status: ResponseStatus) -> GenerateResponse {
    GenerateResponse::new(status, vec![content])
}

#[tokio::test]
async fn an_agent_searches_through_the_tool_and_the_query_is_charged() {
    let (index, _) = index();
    let tool = index
        .clone()
        .into_tool("search_docs", "Searches the help docs", 1);
    // Added after the tool was made, and still found by it.
    index
        .add(["Refunds take five days.", "We ship to the EU."])
        .await
        .unwrap();

    let model = Arc::new(
        ScriptedModel::new()
            .respond(reply(
                OutputContent::ToolCall {
                    id: "1".into(),
                    name: "search_docs".into(),
                    arguments: r#"{"query":"refund time"}"#.into(),
                },
                ResponseStatus::RequiresAction,
            ))
            .respond(reply(
                OutputContent::Text("Five days.".into()),
                ResponseStatus::Completed,
            )),
    );
    let budget = Budget::tokens(1_000);
    let cost = Cost::per_million(0.0, 0.0).model("kw", 1_000_000.0, 0.0);
    let mut cx = Context::new();
    cx.insert(budget.clone());
    cx.insert(cost.clone());

    let run = Agent::new(model.clone())
        .tool(tool)
        .ask("how long do refunds take?")
        .context(&cx)
        .await
        .unwrap();

    assert_eq!(run.stop, StopReason::Answered);
    assert_eq!(run.usage.input_tokens, 1);
    assert_eq!(budget.spent(), 1);
    assert!((cost.spent() - 1.0).abs() < 1e-9);
    let second = &model.requests()[1];
    let sent = format!("{:?}", second.messages.last().unwrap());
    assert!(sent.contains("1. Refunds take five days."), "{sent}");
    assert!(!sent.contains("ship"), "{sent}");
}

#[tokio::test]
async fn the_in_memory_store_keeps_the_store_rules() {
    freyja::testing::vector_store_conformance(InMemoryVectors::new).await;
}

#[tokio::test]
async fn an_index_over_a_filled_store_searches_without_adding() {
    let store = InMemoryVectors::new();
    let first = Index::with_store(Arc::new(Keywords::default()), "kw-1", store.clone());
    first
        .add(["Refunds take five days.", "We ship to the EU."])
        .await
        .unwrap();

    // A second index over the same store, as a later process would build.
    let embedder = Arc::new(Keywords::default());
    let second = Index::with_store(embedder.clone(), "kw-1", store);
    assert_eq!(second.len().await.unwrap(), 2);
    let hits = second.search("refund please", 1).await.unwrap();
    assert_eq!(hits[0].text, "Refunds take five days.");
    assert_eq!(embedder.requests.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn the_hash_embedder_finds_the_text_sharing_the_most_words() {
    use freyja::testing::HashEmbedder;

    let index = Index::new(HashEmbedder, "hash");
    index
        .add([
            "Refunds are paid within five days",
            "We ship to every country in Europe",
            "The office is closed on public holidays",
        ])
        .await
        .unwrap();
    let hits = index
        .search("how many days until refunds are paid", 1)
        .await
        .unwrap();
    assert_eq!(hits[0].text, "Refunds are paid within five days");

    // The same text gets the same vector every time, and a request can ask
    // for another size.
    let request = EmbedRequest::new("hash", ["Hi there", "hi THERE"]).dimensions(8);
    let embeddings = HashEmbedder.embed(&request).await.unwrap();
    assert_eq!(embeddings.vectors[0].len(), 8);
    assert_eq!(embeddings.vectors[0], embeddings.vectors[1]);
}

#[tokio::test]
async fn metadata_comes_back_with_its_hit_and_reaches_the_model() {
    use freyja::Document;
    use freyja::testing::HashEmbedder;
    use serde_json::json;

    let index = Index::new(HashEmbedder, "hash");
    index
        .add(vec![
            Document::new("Refunds are paid within five days")
                .metadata(json!({"source": "handbook.md", "page": 4})),
            Document::new("We ship to every country in Europe"),
        ])
        .await
        .unwrap();
    index.add(["Plain strings still work"]).await.unwrap();

    let hits = index.search("when are refunds paid", 2).await.unwrap();
    assert_eq!(
        hits[0].metadata,
        json!({"source": "handbook.md", "page": 4})
    );
    assert_eq!(hits[1].metadata, json!({}));

    let tool = index.into_tool("search_docs", "searches the docs", 1);
    let output = freyja::Tool::call(&tool, r#"{"query":"refunds paid"}"#, &Context::new())
        .await
        .unwrap();
    assert_eq!(
        output,
        // Keys come in alphabetical order, the same from every store.
        "1. Refunds are paid within five days\n   page: 4\n   source: handbook.md"
    );
}

#[tokio::test]
async fn a_filtered_tool_searches_only_matching_texts() {
    use freyja::Document;
    use serde_json::json;

    let index = Index::new(freyja::testing::HashEmbedder, "hash");
    index
        .add([
            Document::new("Ana's refund is approved").metadata(json!({"user": "ana"})),
            Document::new("Bo's refund is approved").metadata(json!({"user": "bo"})),
        ])
        .await
        .unwrap();

    let tool = index
        .into_tool("search_notes", "searches the notes", 5)
        .filter(json!({"user": "bo"}));
    let output = freyja::Tool::call(&tool, r#"{"query":"refund"}"#, &Context::new())
        .await
        .unwrap();
    assert_eq!(output, "1. Bo's refund is approved\n   user: bo");
}

/// Embeds every query as the same vector, so a search by meaning finds the
/// texts stored nearest it whatever the query says.
struct OneQuery;

impl freyja::Embedder for OneQuery {
    fn embed<'a>(&'a self, request: &'a freyja::EmbedRequest) -> freyja::EmbedFuture<'a> {
        let vectors = request.inputs.iter().map(|_| vec![1.0, 0.0, 0.0]).collect();
        Box::pin(async move { Ok(freyja::Embeddings::new(vectors, None)) })
    }
}

async fn three_texts() -> Index {
    let index = Index::new(OneQuery, "one");
    index
        .insert("Refunds take five days.", vec![1.0, 0.0, 0.0])
        .await
        .unwrap();
    index
        .insert("We ship to Canada.", vec![0.9, 0.1, 0.0])
        .await
        .unwrap();
    index
        .insert("Error E1042 means the disk is full.", vec![0.0, 1.0, 0.0])
        .await
        .unwrap();
    index
}

#[tokio::test]
async fn a_hybrid_search_finds_an_exact_code_meaning_misses() {
    let index = three_texts().await;
    let by_meaning = index.search("what is E1042?", 1).await.unwrap();
    assert_eq!(by_meaning[0].text, "Refunds take five days.");

    let hits = index.search_hybrid("what is E1042?", 1).await.unwrap();
    assert_eq!(hits[0].text, "Error E1042 means the disk is full.");
    // Third by meaning and first by words.
    assert!((hits[0].score - (1.0 / 63.0 + 1.0 / 61.0)).abs() < 1e-6);
}

#[tokio::test]
async fn a_hybrid_search_with_no_matching_word_ranks_by_meaning() {
    let index = three_texts().await;
    let hits = index
        .search_hybrid("how long until money returns", 3)
        .await
        .unwrap();
    let texts: Vec<&str> = hits.iter().map(|hit| hit.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "Refunds take five days.",
            "We ship to Canada.",
            "Error E1042 means the disk is full."
        ]
    );
}

#[tokio::test]
async fn a_hybrid_search_filters_both_rankings() {
    let index = Index::new(OneQuery, "one");
    index
        .insert(
            freyja::Document::new("Error E1042 on Ana's disk")
                .metadata(serde_json::json!({"user": "ana"})),
            vec![0.0, 1.0, 0.0],
        )
        .await
        .unwrap();
    index
        .insert(
            freyja::Document::new("Bo's refund").metadata(serde_json::json!({"user": "bo"})),
            vec![1.0, 0.0, 0.0],
        )
        .await
        .unwrap();
    let hits = index
        .search_hybrid_filtered("E1042", 5, &serde_json::json!({"user": "ana"}))
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].text, "Error E1042 on Ana's disk");
}

#[tokio::test]
async fn a_hybrid_tool_finds_the_code() {
    use freyja::Tool;
    let tool = three_texts()
        .await
        .into_tool("search", "Searches", 1)
        .hybrid();
    let found = tool
        .call(r#"{"query":"E1042"}"#, &Context::new())
        .await
        .unwrap();
    assert!(found.contains("E1042"), "{found}");
    let plain = three_texts().await.into_tool("search", "Searches", 1);
    let found = plain
        .call(r#"{"query":"E1042"}"#, &Context::new())
        .await
        .unwrap();
    assert!(!found.contains("E1042"), "{found}");
}
