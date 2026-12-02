//! Texts and their vectors, searched by meaning.

use super::{Embedder, IndexTool};
use crate::{EmbedRequest, Embeddings, Error, Usage, cosine_similarity};
use std::fmt;
use std::sync::{Arc, RwLock};

/// One text an [`Index`] found, and how close it is to the query, from `-1.0`
/// to `1.0`.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Hit {
    /// The text as it was added.
    pub text: String,
    /// The cosine similarity to the query.
    pub score: f32,
}

impl Hit {
    /// A found text and its score, for a search of your own, such as one
    /// over a vector database.
    pub fn new(text: impl Into<String>, score: f32) -> Self {
        Self {
            text: text.into(),
            score,
        }
    }
}

/// Texts and their vectors, searched by meaning.
///
/// [`Index::add`] embeds texts with one model and keeps them, and
/// [`Index::search`] embeds a query with the same model and returns the
/// closest texts. [`Index::into_tool`] hands the search to an agent.
///
/// It lives in memory and compares the query with every text, which is quick
/// for thousands of texts and slow for millions. To keep vectors across
/// restarts, save each text with its vector and load them back with
/// [`Index::insert`], which embeds nothing.
///
/// Clones share the same texts, so texts added after [`Index::into_tool`]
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
    entries: Arc<RwLock<Entries>>,
}

/// Each kept text with its vector.
type Entries = Vec<(String, Vec<f32>)>;

/// How many texts go in one embedding request. Gemini takes at most 100.
const BATCH: usize = 100;

impl Index {
    /// An empty index that embeds with `model` on `embedder`.
    pub fn new(embedder: impl Embedder + 'static, model: impl Into<String>) -> Self {
        Self {
            embedder: Arc::new(embedder),
            model: model.into(),
            dimensions: None,
            entries: Arc::default(),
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
    /// Texts are sent 100 to a request. On an error, the texts of the
    /// requests that succeeded are kept.
    pub async fn add<I>(&self, texts: I) -> Result<Option<Usage>, Error>
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        let texts: Vec<String> = texts.into_iter().map(Into::into).collect();
        let mut usage: Option<Usage> = None;
        for chunk in texts.chunks(BATCH) {
            let embeddings = self.embed(chunk.to_vec()).await?;
            if let Some(more) = embeddings.usage {
                let total = usage.get_or_insert(Usage::new(0, 0));
                total.input_tokens += more.input_tokens;
                total.total_tokens += more.total_tokens;
            }
            self.write()
                .extend(chunk.iter().cloned().zip(embeddings.vectors));
        }
        Ok(usage)
    }

    /// Keeps `text` with a vector made earlier, without embedding anything.
    pub fn insert(&self, text: impl Into<String>, vector: Vec<f32>) {
        self.write().push((text.into(), vector));
    }

    /// The `k` texts closest in meaning to `query`, closest first.
    pub async fn search(&self, query: &str, k: usize) -> Result<Vec<Hit>, Error> {
        Ok(self.search_metered(query, k).await?.0)
    }

    /// The `k` texts closest to `vector`, closest first, for a query embedded
    /// elsewhere with the same model.
    pub fn search_vector(&self, vector: &[f32], k: usize) -> Vec<Hit> {
        let entries = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut hits: Vec<Hit> = entries
            .iter()
            .map(|(text, stored)| Hit {
                text: text.clone(),
                score: cosine_similarity(vector, stored),
            })
            .collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(k);
        hits
    }

    /// How many texts it holds.
    pub fn len(&self) -> usize {
        self.entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Whether it holds no texts.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A tool that searches this index for the model, returning the `k`
    /// closest texts.
    ///
    /// The model sends a `query` and reads the texts back, numbered and
    /// closest first. The tokens spent embedding the query count in the run's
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
    ) -> Result<(Vec<Hit>, Option<Usage>), Error> {
        if self.is_empty() || k == 0 {
            return Ok((Vec::new(), None));
        }
        let embeddings = self.embed(vec![query.to_string()]).await?;
        let hits = embeddings
            .vectors
            .first()
            .map(|vector| self.search_vector(vector, k))
            .unwrap_or_default();
        Ok((hits, embeddings.usage))
    }

    async fn embed(&self, inputs: Vec<String>) -> Result<Embeddings, Error> {
        let mut request = EmbedRequest::new(self.model.clone(), inputs);
        request.dimensions = self.dimensions;
        self.embedder.embed(&request).await
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Entries> {
        self.entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl fmt::Debug for Index {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Index")
            .field("model", &self.model)
            .field("len", &self.len())
            .finish_non_exhaustive()
    }
}
