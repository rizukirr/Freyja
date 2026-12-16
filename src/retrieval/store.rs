//! Where an `Index` keeps its vectors, and the store that keeps them in memory.

use super::keyword::Postings;
use super::{Document, Hit};
use crate::{StorageFuture, cosine_similarity};
use serde_json::Value;
use std::sync::{Arc, RwLock};

/// Keeps texts with their vectors and finds the ones nearest a query vector.
///
/// An [`crate::Index`] embeds, and its store keeps and searches.
/// [`InMemoryVectors`] is the default. Implement this to keep vectors in a
/// database, so they survive a restart and a search uses its index instead
/// of comparing every text. `freyja::testing::vector_store_conformance`
/// checks an implementation.
///
/// It uses the future and the error a [`crate::Storage`] does. Methods take
/// `&self`, because one index is shared by clones and by its tool, so a store
/// does its own locking.
pub trait VectorStore: Send + Sync {
    /// Keeps each document, its text and metadata, with its vector. A text
    /// added twice is kept twice.
    fn insert(&self, entries: Vec<(Document, Vec<f32>)>) -> StorageFuture<'_, ()>;

    /// The `k` texts nearest `vector`, nearest first, each scored by cosine
    /// similarity, from `-1.0` to `1.0`, and carrying the metadata it was
    /// inserted with, unchanged.
    fn search<'a>(&'a self, vector: &'a [f32], k: usize) -> StorageFuture<'a, Vec<Hit>>;

    /// How many texts it holds.
    fn len(&self) -> StorageFuture<'_, usize>;

    /// Whether it holds no texts. The default asks [`VectorStore::len`].
    fn is_empty(&self) -> StorageFuture<'_, bool> {
        Box::pin(async move { Ok(self.len().await? == 0) })
    }

    /// Deletes every text whose metadata holds, for each top-level key of
    /// `filter`, an equal value, and returns how many it deleted. So
    /// `{"source": "a.md"}` deletes every chunk of `a.md`, and a second key
    /// narrows it further. A `filter` that is not an object with at least one
    /// key is an error and deletes nothing. Values are compared the way the
    /// store compares them, so a number may match differently: Postgres finds
    /// `2` equal to `2.0`, and `InMemoryVectors` does not. Store numbers and
    /// filter by them in one form.
    ///
    /// The default refuses: a store that keeps the default cannot delete.
    fn delete<'a>(&'a self, filter: &'a Value) -> StorageFuture<'a, usize> {
        let _ = filter;
        Box::pin(async { Err("this vector store cannot delete".into()) })
    }

    /// Like [`VectorStore::search`], over only the texts whose metadata
    /// matches `filter` the way [`VectorStore::delete`] describes. So
    /// `{"user": "ana"}` returns the `k` nearest of Ana's texts, and fewer
    /// only when she has fewer.
    ///
    /// The default refuses: a store that keeps the default cannot filter.
    fn search_filtered<'a>(
        &'a self,
        vector: &'a [f32],
        k: usize,
        filter: &'a Value,
    ) -> StorageFuture<'a, Vec<Hit>> {
        let _ = (vector, k, filter);
        Box::pin(async { Err("this vector store cannot filter a search".into()) })
    }

    /// The `k` texts that best match the words of `query`, best first, of
    /// only those whose metadata matches `filter` when there is one, the way
    /// [`VectorStore::delete`] describes.
    ///
    /// A text matches when it holds any word of the query, as
    /// [`crate::keywords`] splits them, ignoring case. A score is the store's
    /// own keyword score, higher for a better match, and is not comparable
    /// with a cosine similarity or with another store's score. A query with
    /// no words finds nothing. [`crate::Index::search_hybrid`] merges this
    /// with [`VectorStore::search`].
    ///
    /// The default refuses: a store that keeps the default cannot search by
    /// keyword.
    fn search_text<'a>(
        &'a self,
        query: &'a str,
        k: usize,
        filter: Option<&'a Value>,
    ) -> StorageFuture<'a, Vec<Hit>> {
        let _ = (query, k, filter);
        Box::pin(async { Err("this vector store cannot search by keyword".into()) })
    }
}

/// The keys of a filter, or the error a store returns for a filter that is
/// not an object with at least one key.
pub(crate) fn filter_keys(
    filter: &Value,
) -> Result<&serde_json::Map<String, Value>, crate::StorageError> {
    match filter.as_object() {
        Some(keys) if !keys.is_empty() => Ok(keys),
        _ => Err("a filter is an object with at least one key".into()),
    }
}

/// Keeps the `k` highest scores of `scored`, highest first. Equal scores keep
/// the order they were inserted in, which `at` records.
pub(crate) fn nearest_first(scored: &mut Vec<(f32, usize)>, k: usize) {
    let order = |a: &(f32, usize), b: &(f32, usize)| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1));
    if k == 0 {
        scored.clear();
        return;
    }
    if scored.len() > k {
        // Partitions in linear time, so only the `k` kept are sorted.
        scored.select_nth_unstable_by(k - 1, order);
        scored.truncate(k);
    }
    scored.sort_unstable_by(order);
}

impl<T: VectorStore + ?Sized> VectorStore for Arc<T> {
    fn insert(&self, entries: Vec<(Document, Vec<f32>)>) -> StorageFuture<'_, ()> {
        (**self).insert(entries)
    }

    fn search<'a>(&'a self, vector: &'a [f32], k: usize) -> StorageFuture<'a, Vec<Hit>> {
        (**self).search(vector, k)
    }

    fn len(&self) -> StorageFuture<'_, usize> {
        (**self).len()
    }

    fn is_empty(&self) -> StorageFuture<'_, bool> {
        (**self).is_empty()
    }

    fn delete<'a>(&'a self, filter: &'a Value) -> StorageFuture<'a, usize> {
        (**self).delete(filter)
    }

    fn search_filtered<'a>(
        &'a self,
        vector: &'a [f32],
        k: usize,
        filter: &'a Value,
    ) -> StorageFuture<'a, Vec<Hit>> {
        (**self).search_filtered(vector, k, filter)
    }

    fn search_text<'a>(
        &'a self,
        query: &'a str,
        k: usize,
        filter: Option<&'a Value>,
    ) -> StorageFuture<'a, Vec<Hit>> {
        (**self).search_text(query, k, filter)
    }
}

/// Vectors kept in memory, compared with every text on each search.
///
/// Quick for thousands of texts and slow for millions, and gone when the
/// process ends. Clones share the same texts.
///
/// [`InMemoryVectors::quantized`] keeps each vector in a quarter of the
/// memory, for scores that are close rather than exact.
#[derive(Debug, Clone, Default)]
pub struct InMemoryVectors {
    entries: Arc<RwLock<Entries>>,
    quantized: bool,
}

/// Each kept document with its vector, and the words of each once a
/// keyword search has asked for them.
#[derive(Debug, Default)]
struct Entries {
    entries: Vec<Entry>,
    /// Built by the first keyword search and kept up to date after, so a
    /// store never searched by keyword spends nothing on it.
    postings: Option<Postings>,
}

/// A document as the store keeps it, trimmed to its length.
#[derive(Debug)]
struct Entry {
    text: Box<str>,
    metadata: Metadata,
    vector: Stored,
}

/// A vector as the store keeps it.
#[derive(Debug)]
enum Stored {
    Full(Box<[f32]>),
    /// Each number scaled so the largest becomes 127 and rounded, with the
    /// length of the rounded vector. Cosine similarity ignores the scale, so
    /// the scale itself is not kept.
    Quantized {
        values: Box<[i8]>,
        norm: f32,
    },
}

impl Stored {
    fn new(vector: Vec<f32>, quantized: bool) -> Self {
        if !quantized {
            return Self::Full(vector.into_boxed_slice());
        }
        let largest = vector
            .iter()
            .fold(0.0f32, |largest, x| largest.max(x.abs()));
        let scale = if largest > 0.0 { 127.0 / largest } else { 0.0 };
        let values: Box<[i8]> = vector.iter().map(|x| (x * scale).round() as i8).collect();
        let norm = values
            .iter()
            .map(|&x| f32::from(x) * f32::from(x))
            .sum::<f32>()
            .sqrt();
        Self::Quantized { values, norm }
    }

    /// Cosine similarity with `query`, whose length is `query_norm`. Zero
    /// for a length that differs or a vector of zeros, as
    /// [`cosine_similarity`] answers.
    fn similarity(&self, query: &[f32], query_norm: f32) -> f32 {
        match self {
            Self::Full(stored) => cosine_similarity(query, stored),
            Self::Quantized { values, norm } => {
                if values.len() != query.len() || *norm == 0.0 || query_norm == 0.0 {
                    return 0.0;
                }
                // Eight independent sums, as in `cosine_similarity`.
                const LANES: usize = 8;
                let mut dot = [0.0f32; LANES];
                let (chunks_q, rest_q) = query.as_chunks::<LANES>();
                let (chunks_v, rest_v) = values.as_chunks::<LANES>();
                for (q, v) in chunks_q.iter().zip(chunks_v) {
                    for lane in 0..LANES {
                        dot[lane] += q[lane] * f32::from(v[lane]);
                    }
                }
                let mut dot = dot.iter().sum::<f32>();
                for (q, v) in rest_q.iter().zip(rest_v) {
                    dot += q * f32::from(*v);
                }
                (dot / (query_norm * norm)).clamp(-1.0, 1.0)
            }
        }
    }
}

/// Metadata as the store keeps it.
///
/// An object is held as a list of its top-level keys rather than as a JSON
/// map, the only level a filter reads. A map of two short keys takes about
/// 700 bytes, and the list about 150, which for a store of small chunks is
/// a quarter of all it holds.
#[derive(Debug)]
enum Metadata {
    Fields(Box<[(Box<str>, Value)]>),
    Other(Value),
}

impl Metadata {
    fn new(metadata: Value) -> Self {
        match metadata {
            Value::Object(map) => Self::Fields(
                map.into_iter()
                    .map(|(key, value)| (key.into_boxed_str(), value))
                    .collect(),
            ),
            other => Self::Other(other),
        }
    }

    /// Whether it holds an equal value for every key of a filter. Metadata
    /// that is not an object matches no filter.
    fn matches(&self, keys: &serde_json::Map<String, Value>) -> bool {
        let Self::Fields(fields) = self else {
            return false;
        };
        keys.iter().all(|(key, value)| {
            fields
                .iter()
                .any(|(have, held)| **have == **key && held == value)
        })
    }

    /// The metadata as it was inserted.
    fn to_value(&self) -> Value {
        match self {
            Self::Fields(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(key, value)| (key.to_string(), value.clone()))
                    .collect(),
            ),
            Self::Other(value) => value.clone(),
        }
    }
}

impl InMemoryVectors {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    /// An empty store that keeps each vector as 8-bit integers, a quarter of
    /// the memory of [`InMemoryVectors::new`].
    ///
    /// Each number is scaled so the largest becomes 127, then rounded, so a
    /// score is within about 0.01 of the exact cosine similarity, and two
    /// texts that score almost the same may swap places. The query itself is
    /// not rounded.
    ///
    /// ```
    /// use freyja::{Document, InMemoryVectors, VectorStore};
    ///
    /// # async fn run() -> Result<(), freyja::StorageError> {
    /// let store = InMemoryVectors::quantized();
    /// store.insert(vec![(Document::new("a"), vec![0.9, 0.1, 0.0])]).await?;
    /// let hits = store.search(&[0.9, 0.1, 0.0], 1).await?;
    /// assert!((hits[0].score - 1.0).abs() < 0.01);
    /// # Ok(())
    /// # }
    /// ```
    pub fn quantized() -> Self {
        Self {
            quantized: true,
            ..Self::default()
        }
    }

    /// The `k` nearest texts, of only those matching `keys` when given.
    fn hits(
        &self,
        vector: &[f32],
        k: usize,
        keys: Option<&serde_json::Map<String, Value>>,
    ) -> Vec<Hit> {
        let held = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entries = &held.entries;
        let query_norm = vector.iter().map(|x| x * x).sum::<f32>().sqrt();
        // Scores and positions only, so a search copies the text and
        // metadata of the `k` it returns and of no other entry.
        let mut scored: Vec<(f32, usize)> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| keys.is_none_or(|keys| entry.metadata.matches(keys)))
            .map(|(at, entry)| (entry.vector.similarity(vector, query_norm), at))
            .collect();
        nearest_first(&mut scored, k);
        hits_at(entries, scored)
    }

    /// The `k` texts that best match the words of `query`, of only those
    /// matching `keys` when given.
    fn keyword_hits(
        &self,
        query: &str,
        k: usize,
        keys: Option<&serde_json::Map<String, Value>>,
    ) -> Vec<Hit> {
        let read = || {
            self.entries
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
        };
        let mut held = read();
        if held.postings.is_none() {
            drop(held);
            let mut building = self
                .entries
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // Another search may have built it while this one waited.
            if building.postings.is_none() {
                let mut postings = Postings::default();
                for entry in &building.entries {
                    postings.add(&entry.text);
                }
                building.postings = Some(postings);
            }
            drop(building);
            held = read();
        }
        let Entries { entries, postings } = &*held;
        // A delete between the two locks drops it again, and then this
        // search finds nothing rather than waiting on another rebuild.
        let Some(postings) = postings else {
            return Vec::new();
        };
        let mut scored: Vec<(f32, usize)> = postings
            .score(query)
            .into_iter()
            .filter(|&(_, at)| keys.is_none_or(|keys| entries[at].metadata.matches(keys)))
            .collect();
        nearest_first(&mut scored, k);
        hits_at(entries, scored)
    }
}

/// The hits at the positions of `scored`, in its order.
fn hits_at(entries: &[Entry], scored: Vec<(f32, usize)>) -> Vec<Hit> {
    scored
        .into_iter()
        .map(|(score, at)| {
            let entry = &entries[at];
            Hit::new(entry.text.to_string(), score).metadata(entry.metadata.to_value())
        })
        .collect()
}

impl VectorStore for InMemoryVectors {
    fn insert(&self, entries: Vec<(Document, Vec<f32>)>) -> StorageFuture<'_, ()> {
        let mut held = self
            .entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (document, vector) in entries {
            if let Some(postings) = &mut held.postings {
                postings.add(&document.text);
            }
            held.entries.push(Entry {
                text: document.text.into_boxed_str(),
                metadata: Metadata::new(document.metadata),
                vector: Stored::new(vector, self.quantized),
            });
        }
        Box::pin(async { Ok(()) })
    }

    fn search<'a>(&'a self, vector: &'a [f32], k: usize) -> StorageFuture<'a, Vec<Hit>> {
        let hits = self.hits(vector, k, None);
        Box::pin(async move { Ok(hits) })
    }

    fn search_filtered<'a>(
        &'a self,
        vector: &'a [f32],
        k: usize,
        filter: &'a Value,
    ) -> StorageFuture<'a, Vec<Hit>> {
        let hits = filter_keys(filter).map(|keys| self.hits(vector, k, Some(keys)));
        Box::pin(async move { hits })
    }

    fn len(&self) -> StorageFuture<'_, usize> {
        let len = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entries
            .len();
        Box::pin(async move { Ok(len) })
    }

    fn delete<'a>(&'a self, filter: &'a Value) -> StorageFuture<'a, usize> {
        let deleted = filter_keys(filter).map(|keys| {
            let mut held = self
                .entries
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let before = held.entries.len();
            held.entries.retain(|entry| !entry.metadata.matches(keys));
            let deleted = before - held.entries.len();
            if deleted > 0 {
                // Positions moved, so the next keyword search rebuilds it.
                held.postings = None;
            }
            deleted
        });
        Box::pin(async move { deleted })
    }

    fn search_text<'a>(
        &'a self,
        query: &'a str,
        k: usize,
        filter: Option<&'a Value>,
    ) -> StorageFuture<'a, Vec<Hit>> {
        let hits = match filter {
            None => Ok(self.keyword_hits(query, k, None)),
            Some(filter) => filter_keys(filter).map(|keys| self.keyword_hits(query, k, Some(keys))),
        };
        Box::pin(async move { hits })
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn nearest_first_keeps_the_highest_and_breaks_ties_by_insertion() {
        let scored = vec![(0.1, 0), (0.9, 1), (0.5, 2), (0.9, 3), (0.5, 4), (-1.0, 5)];
        let kept = |k| {
            let mut scored = scored.clone();
            super::nearest_first(&mut scored, k);
            scored.into_iter().map(|(_, at)| at).collect::<Vec<_>>()
        };
        assert_eq!(kept(3), [1, 3, 2]);
        assert_eq!(kept(10), [1, 3, 2, 4, 0, 5]);
        assert_eq!(kept(0), Vec::<usize>::new());

        // Enough equal scores that an unstable sort would reorder them.
        let mut tied: Vec<(f32, usize)> = (0..200).map(|at| (0.5, at)).collect();
        super::nearest_first(&mut tied, 50);
        assert!(tied.iter().map(|(_, at)| *at).eq(0..50));
    }
    use super::*;
    use serde_json::json;

    async fn three() -> InMemoryVectors {
        let store = InMemoryVectors::new();
        let documents = [
            json!({"source": "a"}),
            json!({"source": "a", "page": 2}),
            json!({"source": "b"}),
        ];
        let entries = documents
            .into_iter()
            .enumerate()
            .map(|(i, metadata)| {
                (
                    Document::new(format!("t{i}")).metadata(metadata),
                    vec![1.0, 0.0],
                )
            })
            .collect();
        store.insert(entries).await.unwrap();
        store
    }

    #[tokio::test]
    async fn delete_by_one_key() {
        let store = three().await;
        assert_eq!(store.delete(&json!({"source": "a"})).await.unwrap(), 2);
        assert_eq!(store.len().await.unwrap(), 1);
    }

    #[tokio::test]
    async fn delete_by_two_keys() {
        let store = three().await;
        let filter = json!({"source": "a", "page": 2});
        assert_eq!(store.delete(&filter).await.unwrap(), 1);
        assert_eq!(store.len().await.unwrap(), 2);
    }

    #[tokio::test]
    async fn an_empty_or_non_object_filter_is_refused() {
        let store = three().await;
        assert!(store.delete(&json!({})).await.is_err());
        assert!(store.delete(&json!("x")).await.is_err());
        assert_eq!(store.len().await.unwrap(), 3);
    }

    #[tokio::test]
    async fn search_filtered_keeps_only_matching_texts() {
        let store = three().await;
        let hits = store
            .search_filtered(&[1.0, 0.0], 10, &json!({"source": "a"}))
            .await
            .unwrap();
        let texts: Vec<&str> = hits.iter().map(|hit| hit.text.as_str()).collect();
        assert_eq!(texts.len(), 2);
        assert!(texts.contains(&"t0") && texts.contains(&"t1"));

        let narrowed = json!({"source": "a", "page": 2});
        let hits = store
            .search_filtered(&[1.0, 0.0], 10, &narrowed)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "t1");
    }

    #[tokio::test]
    async fn search_filtered_returns_the_nearest_matches_first() {
        let store = InMemoryVectors::new();
        store
            .insert(vec![
                (
                    Document::new("near, other").metadata(json!({"user": "bo"})),
                    vec![1.0, 0.0],
                ),
                (
                    Document::new("far").metadata(json!({"user": "ana"})),
                    vec![0.0, 1.0],
                ),
                (
                    Document::new("near").metadata(json!({"user": "ana"})),
                    vec![1.0, 0.1],
                ),
            ])
            .await
            .unwrap();
        let hits = store
            .search_filtered(&[1.0, 0.0], 1, &json!({"user": "ana"}))
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].text, "near");
    }

    #[tokio::test]
    async fn keeps_the_keyword_rules() {
        crate::testing::keyword_search_conformance(InMemoryVectors::new).await;
    }

    #[tokio::test]
    async fn a_delete_moves_keyword_search_with_it() {
        let store = InMemoryVectors::new();
        let entry = |text: &str, source: &str| {
            (
                Document::new(text).metadata(json!({"source": source})),
                vec![1.0, 0.0],
            )
        };
        store
            .insert(vec![
                entry("alpha one", "a"),
                entry("beta two", "b"),
                entry("alpha three", "c"),
            ])
            .await
            .unwrap();
        assert_eq!(store.search_text("alpha", 5, None).await.unwrap().len(), 2);
        store.delete(&json!({"source": "a"})).await.unwrap();
        // Positions shifted, so a stale index would point at the wrong text.
        let found = store.search_text("alpha", 5, None).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].text, "alpha three");
        assert_eq!(
            store.search_text("beta", 5, None).await.unwrap()[0].text,
            "beta two"
        );
    }

    #[tokio::test]
    async fn a_quantized_store_keeps_the_rules() {
        crate::testing::vector_store_conformance(InMemoryVectors::quantized).await;
    }

    #[tokio::test]
    async fn quantized_scores_stay_close_to_exact() {
        // A fixed pseudo-random sequence, so the test needs no crate.
        let mut seed = 0x2545_f491_u32;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as f32 / u32::MAX as f32) * 2.0 - 1.0
        };
        let vectors: Vec<Vec<f32>> = (0..200)
            .map(|_| (0..384).map(|_| next()).collect())
            .collect();
        let store = InMemoryVectors::quantized();
        store
            .insert(
                vectors
                    .iter()
                    .enumerate()
                    .map(|(at, vector)| (Document::new(at.to_string()), vector.clone()))
                    .collect(),
            )
            .await
            .unwrap();

        let query: Vec<f32> = (0..384).map(|_| next()).collect();
        for hit in store.search(&query, 200).await.unwrap() {
            let exact = cosine_similarity(&query, &vectors[hit.text.parse::<usize>().unwrap()]);
            assert!(
                (hit.score - exact).abs() < 0.01,
                "{} against {exact}",
                hit.score
            );
        }
        // Zeros and a length that differs score zero, as unrounded.
        store
            .insert(vec![(Document::new("zeros"), vec![0.0; 384])])
            .await
            .unwrap();
        store
            .insert(vec![(Document::new("short"), vec![1.0; 3])])
            .await
            .unwrap();
        let all = store.search(&query, 202).await.unwrap();
        for text in ["zeros", "short"] {
            assert_eq!(all.iter().find(|hit| hit.text == text).unwrap().score, 0.0);
        }
    }

    #[tokio::test]
    async fn every_kind_of_metadata_comes_back_as_inserted() {
        let kinds = [
            json!({}),
            json!(null),
            json!("a string"),
            json!([1, 2]),
            json!({"b": 1, "a": {"nested": [true, null]}, "c": 2.5}),
        ];
        let store = InMemoryVectors::new();
        let entries = kinds
            .iter()
            .enumerate()
            .map(|(at, metadata)| {
                let vector = (0..kinds.len())
                    .map(|i| if i == at { 1.0 } else { 0.0 })
                    .collect();
                (
                    Document::new(format!("text {at}")).metadata(metadata.clone()),
                    vector,
                )
            })
            .collect();
        store.insert(entries).await.unwrap();

        for (at, metadata) in kinds.iter().enumerate() {
            let probe: Vec<f32> = (0..kinds.len())
                .map(|i| if i == at { 1.0 } else { 0.0 })
                .collect();
            let hit = store.search(&probe, 1).await.unwrap().remove(0);
            assert_eq!(hit.text, format!("text {at}"));
            assert_eq!(&hit.metadata, metadata);
        }

        // Only an object has keys to match, and a nested value matches whole.
        let probe = [0.0, 0.0, 0.0, 0.0, 1.0];
        let nested = json!({"a": {"nested": [true, null]}});
        assert_eq!(
            store
                .search_filtered(&probe, 5, &nested)
                .await
                .unwrap()
                .len(),
            1
        );
        let partial = json!({"a": {"nested": [true]}});
        assert!(
            store
                .search_filtered(&probe, 5, &partial)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(store.delete(&json!({"c": 2.5})).await.unwrap(), 1);
        assert_eq!(store.len().await.unwrap(), 4);
    }

    #[tokio::test]
    async fn search_filtered_refuses_an_empty_or_non_object_filter() {
        let store = three().await;
        assert!(
            store
                .search_filtered(&[1.0, 0.0], 3, &json!({}))
                .await
                .is_err()
        );
        assert!(
            store
                .search_filtered(&[1.0, 0.0], 3, &json!(1))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn the_default_refuses() {
        struct Bare;
        impl VectorStore for Bare {
            fn insert(&self, _: Vec<(Document, Vec<f32>)>) -> StorageFuture<'_, ()> {
                Box::pin(async { Ok(()) })
            }
            fn search<'a>(&'a self, _: &'a [f32], _: usize) -> StorageFuture<'a, Vec<Hit>> {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn len(&self) -> StorageFuture<'_, usize> {
                Box::pin(async { Ok(0) })
            }
        }
        assert!(Bare.delete(&json!({"source": "a"})).await.is_err());
        let filter = json!({"source": "a"});
        assert!(Bare.search_filtered(&[1.0], 1, &filter).await.is_err());
    }
}
