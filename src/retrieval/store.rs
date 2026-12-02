//! Where an `Index` keeps its vectors, and the store that keeps them in memory.

use super::{Document, Hit};
use crate::{StorageFuture, cosine_similarity};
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
}
