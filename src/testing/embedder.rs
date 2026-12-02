//! An embedder that needs no model.

use crate::{EmbedFuture, EmbedRequest, Embedder, Embeddings};

/// An [`Embedder`] that turns text into vectors by hashing its words, for
/// testing retrieval with no network, key or spend.
///
/// Texts that share words get close vectors, so a search finds the texts
/// that share the most words with the query. It knows nothing of meaning:
/// "car" and "automobile" are as far apart as any two words. The same text
/// always gets the same vector, on every machine. Vectors have 256
/// dimensions unless the request asks for another number.
///
/// ```
/// # async fn run() -> Result<(), freyja::Error> {
/// use freyja::Index;
/// use freyja::testing::HashEmbedder;
///
/// let index = Index::new(HashEmbedder, "hash");
/// index.add(["the cat sat on the mat", "stock prices fell"]).await?;
/// let hits = index.search("where did the cat sit", 1).await?;
/// assert_eq!(hits[0].text, "the cat sat on the mat");
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Copy, Default)]
pub struct HashEmbedder;

impl Embedder for HashEmbedder {
    fn embed<'a>(&'a self, request: &'a EmbedRequest) -> EmbedFuture<'a> {
        let dimensions = request.dimensions.map_or(256, |n| n.max(1) as usize);
        let vectors = request
            .inputs
            .iter()
            .map(|text| vector(text, dimensions))
            .collect();
        Box::pin(async move { Ok(Embeddings::new(vectors, None)) })
    }
}

/// Counts each lowercased word in the slot its hash picks, then scales the
/// vector to length 1.
fn vector(text: &str, dimensions: usize) -> Vec<f32> {
    let mut vector = vec![0.0f32; dimensions];
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        vector[(fnv1a(&word.to_lowercase()) % dimensions as u64) as usize] += 1.0;
    }
    let length = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
    if length > 0.0 {
        vector.iter_mut().for_each(|x| *x /= length);
    }
    vector
}

/// FNV-1a, chosen because it is stable across Rust versions and machines.
fn fnv1a(word: &str) -> u64 {
    word.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}
