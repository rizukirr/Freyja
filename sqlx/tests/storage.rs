//! Each backend against the rules every `Storage` keeps, and the behaviour a
//! database adds: surviving a restart, and keeping conversations apart.

#[cfg(feature = "sqlite")]
mod sqlite {
    use freyja::{Message, Role, Storage};
    use freyja_sqlx::SqliteStorage;
    use serde_json::json;
    use sqlx::SqlitePool;
    use sqlx::sqlite::SqliteConnectOptions;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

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
    async fn keeps_the_storage_rules() {
        let db = Db::new("rules");
        let pool = db.open().await;
        let next = AtomicUsize::new(0);
        freyja::testing::storage_conformance(|| {
            let id = next.fetch_add(1, Ordering::Relaxed);
            SqliteStorage::new(pool.clone(), format!("conversation-{id}"))
        })
        .await;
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

    #[tokio::test]
    async fn conversations_do_not_see_each_other() {
        let db = Db::new("apart");
        let pool = db.open().await;
        let mut a = SqliteStorage::new(pool.clone(), "a");
        let mut b = SqliteStorage::new(pool.clone(), "b");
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
    }

    #[tokio::test]
    async fn migrate_runs_twice() {
        let db = Db::new("migrate");
        let pool = db.open().await;
        SqliteStorage::migrate(&pool).await.unwrap();
    }

    #[tokio::test]
    async fn order_holds_across_appends() {
        let db = Db::new("order");
        let mut storage = SqliteStorage::new(db.open().await, "chat");
        let turns: Vec<Message> = (0..50)
            .map(|i| Message::text(Role::User, i.to_string()))
            .collect();
        for turn in &turns {
            storage.append(vec![turn.clone()]).await.unwrap();
        }
        assert_eq!(storage.load().await.unwrap(), turns);
    }
}

/// Runs only when `DATABASE_URL` names a Postgres database, so CI needs no
/// server. Each run uses fresh conversation ids, so the database can be
/// reused.
#[cfg(feature = "postgres")]
#[tokio::test]
async fn postgres_keeps_the_storage_rules() {
    use freyja_sqlx::PgStorage;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL is not set, skipping Postgres");
        return;
    };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    PgStorage::migrate(&pool).await.unwrap();
    PgStorage::migrate(&pool).await.unwrap();
    let run = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let next = AtomicUsize::new(0);
    freyja::testing::storage_conformance(|| {
        let id = next.fetch_add(1, Ordering::Relaxed);
        PgStorage::new(pool.clone(), format!("conformance-{run}-{id}"))
    })
    .await;
}
