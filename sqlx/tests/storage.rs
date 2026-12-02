//! Each backend against the rules every `Storage` keeps, and the behaviour a
//! database adds: keeping conversations apart, order, large messages and
//! surviving a restart.
//!
//! SQLite always runs. Postgres runs when `POSTGRES_URL` is set and MySQL when
//! `MYSQL_URL` is, so CI needs no database server.

#![cfg(any(feature = "postgres", feature = "sqlite", feature = "mysql"))]

use freyja::{Message, Role, Storage};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A prefix no earlier run used, so a database can be reused between runs.
fn run_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{nanos}-{}", std::process::id())
}

/// Every check that holds for any database backend. `make` builds a backend
/// for the conversation id it is given.
async fn database_rules<S: Storage>(make: impl Fn(String) -> S) {
    let run = run_id();
    let next = AtomicUsize::new(0);
    freyja::testing::storage_conformance(|| {
        make(format!(
            "{run}-rules-{}",
            next.fetch_add(1, Ordering::Relaxed)
        ))
    })
    .await;

    // Two conversations in one table do not see each other.
    let mut a = make(format!("{run}-a"));
    let mut b = make(format!("{run}-b"));
    a.append(vec![Message::text(Role::User, "from a")])
        .await
        .unwrap();
    b.append(vec![Message::text(Role::User, "from b")])
        .await
        .unwrap();
    a.set_state("k", json!(1)).await.unwrap();
    b.clear().await.unwrap();
    assert!(b.load().await.unwrap().is_empty());
    assert_eq!(b.state("k").await.unwrap(), None);
    assert_eq!(
        a.load().await.unwrap(),
        vec![Message::text(Role::User, "from a")]
    );
    assert_eq!(a.state("k").await.unwrap(), Some(json!(1)));

    // Order holds across many appends.
    let mut ordered = make(format!("{run}-order"));
    let turns: Vec<Message> = (0..50)
        .map(|i| Message::text(Role::User, i.to_string()))
        .collect();
    for turn in &turns {
        ordered.append(vec![turn.clone()]).await.unwrap();
    }
    assert_eq!(ordered.load().await.unwrap(), turns);

    // A message past 64 KB, such as one carrying an image, is kept whole.
    let mut large = make(format!("{run}-large"));
    let big = vec![Message::text(Role::User, "x".repeat(100_000))];
    large.append(big.clone()).await.unwrap();
    large
        .set_state("big", json!("y".repeat(100_000)))
        .await
        .unwrap();
    assert_eq!(large.load().await.unwrap(), big);
    assert_eq!(
        large.state("big").await.unwrap(),
        Some(json!("y".repeat(100_000)))
    );
}

#[cfg(feature = "sqlite")]
mod sqlite {
    use super::*;
    use freyja_sqlx::SqliteStorage;
    use sqlx::SqlitePool;
    use sqlx::sqlite::SqliteConnectOptions;
    use std::path::PathBuf;

    /// A new database file, removed when the test's value drops.
    struct Db(PathBuf);

    impl Db {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("freyja-sqlx-{}-{name}.db", std::process::id()));
            let _ = std::fs::remove_file(&path);
            Db(path)
        }

        async fn open(&self) -> SqlitePool {
            let options = SqliteConnectOptions::new()
                .filename(&self.0)
                .create_if_missing(true);
            let pool = SqlitePool::connect_with(options).await.unwrap();
            SqliteStorage::migrate(&pool).await.unwrap();
            pool
        }
    }

    impl Drop for Db {
        fn drop(&mut self) {
            for suffix in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
            }
        }
    }

    #[tokio::test]
    async fn keeps_the_database_rules() {
        let db = Db::new("rules");
        let pool = db.open().await;
        SqliteStorage::migrate(&pool).await.unwrap();
        database_rules(|id| SqliteStorage::new(pool.clone(), id)).await;
    }

    #[tokio::test]
    async fn a_conversation_survives_a_restart() {
        let db = Db::new("restart");
        let turns = vec![
            Message::text(Role::User, "hi"),
            Message::text(Role::Assistant, "hi"),
        ];
        {
            let pool = db.open().await;
            let mut storage = SqliteStorage::new(pool.clone(), "chat");
            storage.append(turns.clone()).await.unwrap();
            storage
                .set_state("summary", json!("said hi"))
                .await
                .unwrap();
            pool.close().await;
        }
        let mut storage = SqliteStorage::new(db.open().await, "chat");
        assert_eq!(storage.load().await.unwrap(), turns);
        assert_eq!(
            storage.state("summary").await.unwrap(),
            Some(json!("said hi"))
        );
    }
}

#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_keeps_the_database_rules() {
    use freyja_sqlx::PgStorage;

    let Ok(url) = std::env::var("POSTGRES_URL") else {
        eprintln!("POSTGRES_URL is not set, skipping Postgres");
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    PgStorage::migrate(&pool).await.unwrap();
    PgStorage::migrate(&pool).await.unwrap();
    database_rules(|id| PgStorage::new(pool.clone(), id)).await;
}

#[cfg(feature = "mysql")]
#[tokio::test]
async fn mysql_keeps_the_database_rules() {
    use freyja_sqlx::MySqlStorage;

    let Ok(url) = std::env::var("MYSQL_URL") else {
        eprintln!("MYSQL_URL is not set, skipping MySQL");
        return;
    };
    let pool = sqlx::MySqlPool::connect(&url).await.unwrap();
    MySqlStorage::migrate(&pool).await.unwrap();
    MySqlStorage::migrate(&pool).await.unwrap();
    database_rules(|id| MySqlStorage::new(pool.clone(), id)).await;
}
