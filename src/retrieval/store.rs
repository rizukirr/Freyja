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
}

/// The keys of a delete filter, or the error a store returns for a filter
/// that is not an object with at least one key.
pub(crate) fn filter_keys(
    filter: &Value,
) -> Result<&serde_json::Map<String, Value>, crate::StorageError> {
    match filter.as_object() {
        Some(keys) if !keys.is_empty() => Ok(keys),
        _ => Err("a delete filter is an object with at least one key".into()),
    }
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
type Entries = Vec<(Document, Vec<f32>)>;

impl InMemoryVectors {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn hits(&self, vector: &[f32], k: usize) -> Vec<Hit> {
        let entries = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut hits: Vec<Hit> = entries
            .iter()
            .map(|(document, stored)| {
                Hit::new(document.text.clone(), cosine_similarity(vector, stored))
                    .metadata(document.metadata.clone())
            })
            .collect();
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(k);
        hits
    }
}

impl VectorStore for InMemoryVectors {
    fn insert(&self, entries: Vec<(Document, Vec<f32>)>) -> StorageFuture<'_, ()> {
        self.entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend(entries);
        Box::pin(async { Ok(()) })
    }

    fn search<'a>(&'a self, vector: &'a [f32], k: usize) -> StorageFuture<'a, Vec<Hit>> {
        let hits = self.hits(vector, k);
        Box::pin(async move { Ok(hits) })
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
            entries.retain(|(document, _)| {
                !keys
                    .iter()
                    .all(|(key, value)| document.metadata.get(key) == Some(value))
            });
            before - entries.len()
        });
        Box::pin(async move { deleted })
    }
}

#[cfg(test)]
mod tests {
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
    }
}
