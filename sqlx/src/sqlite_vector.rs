//! Vectors for a `freyja::Index`, kept in SQLite.

use crate::filter_keys;
use freyja::{Document, Hit, StorageFuture, VectorStore, cosine_similarity};
use serde_json::{Map, Value};
use sqlx::SqlitePool;

/// Rows read per query while a search scans a collection, so memory stays
/// bounded by a page and `k`, not by the size of the collection.
const PAGE: i64 = 1000;

/// The vectors of a [`freyja::Index`], kept in a SQLite database, so search
/// needs no server and no extension.
///
/// Run [`SqliteVectorStore::migrate`] once before the first store. Every
/// collection shares one table, told apart by the name given to `new`, and a
/// collection must be searched with the model that filled it.
///
/// A search reads every vector of the collection and scores each in Rust,
/// which is quick up to tens of thousands of texts. Past that, use
/// `PgVectorStore`, from the `pgvector` feature, and its HNSW index.
///
/// Filters match the way `InMemoryVectors` matches, as JSON values, so `2`
/// and `2.0` are different values.
///
/// ```no_run
/// # async fn run(client: freyja::Client) -> Result<(), Box<dyn std::error::Error>> {
/// use freyja::Index;
/// use freyja_sqlx::SqliteVectorStore;
///
/// let pool = sqlx::SqlitePool::connect("sqlite://app.db?mode=rwc").await?;
/// SqliteVectorStore::migrate(&pool).await?;
///
/// let store = SqliteVectorStore::new(pool.clone(), "docs");
/// let index = Index::with_store(client, "text-embedding-3-small", store);
/// index.add(["Refunds take five days."]).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct SqliteVectorStore {
    pool: SqlitePool,
    collection: String,
}

impl SqliteVectorStore {
    /// The collection `collection`, kept in `pool`.
    ///
    /// Cheap, and touches no database. A collection that already holds
    /// vectors is searched as it is, with nothing embedded again.
    pub fn new(pool: SqlitePool, collection: impl Into<String>) -> Self {
        Self {
            pool,
            collection: collection.into(),
        }
    }

    /// The name this collection is stored under.
    pub fn collection(&self) -> &str {
        &self.collection
    }

    /// Creates the table and its index if they are missing. Safe to run on
    /// every start.
    pub async fn migrate(pool: &SqlitePool) -> Result<(), sqlx::Error> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS freyja_vectors (id INTEGER PRIMARY KEY AUTOINCREMENT, \
             collection TEXT NOT NULL, text TEXT NOT NULL, \
             metadata TEXT NOT NULL DEFAULT '{}', embedding BLOB NOT NULL)",
        )
        .execute(pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS freyja_vectors_by_collection \
             ON freyja_vectors (collection, id)",
        )
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Deletes every vector in this collection, and no other.
    pub async fn clear(&self) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM freyja_vectors WHERE collection = ?1")
            .bind(&self.collection)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The `k` nearest texts of the collection, among those matching `keys`
    /// when there are any.
    async fn nearest(
        &self,
        vector: &[f32],
        k: usize,
        keys: Option<&Map<String, Value>>,
    ) -> Result<Vec<Hit>, freyja::StorageError> {
        // vibekit: scans the whole collection, an ANN index such as sqlite-vec if one grows past tens of thousands.
        let mut best: Vec<(f32, String, Value)> = Vec::new();
        // One transaction, so every page reads the same snapshot.
        let mut tx = self.pool.begin().await?;
        let mut after = 0i64;
        loop {
            let rows: Vec<(i64, String, String, Vec<u8>)> = sqlx::query_as(
                "SELECT id, text, metadata, embedding FROM freyja_vectors \
                 WHERE collection = ?1 AND id > ?2 ORDER BY id LIMIT ?3",
            )
            .bind(&self.collection)
            .bind(after)
            .bind(PAGE)
            .fetch_all(&mut *tx)
            .await?;
            let Some(last) = rows.last() else { break };
            after = last.0;
            for (_, text, metadata, embedding) in rows {
                let metadata: Value = serde_json::from_str(&metadata)?;
                if keys.is_some_and(|keys| !matches(&metadata, keys)) {
                    continue;
                }
                let score = cosine_similarity(vector, &decode(&embedding));
                best.push((score, text, metadata));
            }
            // Stable, so equal scores keep the order they were inserted in.
            best.sort_by(|a, b| b.0.total_cmp(&a.0));
            best.truncate(k);
        }
        tx.commit().await?;
        Ok(best
            .into_iter()
            .map(|(score, text, metadata)| Hit::new(text, score).metadata(metadata))
            .collect())
    }
}

/// A vector as little-endian `f32` bytes, the form it is stored in.
fn encode(vector: &[f32]) -> Vec<u8> {
    vector
        .iter()
        .flat_map(|number| number.to_le_bytes())
        .collect()
}

/// A vector back from the bytes [`encode`] stored.
fn decode(bytes: &[u8]) -> Vec<f32> {
    let (chunks, _) = bytes.as_chunks::<4>();
    chunks.iter().copied().map(f32::from_le_bytes).collect()
}

/// Whether `metadata` holds an equal value for every key of a filter.
fn matches(metadata: &Value, keys: &Map<String, Value>) -> bool {
    keys.iter()
        .all(|(key, value)| metadata.get(key) == Some(value))
}

impl VectorStore for SqliteVectorStore {
    fn insert(&self, entries: Vec<(Document, Vec<f32>)>) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            // One transaction, so a batch is stored whole or not at all.
            let mut tx = self.pool.begin().await?;
            for (document, vector) in entries {
                sqlx::query(
                    "INSERT INTO freyja_vectors (collection, text, metadata, embedding) \
                     VALUES (?1, ?2, ?3, ?4)",
                )
                .bind(&self.collection)
                .bind(document.text)
                .bind(document.metadata.to_string())
                .bind(encode(&vector))
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            Ok(())
        })
    }

    fn search<'a>(&'a self, vector: &'a [f32], k: usize) -> StorageFuture<'a, Vec<Hit>> {
        Box::pin(self.nearest(vector, k, None))
    }

    fn len(&self) -> StorageFuture<'_, usize> {
        Box::pin(async move {
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM freyja_vectors WHERE collection = ?1")
                    .bind(&self.collection)
                    .fetch_one(&self.pool)
                    .await?;
            Ok(usize::try_from(count)?)
        })
    }

    fn delete<'a>(&'a self, filter: &'a Value) -> StorageFuture<'a, usize> {
        Box::pin(async move {
            let keys = filter_keys(filter)?;
            // Matched in Rust, as search matches, inside one transaction, so
            // a delete is whole or not at all.
            let mut tx = self.pool.begin().await?;
            let rows: Vec<(i64, String)> =
                sqlx::query_as("SELECT id, metadata FROM freyja_vectors WHERE collection = ?1")
                    .bind(&self.collection)
                    .fetch_all(&mut *tx)
                    .await?;
            let mut deleted = 0;
            for (id, metadata) in rows {
                if matches(&serde_json::from_str(&metadata)?, keys) {
                    sqlx::query("DELETE FROM freyja_vectors WHERE id = ?1")
                        .bind(id)
                        .execute(&mut *tx)
                        .await?;
                    deleted += 1;
                }
            }
            tx.commit().await?;
            Ok(deleted)
        })
    }

    fn search_filtered<'a>(
        &'a self,
        vector: &'a [f32],
        k: usize,
        filter: &'a Value,
    ) -> StorageFuture<'a, Vec<Hit>> {
        Box::pin(async move {
            let keys = filter_keys(filter)?;
            self.nearest(vector, k, Some(keys)).await
        })
    }
}
