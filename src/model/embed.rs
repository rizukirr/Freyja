//! Requests and responses for turning text into vectors.

use super::Usage;

/// Texts to embed, and the model that embeds them.
///
/// Each input comes back as one vector, in the same order. Texts with similar
/// meanings get vectors that point the same way, which is what search by
/// meaning, deduplication and retrieval measure.
///
/// ```
/// use freyja::EmbedRequest;
///
/// let request = EmbedRequest::new("text-embedding-3-small", ["reset my password", "forgot my login"])
///     .dimensions(256);
/// assert_eq!(request.inputs.len(), 2);
/// ```
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct EmbedRequest {
    /// The embedding model, such as `text-embedding-3-small` or
    /// `gemini-embedding-001`. A chat endpoint's default model is never used
    /// here, because it cannot embed.
    pub model: String,
    /// The texts, one vector each.
    pub inputs: Vec<String>,
    /// A shorter vector length, for models that can truncate their output.
    pub dimensions: Option<u32>,
}

impl EmbedRequest {
    /// Embeds `inputs` with `model`, at the model's full length.
    pub fn new<I>(model: impl Into<String>, inputs: I) -> Self
    where
        I: IntoIterator,
        I::Item: Into<String>,
    {
        Self {
            model: model.into(),
            inputs: inputs.into_iter().map(Into::into).collect(),
            dimensions: None,
        }
    }

    /// Asks for vectors of `dimensions` numbers instead of the model's full
    /// length. Shorter vectors cost less to store and compare.
    pub fn dimensions(mut self, dimensions: u32) -> Self {
        self.dimensions = Some(dimensions);
        self
    }
}

/// The vectors for an [`EmbedRequest`], one per input, in input order.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Embeddings {
    /// One vector per input.
    pub vectors: Vec<Vec<f32>>,
    /// Tokens read, when the provider reports them. Embeddings write nothing,
    /// so `output_tokens` is zero.
    pub usage: Option<Usage>,
}

impl Embeddings {
    /// Vectors and the tokens read to make them, for an
    /// [`crate::Embedder`] of your own.
    pub fn new(vectors: Vec<Vec<f32>>, usage: Option<Usage>) -> Self {
        Self { vectors, usage }
    }
}

/// How alike two vectors are, from `-1.0` for opposite to `1.0` for the same
/// direction.
///
/// Zero when either vector is all zeros or their lengths differ, since there
/// is no direction to compare.
///
/// ```
/// use freyja::cosine_similarity;
///
/// assert!((cosine_similarity(&[1.0, 0.0], &[2.0, 0.0]) - 1.0).abs() < 1e-6);
/// assert!(cosine_similarity(&[1.0, 0.0], &[0.0, 1.0]).abs() < 1e-6);
/// ```
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }
    // Eight independent sums per total, so the compiler can keep them in
    // vector registers. One running sum is a chain of dependent additions it
    // must not reorder, and runs a lane at a time.
    const LANES: usize = 8;
    let (mut dot, mut norm_a, mut norm_b) = ([0.0f32; LANES], [0.0f32; LANES], [0.0f32; LANES]);
    let (chunks_a, rest_a) = a.as_chunks::<LANES>();
    let (chunks_b, rest_b) = b.as_chunks::<LANES>();
    for (x, y) in chunks_a.iter().zip(chunks_b) {
        for lane in 0..LANES {
            dot[lane] += x[lane] * y[lane];
            norm_a[lane] += x[lane] * x[lane];
            norm_b[lane] += y[lane] * y[lane];
        }
    }
    let (mut dot, mut norm_a, mut norm_b) = (
        dot.iter().sum::<f32>(),
        norm_a.iter().sum::<f32>(),
        norm_b.iter().sum::<f32>(),
    );
    for (x, y) in rest_a.iter().zip(rest_b) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a.sqrt() * norm_b.sqrt())
}
