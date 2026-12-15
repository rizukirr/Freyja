//! Postgres, MySQL and SQLite storage for [freyja] conversations, and SQLite
//! or pgvector storage for its search index, through [sqlx].
//!
//! Enable the database you use with the `postgres`, `mysql` or `sqlite`
//! feature. `sqlite` also brings `SqliteVectorStore`, and `pgvector` brings
//! `PgVectorStore`. This crate picks no async runtime: your own `sqlx`
//! dependency does, with a feature such as `runtime-tokio`.
//!
//! ```no_run
//! # #[cfg(feature = "postgres")]
//! # async fn run(agent: freyja::Agent) -> Result<(), Box<dyn std::error::Error>> {
//! use freyja_sqlx::PgStorage;
//!
//! let pool = sqlx::PgPool::connect("postgres://localhost/app").await?;
//! PgStorage::migrate(&pool).await?;
//!
//! let storage = PgStorage::new(pool.clone(), "user-42/support");
//! let mut chat = agent.conversation(storage);
//! chat.send("hi").await?;
//! # Ok(())
//! # }
//! ```
//!
//! Every conversation lives in two tables, shared by all conversations and
//! told apart by the id given to `new`:
//!
//! - `freyja_messages` holds one row per message, as JSON text, ordered by an
//!   auto-increment id.
//! - `freyja_state` holds what a [`freyja::Memory`] keeps between sends, such
//!   as a summary, one row per name.
//!
//! A message is stored as text, not as Postgres `jsonb`, because `jsonb`
//! reorders keys and provider reasoning data must replay byte for byte. It can
//! still be queried in Postgres with `message::jsonb`.

#![deny(missing_docs)]

#[cfg(feature = "sqlite")]
mod sqlite_vector;
#[cfg(feature = "sqlite")]
pub use sqlite_vector::SqliteVectorStore;
#[cfg(feature = "pgvector")]
mod vector;
#[cfg(feature = "pgvector")]
pub use vector::PgVectorStore;

/// The keys of a filter, or the error for one that is not an object with at
/// least one key.
#[cfg(any(feature = "pgvector", feature = "sqlite"))]
fn filter_keys(
    filter: &serde_json::Value,
) -> Result<&serde_json::Map<String, serde_json::Value>, freyja::StorageError> {
    match filter.as_object() {
        Some(keys) if !keys.is_empty() => Ok(keys),
        _ => Err("a filter is an object with at least one key".into()),
    }
}

/// The sqlx this crate is built against. A pool from another major version
/// is a different type, so build yours from this one or keep the versions
/// equal.
pub use sqlx;

// With no database feature the crate is empty, and both dependencies would
// read as unused.
#[cfg(not(any(feature = "postgres", feature = "sqlite", feature = "mysql")))]
use freyja as _;

#[cfg(any(feature = "postgres", feature = "sqlite", feature = "mysql"))]
use freyja::{Message, Storage, StorageError, StorageFuture};
#[cfg(any(feature = "postgres", feature = "sqlite", feature = "mysql"))]
use serde_json::Value;

/// Writes one backend. They differ only in the pool type, the table
/// definitions, the placeholder style and the upsert.
#[cfg(any(feature = "postgres", feature = "sqlite", feature = "mysql"))]
macro_rules! backend {
    (
        $(#[$doc:meta])*
        $name:ident, $pool:ty, $feature:literal,
        migrate = [$($migrate:literal),+ $(,)?],
        p1 = $p1:literal, p2 = $p2:literal,
        upsert = $upsert:literal $(,)?
    ) => {
        $(#[$doc])*
        #[cfg(feature = $feature)]
        #[derive(Debug, Clone)]
        pub struct $name {
            pool: $pool,
            conversation: String,
        }

        #[cfg(feature = $feature)]
        impl $name {
            /// One conversation, stored in `pool` under `conversation`.
            ///
            /// Cheap, and touches no database, so one can be made per request.
            /// Every conversation shares the pool and the tables.
            pub fn new(pool: $pool, conversation: impl Into<String>) -> Self {
                Self {
                    pool,
                    conversation: conversation.into(),
                }
            }

            /// The id this conversation is stored under.
            pub fn conversation(&self) -> &str {
                &self.conversation
            }

            /// Creates the two tables and the index if they are missing.
            ///
            /// Safe to run on every start. It changes nothing that exists.
            pub async fn migrate(pool: &$pool) -> Result<(), sqlx::Error> {
                // One transaction, so on Postgres the advisory lock that
                // starts the list makes concurrent callers take turns.
                let mut tx = pool.begin().await?;
                for statement in [$($migrate),+] {
                    sqlx::query(statement).execute(&mut *tx).await?;
                }
                tx.commit().await
            }
        }

        #[cfg(feature = $feature)]
        impl Storage for $name {
            fn load(&mut self) -> StorageFuture<'_, Vec<Message>> {
                Box::pin(async move {
                    let rows: Vec<String> = sqlx::query_scalar(concat!(
                        "SELECT message FROM freyja_messages WHERE conversation = ",
                        $p1,
                        " ORDER BY id"
                    ))
                    .bind(&self.conversation)
                    .fetch_all(&self.pool)
                    .await?;
                    rows.iter()
                        .map(|row| serde_json::from_str(row).map_err(StorageError::from))
                        .collect()
                })
            }

            fn append(&mut self, messages: Vec<Message>) -> StorageFuture<'_, ()> {
                Box::pin(async move {
                    // One transaction, so a turn is saved whole or not at all.
                    let mut tx = self.pool.begin().await?;
                    for message in &messages {
                        sqlx::query(concat!(
                            "INSERT INTO freyja_messages (conversation, message) VALUES (",
                            $p1,
                            ", ",
                            $p2,
                            ")"
                        ))
                        .bind(&self.conversation)
                        .bind(serde_json::to_string(message)?)
                        .execute(&mut *tx)
                        .await?;
                    }
                    tx.commit().await?;
                    Ok(())
                })
            }

            fn clear(&mut self) -> StorageFuture<'_, ()> {
                Box::pin(async move {
                    let mut tx = self.pool.begin().await?;
                    for table in [
                        concat!("DELETE FROM freyja_messages WHERE conversation = ", $p1),
                        concat!("DELETE FROM freyja_state WHERE conversation = ", $p1),
                    ] {
                        sqlx::query(table)
                            .bind(&self.conversation)
                            .execute(&mut *tx)
                            .await?;
                    }
                    tx.commit().await?;
                    Ok(())
                })
            }

            fn state<'a>(&'a mut self, key: &'a str) -> StorageFuture<'a, Option<Value>> {
                Box::pin(async move {
                    let value: Option<String> = sqlx::query_scalar(concat!(
                        "SELECT value FROM freyja_state WHERE conversation = ",
                        $p1,
                        " AND name = ",
                        $p2
                    ))
                    .bind(&self.conversation)
                    .bind(key)
                    .fetch_optional(&self.pool)
                    .await?;
                    Ok(value.map(|v| serde_json::from_str(&v)).transpose()?)
                })
            }

            fn set_state<'a>(&'a mut self, key: &'a str, value: Value) -> StorageFuture<'a, ()> {
                Box::pin(async move {
                    sqlx::query($upsert)
                    .bind(&self.conversation)
                    .bind(key)
                    .bind(value.to_string())
                    .execute(&self.pool)
                    .await?;
                    Ok(())
                })
            }
        }
    };
}

#[cfg(feature = "postgres")]
backend!(
    /// A conversation stored in Postgres.
    ///
    /// Run [`PgStorage::migrate`] once before the first conversation.
    PgStorage,
    sqlx::PgPool,
    "postgres",
    migrate = [
        // Postgres fails a CREATE ... IF NOT EXISTS that races another, so
        // processes starting together wait for each other here.
        "SELECT pg_advisory_xact_lock(7226279061209121)",
        "CREATE TABLE IF NOT EXISTS freyja_messages (id BIGSERIAL PRIMARY KEY, \
         conversation TEXT NOT NULL, message TEXT NOT NULL)",
        "CREATE INDEX IF NOT EXISTS freyja_messages_by_conversation \
         ON freyja_messages (conversation, id)",
        "CREATE TABLE IF NOT EXISTS freyja_state (conversation TEXT NOT NULL, \
         name TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (conversation, name))",
    ],
    p1 = "$1",
    p2 = "$2",
    upsert = "INSERT INTO freyja_state (conversation, name, value) VALUES ($1, $2, $3) \
              ON CONFLICT (conversation, name) DO UPDATE SET value = excluded.value",
);

#[cfg(feature = "sqlite")]
backend!(
    /// A conversation stored in SQLite.
    ///
    /// Run [`SqliteStorage::migrate`] once before the first conversation.
    SqliteStorage,
    sqlx::SqlitePool,
    "sqlite",
    migrate = [
        "CREATE TABLE IF NOT EXISTS freyja_messages (id INTEGER PRIMARY KEY AUTOINCREMENT, \
         conversation TEXT NOT NULL, message TEXT NOT NULL)",
        "CREATE INDEX IF NOT EXISTS freyja_messages_by_conversation \
         ON freyja_messages (conversation, id)",
        "CREATE TABLE IF NOT EXISTS freyja_state (conversation TEXT NOT NULL, \
         name TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (conversation, name))",
    ],
    p1 = "?1",
    p2 = "?2",
    upsert = "INSERT INTO freyja_state (conversation, name, value) VALUES (?1, ?2, ?3) \
              ON CONFLICT (conversation, name) DO UPDATE SET value = excluded.value",
);

// MySQL cannot index a TEXT column, so ids are VARCHAR, and its TEXT holds
// only 64 KB, so bodies are LONGTEXT. It has no CREATE INDEX IF NOT EXISTS,
// so the index is declared with the table. VALUES() in the upsert is
// deprecated in MySQL but is the form MariaDB also accepts.
#[cfg(feature = "mysql")]
backend!(
    /// A conversation stored in MySQL or MariaDB.
    ///
    /// Run [`MySqlStorage::migrate`] once before the first conversation.
    /// A conversation id is at most 255 characters.
    MySqlStorage,
    sqlx::MySqlPool,
    "mysql",
    migrate = [
        "CREATE TABLE IF NOT EXISTS freyja_messages (id BIGINT AUTO_INCREMENT PRIMARY KEY, \
         conversation VARCHAR(255) NOT NULL, message LONGTEXT NOT NULL, \
         INDEX freyja_messages_by_conversation (conversation, id))",
        "CREATE TABLE IF NOT EXISTS freyja_state (conversation VARCHAR(255) NOT NULL, \
         name VARCHAR(255) NOT NULL, value LONGTEXT NOT NULL, PRIMARY KEY (conversation, name))",
    ],
    p1 = "?",
    p2 = "?",
    upsert = "INSERT INTO freyja_state (conversation, name, value) VALUES (?, ?, ?) \
              ON DUPLICATE KEY UPDATE value = VALUES(value)",
);
