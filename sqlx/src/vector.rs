//! Vectors for a `freyja::Index`, kept in Postgres with pgvector.

use freyja::{Document, Hit, StorageFuture, VectorStore};
use serde_json::Value;
use sqlx::{AssertSqlSafe, PgPool};

/// The vectors of a [`freyja::Index`], kept in Postgres with the pgvector
/// extension and searched through an HNSW index.
///
/// Run [`PgVectorStore::migrate`] once with the embedding size before the
/// first store. Every collection shares one table, told apart by the name
/// given to `new`, and a collection must be searched with the model that
/// filled it.
///
/// ```no_run
/// # async fn run(client: freyja::Client) -> Result<(), Box<dyn std::error::Error>> {
/// use freyja::Index;
/// use freyja_sqlx::PgVectorStore;
///
/// let pool = sqlx::PgPool::connect("postgres://localhost/app").await?;
/// PgVectorStore::migrate(&pool, 1536).await?;
///
/// let store = PgVectorStore::new(pool.clone(), "docs");
/// let index = Index::with_store(client, "text-embedding-3-small", store);
/// index.add(["Refunds take five days."]).await?;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct PgVectorStore {
    pool: PgPool,
    collection: String,
}

impl PgVectorStore {
    /// The collection `collection`, kept in `pool`.
    ///
    /// Cheap, and touches no database. A collection that already holds
    /// vectors is searched as it is, with nothing embedded again.
    pub fn new(pool: PgPool, collection: impl Into<String>) -> Self {
        Self {
            pool,
            collection: collection.into(),
        }
    }

    /// The name this collection is stored under.
    pub fn collection(&self) -> &str {
        &self.collection
    }

    /// Enables pgvector, and creates the table and its indexes if they are
    /// missing, for vectors of `dimensions` numbers.
    ///
    /// Safe to run on every start. A table made earlier for another size is
    /// left as it is, and this returns an error naming both sizes, since an
    /// HNSW index holds vectors of one size only.
    pub async fn migrate(pool: &PgPool, dimensions: u32) -> Result<(), sqlx::Error> {
        let statements = [
            // The same lock PgStorage::migrate takes, since Postgres fails a
            // CREATE ... IF NOT EXISTS that races another.
            "SELECT pg_advisory_xact_lock(7226279061209121)".to_string(),
            "CREATE EXTENSION IF NOT EXISTS vector".to_string(),
            format!(
                "CREATE TABLE IF NOT EXISTS freyja_vectors (id BIGSERIAL PRIMARY KEY, \
                 collection TEXT NOT NULL, text TEXT NOT NULL, \
                 metadata JSONB NOT NULL DEFAULT '{{}}', \
                 embedding vector({dimensions}) NOT NULL)"
            ),
            // A table made before metadata existed gains the column.
            "ALTER TABLE freyja_vectors \
             ADD COLUMN IF NOT EXISTS metadata JSONB NOT NULL DEFAULT '{}'"
                .to_string(),
            "CREATE INDEX IF NOT EXISTS freyja_vectors_by_collection \
             ON freyja_vectors (collection)"
                .to_string(),
            "CREATE INDEX IF NOT EXISTS freyja_vectors_by_embedding \
             ON freyja_vectors USING hnsw (embedding vector_cosine_ops)"
                .to_string(),
        ];
        let mut tx = pool.begin().await?;
        for statement in statements {
            sqlx::query(AssertSqlSafe(statement))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        // pgvector stores a column's size as its type modifier.
        let existing: i32 = sqlx::query_scalar(
            "SELECT atttypmod FROM pg_attribute \
             WHERE attrelid = 'freyja_vectors'::regclass AND attname = 'embedding'",
        )
        .fetch_one(pool)
        .await?;
        if existing != dimensions as i32 {
            return Err(sqlx::Error::Configuration(
                format!(
                    "freyja_vectors holds vectors of {existing} numbers, not {dimensions}. \
                     Use a database per embedding size"
                )
                .into(),
            ));
        }
        Ok(())
    }

    /// Deletes every vector in this collection, and no other.
    pub async fn clear(&self) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM freyja_vectors WHERE collection = $1")
            .bind(&self.collection)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

/// A vector in pgvector's text form, such as `[0.1,0.2]`. Sent as text and
/// cast in SQL, so no pgvector crate is needed.
fn literal(vector: &[f32]) -> String {
    let numbers: Vec<String> = vector.iter().map(f32::to_string).collect();
    format!("[{}]", numbers.join(","))
}

impl VectorStore for PgVectorStore {
    fn insert(&self, entries: Vec<(Document, Vec<f32>)>) -> StorageFuture<'_, ()> {
        Box::pin(async move {
            let mut texts = Vec::with_capacity(entries.len());
            let mut metadata = Vec::with_capacity(entries.len());
            let mut vectors = Vec::with_capacity(entries.len());
            for (document, vector) in entries {
                metadata.push(document.metadata.to_string());
                texts.push(document.text);
                vectors.push(literal(&vector));
            }
            // One statement, so a batch is stored whole or not at all.
            // Metadata goes as JSON text and is cast, like the vectors.
            sqlx::query(
                "INSERT INTO freyja_vectors (collection, text, metadata, embedding) \
                 SELECT $1, t, m::jsonb, e::vector \
                 FROM UNNEST($2::text[], $3::text[], $4::text[]) AS u(t, m, e)",
            )
            .bind(&self.collection)
            .bind(texts)
            .bind(metadata)
            .bind(vectors)
            .execute(&self.pool)
            .await?;
            Ok(())
        })
    }

    fn search<'a>(&'a self, vector: &'a [f32], k: usize) -> StorageFuture<'a, Vec<Hit>> {
        Box::pin(async move {
            let mut tx = self.pool.begin().await?;
            // The HNSW index finds neighbours across every collection, and
            // the collection filter runs after it. Iterative scans keep
            // looking until k rows of this collection are found, in order.
            sqlx::query("SET LOCAL hnsw.iterative_scan = strict_order")
                .execute(&mut *tx)
                .await?;
            let rows: Vec<(String, String, f32)> = sqlx::query_as(
                "SELECT text, metadata::text, (1 - (embedding <=> $2::vector))::real \
                 FROM freyja_vectors \
                 WHERE collection = $1 ORDER BY embedding <=> $2::vector LIMIT $3",
            )
            .bind(&self.collection)
            .bind(literal(vector))
            .bind(i64::try_from(k).unwrap_or(i64::MAX))
            .fetch_all(&mut *tx)
            .await?;
            tx.commit().await?;
            rows.into_iter()
                .map(|(text, metadata, score)| {
                    Ok(Hit::new(text, score).metadata(serde_json::from_str(&metadata)?))
                })
                .collect()
        })
    }

    fn len(&self) -> StorageFuture<'_, usize> {
        Box::pin(async move {
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM freyja_vectors WHERE collection = $1")
                    .bind(&self.collection)
                    .fetch_one(&self.pool)
                    .await?;
            Ok(usize::try_from(count)?)
        })
    }

    fn delete<'a>(&'a self, filter: &'a Value) -> StorageFuture<'a, usize> {
        Box::pin(async move {
            let keys = match filter.as_object() {
                Some(keys) if !keys.is_empty() => keys,
                _ => return Err("a delete filter is an object with at least one key".into()),
            };
            // One statement, so a delete is whole or not at all. Each key
            // and each value is a bound parameter, the value as JSON text.
            let mut sql = String::from("DELETE FROM freyja_vectors WHERE collection = $1");
            for at in 0..keys.len() {
                let key = 2 + 2 * at;
                sql.push_str(&format!(" AND metadata -> ${key} = ${}::jsonb", key + 1));
            }
            let mut query = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(&self.collection);
            for (key, value) in keys {
                query = query.bind(key).bind(value.to_string());
            }
            let done = query.execute(&self.pool).await?;
            Ok(usize::try_from(done.rows_affected()).unwrap_or(usize::MAX))
        })
    }
}
