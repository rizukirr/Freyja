//! Texts and their vectors, searched by meaning.

use super::keyword::fuse;
use super::{Embedder, InMemoryVectors, IndexTool, VectorStore};
use crate::{EmbedRequest, Embeddings, Error, StorageError, Usage};
use serde_json::Value;
use std::fmt;
use std::sync::Arc;

/// A text to index, and metadata kept with it, such as where it came from.
///
/// A `String` or `&str` converts into one with no metadata, so
/// [`Index::add`] takes plain texts too.
///
/// ```
/// use freyja::Document;
/// use serde_json::json;
///
/// let chunk = Document::new("Refunds take five days.")
///     .metadata(json!({"source": "handbook.md", "page": 4}));
/// assert_eq!(chunk.metadata["source"], "handbook.md");
/// ```
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Document {
    /// The text that is embedded and searched.
    pub text: String,
    /// Kept with the text and returned with every [`Hit`] for it, never
    /// embedded. An empty object unless set.
    pub metadata: Value,
}

impl Document {
    /// `text`, with an empty object as metadata.
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            metadata: empty(),
        }
    }

    /// Sets the metadata, usually a JSON object such as
    /// `json!({"source": "handbook.md"})`.
    pub fn metadata(mut self, metadata: Value) -> Self {
        self.metadata = metadata;
        self
    }
}

impl From<String> for Document {
    fn from(text: String) -> Self {
        Self::new(text)
    }
}

impl From<&str> for Document {
    fn from(text: &str) -> Self {
        Self::new(text)
    }
}

impl From<&String> for Document {
    fn from(text: &String) -> Self {
        Self::new(text.as_str())
    }
}

/// The metadata of a text added without any.
pub(crate) fn empty() -> Value {
    Value::Object(serde_json::Map::new())
}

/// One text an [`Index`] found, and how close it is to the query, from `-1.0`
/// to `1.0`.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Hit {
    /// The text as it was added.
    pub text: String,
    /// The cosine similarity to the query.
    pub score: f32,
    /// The metadata the text was added with.
    pub metadata: Value,
}

impl Hit {
    /// A found text and its score, with no metadata, for a search of your
    /// own, such as one over a vector database.
    pub fn new(text: impl Into<String>, score: f32) -> Self {
        Self {
            text: text.into(),
            score,
            metadata: empty(),
        }
    }

    /// Sets the metadata the text was added with.
    pub fn metadata(mut self, metadata: Value) -> Self {
        self.metadata = metadata;
        self
    }
}

/// Texts and their vectors, searched by meaning.
///
/// [`Index::add`] embeds texts with one model and keeps them, and
/// [`Index::search`] embeds a query with the same model and returns the
/// closest texts. [`Index::into_tool`] hands the search to an agent.
///
/// [`Index::new`] keeps the vectors in memory, in an [`InMemoryVectors`],
/// which compares the query with every text: quick for thousands of texts,
/// slow for millions, and gone when the process ends. [`Index::with_store`]
/// keeps them in any [`VectorStore`], such as a database, so a later process
/// searches them without embedding again. A store must be searched with the
/// model that filled it.
///
/// Clones share the same store, so texts added after [`Index::into_tool`]
/// are searched by the tool too.
///
/// ```no_run
/// # async fn run() -> Result<(), freyja::Error> {
/// use freyja::{Client, EndpointPreset, Index};
///
/// let embedder = Client::from_env(EndpointPreset::OpenAi)?;
/// let index = Index::new(embedder, "text-embedding-3-small");
/// index.add(["Refunds take five days.", "We ship to the EU and the US."]).await?;
///
/// let hits = index.search("how long until I get my money back?", 1).await?;
/// println!("{}", hits[0].text);
/// # Ok(())
/// # }
/// ```
#[derive(Clone)]
pub struct Index {
    embedder: Arc<dyn Embedder>,
    model: String,
    dimensions: Option<u32>,
    store: Arc<dyn VectorStore>,
}

/// How many texts go in one embedding request. Gemini takes at most 100.
const BATCH: usize = 100;

impl Index {
    /// An empty index that embeds with `model` on `embedder` and keeps the
    /// vectors in memory.
    pub fn new(embedder: impl Embedder + 'static, model: impl Into<String>) -> Self {
        Self::with_store(embedder, model, InMemoryVectors::new())
    }

    /// An index that embeds with `model` on `embedder` and keeps the vectors
    /// in `store`, starting from whatever the store already holds.
    pub fn with_store(
        embedder: impl Embedder + 'static,
        model: impl Into<String>,
        store: impl VectorStore + 'static,
    ) -> Self {
        Self {
            embedder: Arc::new(embedder),
            model: model.into(),
            dimensions: None,
            store: Arc::new(store),
        }
    }

    /// Embeds at `dimensions` numbers per vector instead of the model's full
    /// length. Set it before adding anything, since vectors of different
    /// lengths do not compare.
    pub fn dimensions(mut self, dimensions: u32) -> Self {
        self.dimensions = Some(dimensions);
        self
    }

    /// Embeds `texts` and keeps them, and returns the tokens the embedding
    /// read when the provider reports them.
    ///
    /// Each item is a plain text or a [`Document`] carrying metadata:
    ///
    /// ```no_run
    /// # async fn run(index: freyja::Index, chunks: Vec<String>) -> Result<(), freyja::Error> {
    /// use freyja::Document;
    /// use serde_json::json;
    ///
    /// index.add(["Refunds take five days."]).await?;
    /// index
    ///     .add(chunks.into_iter().map(|text| {
    ///         Document::new(text).metadata(json!({"source": "handbook.md"}))
    ///     }))
    ///     .await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// Texts are sent 100 to a request, and each request's vectors are stored
    /// before the next is sent. On an error, the texts of the requests that
    /// succeeded are kept.
    pub async fn add<I>(&self, texts: I) -> Result<Option<Usage>, Error>
    where
        I: IntoIterator,
        I::Item: Into<Document>,
    {
        let documents: Vec<Document> = texts.into_iter().map(Into::into).collect();
        let mut usage: Option<Usage> = None;
        for chunk in documents.chunks(BATCH) {
            let texts = chunk.iter().map(|document| document.text.clone()).collect();
            let embeddings = self.embed(texts).await?;
            if let Some(more) = embeddings.usage {
                *usage.get_or_insert_default() += more;
            }
            self.store
                .insert(chunk.iter().cloned().zip(embeddings.vectors).collect())
                .await
                .map_err(store_error)?;
        }
        Ok(usage)
    }

    /// Keeps `document`, a text or a [`Document`], with a vector made
    /// earlier, without embedding anything.
    pub async fn insert(
        &self,
        document: impl Into<Document>,
        vector: Vec<f32>,
    ) -> Result<(), Error> {
        self.store
            .insert(vec![(document.into(), vector)])
            .await
            .map_err(store_error)
    }

    /// The `k` texts closest in meaning to `query`, closest first.
    pub async fn search(&self, query: &str, k: usize) -> Result<Vec<Hit>, Error> {
        Ok(self.search_metered(query, k, None).await?.0)
    }

    /// The `k` texts closest in meaning to `query`, of only those whose
    /// metadata matches `filter`, closest first. A filter matches the way
    /// [`VectorStore::delete`] describes, so `{"user": "ana"}` searches only
    /// Ana's texts. The store must support filtering: [`InMemoryVectors`]
    /// and `freyja_sqlx::PgVectorStore` do.
    pub async fn search_filtered(
        &self,
        query: &str,
        k: usize,
        filter: &Value,
    ) -> Result<Vec<Hit>, Error> {
        Ok(self.search_metered(query, k, Some(filter)).await?.0)
    }

    /// The `k` texts that best match `query` by meaning and by its words
    /// together, best first.
    ///
    /// A search by meaning misses what it has no sense of, such as an error
    /// code, a product name or an id, and a search by words misses a
    /// paraphrase. This runs both, the keyword search while the query is
    /// embedded, and merges them by reciprocal rank fusion: a text high in
    /// both comes first, and a text only one of them finds can still make
    /// the `k`. Each search looks at the best `4 * k`, and at least 20.
    ///
    /// A hit's score is its fused score, `1 / (61 + rank)` summed over the
    /// two rankings, so it ranks hits of one search and is not a cosine
    /// similarity. The store must search by keyword, as
    /// [`VectorStore::search_text`] describes: [`InMemoryVectors`] and the
    /// stores of `freyja-sqlx` do.
    ///
    /// ```
    /// # async fn run() -> Result<(), freyja::Error> {
    /// use freyja::Index;
    /// use freyja::testing::HashEmbedder;
    ///
    /// let index = Index::new(HashEmbedder, "hash");
    /// index.add(["Error E1042 means the disk is full.", "Restart the router."]).await?;
    /// let hits = index.search_hybrid("what is E1042?", 1).await?;
    /// assert!(hits[0].text.contains("E1042"));
    /// # Ok(())
    /// # }
    /// ```
    pub async fn search_hybrid(&self, query: &str, k: usize) -> Result<Vec<Hit>, Error> {
        Ok(self.search_hybrid_metered(query, k, None).await?.0)
    }

    /// [`Index::search_hybrid`] over only the texts whose metadata matches
    /// `filter`, as [`Index::search_filtered`] describes. The store must
    /// filter both searches.
    pub async fn search_hybrid_filtered(
        &self,
        query: &str,
        k: usize,
        filter: &Value,
    ) -> Result<Vec<Hit>, Error> {
        Ok(self.search_hybrid_metered(query, k, Some(filter)).await?.0)
    }

    /// The `k` texts closest to `vector`, closest first, for a query embedded
    /// elsewhere with the same model.
    pub async fn search_vector(&self, vector: &[f32], k: usize) -> Result<Vec<Hit>, Error> {
        if k == 0 {
            return Ok(Vec::new());
        }
        self.store.search(vector, k).await.map_err(store_error)
    }

    /// Deletes every text whose metadata matches `filter`, the way
    /// [`VectorStore::delete`] describes, and returns how many it deleted.
    /// The store must support deleting: [`InMemoryVectors`] and
    /// `freyja_sqlx::PgVectorStore` do.
    pub async fn delete(&self, filter: &Value) -> Result<usize, Error> {
        self.store.delete(filter).await.map_err(store_error)
    }

    /// How many texts it holds.
    pub async fn len(&self) -> Result<usize, Error> {
        self.store.len().await.map_err(store_error)
    }

    /// Whether it holds no texts.
    pub async fn is_empty(&self) -> Result<bool, Error> {
        self.store.is_empty().await.map_err(store_error)
    }

    /// A tool that searches this index for the model, returning the `k`
    /// closest texts.
    ///
    /// The model sends a `query` and reads the texts back, numbered and
    /// closest first, each followed by its metadata as indented `key: value`
    /// lines in alphabetical order, so it can cite a source. The tokens spent embedding the query count in the run's
    /// usage and are charged to a [`crate::Budget`] or a [`crate::Cost`] in the context.
    pub fn into_tool(
        self,
        name: impl Into<String>,
        description: impl Into<String>,
        k: usize,
    ) -> IndexTool {
        IndexTool::new(self, name.into(), description.into(), k)
    }

    /// The embedding model, which prices the tool's queries.
    pub(super) fn model(&self) -> &str {
        &self.model
    }

    pub(super) async fn search_metered(
        &self,
        query: &str,
        k: usize,
        filter: Option<&Value>,
    ) -> Result<(Vec<Hit>, Option<Usage>), Error> {
        if k == 0 {
            return Ok((Vec::new(), None));
        }
        let embeddings = self.embed(vec![query.to_string()]).await?;
        let hits = match (embeddings.vectors.first(), filter) {
            (Some(vector), None) => self.search_vector(vector, k).await?,
            (Some(vector), Some(filter)) => self
                .store
                .search_filtered(vector, k, filter)
                .await
                .map_err(store_error)?,
            (None, _) => Vec::new(),
        };
        Ok((hits, embeddings.usage))
    }

    pub(super) async fn search_hybrid_metered(
        &self,
        query: &str,
        k: usize,
        filter: Option<&Value>,
    ) -> Result<(Vec<Hit>, Option<Usage>), Error> {
        if k == 0 {
            return Ok((Vec::new(), None));
        }
        let depth = k.saturating_mul(4).max(20);
        // The keyword search runs while the query is embedded, so it adds
        // nothing to the time the embedding request takes.
        let (meaning, words) = futures_util::future::join(
            self.search_metered(query, depth, filter),
            self.store.search_text(query, depth, filter),
        )
        .await;
        let (meaning, usage) = meaning?;
        let words = words.map_err(store_error)?;
        Ok((fuse(meaning, words, k), usage))
    }

    async fn embed(&self, inputs: Vec<String>) -> Result<Embeddings, Error> {
        let mut request = EmbedRequest::new(self.model.clone(), inputs);
        request.dimensions = self.dimensions;
        self.embedder.embed(&request).await
    }
}

impl fmt::Debug for Index {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Index")
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// A store failure, as the error every `Index` method returns. A store has no
/// endpoint, so it is reported under `vector store`.
fn store_error(error: StorageError) -> Error {
    Error::InvalidRequest {
        endpoint: "vector store".into(),
        message: format!("vector store failed: {error}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::HashEmbedder;
    use serde_json::json;

    #[tokio::test]
    async fn delete_removes_the_matching_texts() {
        let index = Index::new(HashEmbedder, "hash");
        index
            .add([
                Document::new("the cat sat").metadata(json!({"source": "a"})),
                Document::new("stock prices fell").metadata(json!({"source": "b"})),
            ])
            .await
            .unwrap();
        assert_eq!(index.delete(&json!({"source": "a"})).await.unwrap(), 1);
        let hits = index.search("the cat sat", 5).await.unwrap();
        assert!(hits.iter().all(|hit| hit.text != "the cat sat"));
    }

    #[tokio::test]
    async fn search_filtered_searches_only_matching_texts() {
        let index = Index::new(HashEmbedder, "test");
        index
            .add([
                Document::new("refunds take five days").metadata(json!({"user": "ana"})),
                Document::new("refunds take five days").metadata(json!({"user": "bo"})),
            ])
            .await
            .unwrap();
        let hits = index
            .search_filtered("refunds", 5, &json!({"user": "bo"}))
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].metadata, json!({"user": "bo"}));
    }
}
