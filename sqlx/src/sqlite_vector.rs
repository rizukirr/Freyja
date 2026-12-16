//! Vectors for a `freyja::Index`, kept in SQLite.

use crate::filter_keys;
use freyja::{Document, Hit, StorageFuture, VectorStore, cosine_similarity};
use serde_json::{Map, Value};
use sqlx::{AssertSqlSafe, Row, SqlitePool};
use std::collections::HashMap;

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
        // The scan reads ids and vectors, and metadata only to match a
        // filter. Texts are read for the `k` kept, once the scan is done.
        let scan = if keys.is_some() {
            "SELECT id, embedding, metadata FROM freyja_vectors \
             WHERE collection = ?1 AND id > ?2 ORDER BY id LIMIT ?3"
        } else {
            "SELECT id, embedding FROM freyja_vectors \
             WHERE collection = ?1 AND id > ?2 ORDER BY id LIMIT ?3"
        };
        let mut best: Vec<(f32, i64)> = Vec::new();
        let mut stored: Vec<f32> = Vec::new();
        // One transaction, so every page and the final read see one snapshot.
        let mut tx = self.pool.begin().await?;
        let mut after = 0i64;
        loop {
            let rows = sqlx::query(scan)
                .bind(&self.collection)
                .bind(after)
                .bind(PAGE)
                .fetch_all(&mut *tx)
                .await?;
            let Some(last) = rows.last() else { break };
            after = last.try_get(0)?;
            for row in &rows {
                if let Some(keys) = keys {
                    let metadata: Value = serde_json::from_str(row.try_get::<&str, _>(2)?)?;
                    if !matches(&metadata, keys) {
                        continue;
                    }
                }
                decode_into(row.try_get::<&[u8], _>(1)?, &mut stored);
                best.push((cosine_similarity(vector, &stored), row.try_get(0)?));
            }
            keep_nearest(&mut best, k);
        }
        let mut found: HashMap<i64, (String, String)> = HashMap::with_capacity(best.len());
        // Within SQLite's limit on parameters in one statement.
        for ids in best.chunks(500) {
            let marks = vec!["?"; ids.len()].join(", ");
            let sql =
                format!("SELECT id, text, metadata FROM freyja_vectors WHERE id IN ({marks})");
            let mut query = sqlx::query_as::<_, (i64, String, String)>(AssertSqlSafe(sql));
            for (_, id) in ids {
                query = query.bind(id);
            }
            for (id, text, metadata) in query.fetch_all(&mut *tx).await? {
                found.insert(id, (text, metadata));
            }
        }
        tx.commit().await?;
        best.into_iter()
            .filter_map(|(score, id)| found.remove(&id).map(|row| (score, row)))
            .map(|(score, (text, metadata))| {
                Ok(Hit::new(text, score).metadata(serde_json::from_str(&metadata)?))
            })
            .collect()
    }
}

/// A vector as little-endian `f32` bytes, the form it is stored in.
fn encode(vector: &[f32]) -> Vec<u8> {
    vector
        .iter()
        .flat_map(|number| number.to_le_bytes())
        .collect()
}

/// A vector back from the bytes [`encode`] stored, into `into`, so a scan
/// reuses one buffer for every row.
fn decode_into(bytes: &[u8], into: &mut Vec<f32>) {
    let (chunks, _) = bytes.as_chunks::<4>();
    into.clear();
    into.extend(chunks.iter().copied().map(f32::from_le_bytes));
}

/// Keeps the `k` highest scores, highest first. Equal scores keep the order
/// they were inserted in, which the row id records.
fn keep_nearest(scored: &mut Vec<(f32, i64)>, k: usize) {
    let order = |a: &(f32, i64), b: &(f32, i64)| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1));
    if k == 0 {
        scored.clear();
        return;
    }
    if scored.len() > k {
        scored.select_nth_unstable_by(k - 1, order);
        scored.truncate(k);
    }
    scored.sort_unstable_by(order);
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
