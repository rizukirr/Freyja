//! Where an `Index` keeps its vectors, and the store that keeps them in memory.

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
}

/// Vectors kept in memory, compared with every text on each search.
///
/// Quick for thousands of texts and slow for millions, and gone when the
/// process ends. Clones share the same texts.
#[derive(Debug, Clone, Default)]
pub struct InMemoryVectors {
    entries: Arc<RwLock<Entries>>,
}

/// Each kept document with its vector.
type Entries = Vec<Entry>;

/// A document as the store keeps it, trimmed to its length.
#[derive(Debug)]
struct Entry {
    text: Box<str>,
    metadata: Metadata,
    vector: Box<[f32]>,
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

    /// The `k` nearest texts, of only those matching `keys` when given.
    fn hits(
        &self,
        vector: &[f32],
        k: usize,
        keys: Option<&serde_json::Map<String, Value>>,
    ) -> Vec<Hit> {
        let entries = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // Scores and positions only, so a search copies the text and
        // metadata of the `k` it returns and of no other entry.
        let mut scored: Vec<(f32, usize)> = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| keys.is_none_or(|keys| entry.metadata.matches(keys)))
            .map(|(at, entry)| (cosine_similarity(vector, &entry.vector), at))
            .collect();
        nearest_first(&mut scored, k);
        scored
            .into_iter()
            .map(|(score, at)| {
                let entry = &entries[at];
                Hit::new(entry.text.to_string(), score).metadata(entry.metadata.to_value())
            })
            .collect()
    }
}

impl VectorStore for InMemoryVectors {
    fn insert(&self, entries: Vec<(Document, Vec<f32>)>) -> StorageFuture<'_, ()> {
        self.entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend(entries.into_iter().map(|(document, vector)| Entry {
                text: document.text.into_boxed_str(),
                metadata: Metadata::new(document.metadata),
                vector: vector.into_boxed_slice(),
            }));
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
            .len();
        Box::pin(async move { Ok(len) })
    }

    fn delete<'a>(&'a self, filter: &'a Value) -> StorageFuture<'a, usize> {
        let deleted = filter_keys(filter).map(|keys| {
            let mut entries = self
                .entries
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let before = entries.len();
            entries.retain(|entry| !entry.metadata.matches(keys));
            before - entries.len()
        });
        Box::pin(async move { deleted })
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
