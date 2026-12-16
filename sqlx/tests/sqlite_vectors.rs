//! `SqliteVectorStore` against the rules every `VectorStore` keeps, and what a
//! shared table adds. Each test opens its own database file, so no server is
//! needed.

#![cfg(feature = "sqlite")]

use freyja::{Document, VectorStore};
use freyja_sqlx::SqliteVectorStore;
use serde_json::json;
use sqlx::SqlitePool;
use sqlx::sqlite::SqliteConnectOptions;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A new database file, removed when the test's value drops.
struct Db(PathBuf);

impl Db {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "freyja-sqlx-vectors-{}-{name}.db",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        Db(path)
    }

    async fn open(&self) -> SqlitePool {
        let options = SqliteConnectOptions::new()
            .filename(&self.0)
            .create_if_missing(true);
        let pool = SqlitePool::connect_with(options).await.unwrap();
        SqliteVectorStore::migrate(&pool).await.unwrap();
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
async fn keeps_the_vector_store_rules() {
    let db = Db::new("rules");
    let pool = db.open().await;
    let next = AtomicUsize::new(0);
    freyja::testing::vector_store_conformance(|| {
        let id = next.fetch_add(1, Ordering::Relaxed);
        SqliteVectorStore::new(pool.clone(), format!("rules-{id}"))
    })
    .await;
}

#[tokio::test]
async fn a_collection_survives_a_restart() {
    let db = Db::new("restart");
    let pool = db.open().await;
    SqliteVectorStore::new(pool.clone(), "docs")
        .insert(vec![("east".into(), vec![1.0, 0.0, 0.0])])
        .await
        .unwrap();
    pool.close().await;

    let store = SqliteVectorStore::new(db.open().await, "docs");
    let hits = store.search(&[1.0, 0.0, 0.0], 1).await.unwrap();
    assert_eq!(hits[0].text, "east");
}

#[tokio::test]
async fn migrate_is_safe_to_run_twice() {
    let db = Db::new("migrate");
    let pool = db.open().await;
    SqliteVectorStore::migrate(&pool).await.unwrap();
}

#[tokio::test]
async fn collections_do_not_see_each_other() {
    let db = Db::new("collections");
    let pool = db.open().await;
    let mine = SqliteVectorStore::new(pool.clone(), "mine");
    let theirs = SqliteVectorStore::new(pool.clone(), "theirs");

    // Many vectors elsewhere sit nearer the query than any of mine.
    let crowd: Vec<(Document, Vec<f32>)> = (0..2000)
        .map(|i| {
            (
                format!("theirs {i}").into(),
                vec![1.0, (i as f32) * 1e-4, 0.0],
            )
        })
        .collect();
    theirs.insert(crowd).await.unwrap();
    mine.insert(vec![
        ("mine a".into(), vec![0.5, 0.5, 0.0]),
        ("mine b".into(), vec![0.0, 1.0, 0.0]),
        ("mine c".into(), vec![0.0, 0.0, 1.0]),
    ])
    .await
    .unwrap();

    let hits = mine.search(&[1.0, 0.0, 0.0], 3).await.unwrap();
    let texts: Vec<&str> = hits.iter().map(|hit| hit.text.as_str()).collect();
    assert_eq!(texts, ["mine a", "mine b", "mine c"]);

    mine.clear().await.unwrap();
    assert_eq!(mine.len().await.unwrap(), 0);
    assert_eq!(theirs.len().await.unwrap(), 2000);
}

#[tokio::test]
async fn search_finds_the_nearest_across_many_pages() {
    let db = Db::new("pages");
    let pool = db.open().await;
    let store = SqliteVectorStore::new(pool, "docs");
    // More rows than one page holds, with the nearest inserted last, so a
    // search that stopped after the first page would miss it.
    let mut entries: Vec<(Document, Vec<f32>)> = (0..2500)
        .map(|i| (format!("far {i}").into(), vec![0.0, 1.0, (i as f32) * 1e-4]))
        .collect();
    entries.push(("near".into(), vec![1.0, 0.0, 0.0]));
    entries.push(("nearly".into(), vec![1.0, 0.1, 0.0]));
    store.insert(entries).await.unwrap();

    let hits = store.search(&[1.0, 0.0, 0.0], 2).await.unwrap();
    let texts: Vec<&str> = hits.iter().map(|hit| hit.text.as_str()).collect();
    assert_eq!(texts, ["near", "nearly"]);
}

#[tokio::test]
async fn delete_matches_metadata_within_one_collection() {
    let db = Db::new("delete");
    let pool = db.open().await;
    let mine = SqliteVectorStore::new(pool.clone(), "mine");
    let other = SqliteVectorStore::new(pool.clone(), "other");
    let entries = || {
        vec![
            (
                Document::new("one").metadata(json!({"source": "a"})),
                vec![1.0, 0.0, 0.0],
            ),
            (
                Document::new("two").metadata(json!({"source": "a", "page": 2})),
                vec![0.0, 1.0, 0.0],
            ),
            (
                Document::new("three").metadata(json!({"source": "b"})),
                vec![0.0, 0.0, 1.0],
            ),
        ]
    };
    mine.insert(entries()).await.unwrap();
    other.insert(entries()).await.unwrap();

    let deleted = mine
        .delete(&json!({"source": "a", "page": 2}))
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    let deleted = mine.delete(&json!({"source": "a"})).await.unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(mine.len().await.unwrap(), 1);
    assert_eq!(other.len().await.unwrap(), 3);
    assert!(mine.delete(&json!({})).await.is_err());
    assert!(mine.delete(&json!("a")).await.is_err());
}

#[tokio::test]
async fn search_filtered_matches_metadata_within_one_collection() {
    let db = Db::new("filter");
    let pool = db.open().await;
    let mine = SqliteVectorStore::new(pool.clone(), "mine");
    let other = SqliteVectorStore::new(pool.clone(), "other");
    let entry = |text: &str, user: &str, vector: Vec<f32>| {
        (Document::new(text).metadata(json!({"user": user})), vector)
    };
    mine.insert(vec![
        entry("bo near", "bo", vec![1.0, 0.0, 0.0]),
        entry("ana far", "ana", vec![0.0, 1.0, 0.0]),
        entry("ana near", "ana", vec![1.0, 0.1, 0.0]),
    ])
    .await
    .unwrap();
    other
        .insert(vec![entry("ana elsewhere", "ana", vec![1.0, 0.0, 0.0])])
        .await
        .unwrap();

    let ana = json!({"user": "ana"});
    let hits = mine
        .search_filtered(&[1.0, 0.0, 0.0], 1, &ana)
        .await
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].text, "ana near");
    assert_eq!(hits[0].metadata, ana);

    let hits = mine
        .search_filtered(&[1.0, 0.0, 0.0], 10, &ana)
        .await
        .unwrap();
    let texts: Vec<&str> = hits.iter().map(|hit| hit.text.as_str()).collect();
    assert_eq!(texts, ["ana near", "ana far"]);

    assert!(
        mine.search_filtered(&[1.0, 0.0, 0.0], 1, &json!({}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn equal_scores_come_back_in_insertion_order() {
    let db = Db::new("ties");
    let store = SqliteVectorStore::new(db.open().await, "docs");
    // Enough equal scores that an unstable sort would reorder them.
    let entries: Vec<(Document, Vec<f32>)> = (0..200)
        .map(|i| (format!("same {i}").into(), vec![1.0, 0.0, 0.0]))
        .collect();
    store.insert(entries).await.unwrap();

    let hits = store.search(&[1.0, 0.0, 0.0], 50).await.unwrap();
    let texts: Vec<String> = hits.into_iter().map(|hit| hit.text).collect();
    let expected: Vec<String> = (0..50).map(|i| format!("same {i}")).collect();
    assert_eq!(texts, expected);
}

#[tokio::test]
async fn keeps_the_keyword_rules() {
    let db = Db::new("keywords");
    let pool = db.open().await;
    let mut collection = 0;
    freyja::testing::keyword_search_conformance(|| {
        collection += 1;
        SqliteVectorStore::new(pool.clone(), format!("c{collection}"))
    })
    .await;
}

#[tokio::test]
async fn migrate_indexes_texts_stored_before_it_and_runs_twice() {
    let db = Db::new("fts-upgrade");
    let pool = db.open().await;
    // A database made before the full-text index existed.
    sqlx::query("DROP TABLE freyja_vectors_text")
        .execute(&pool)
        .await
        .unwrap();
    for trigger in ["insert", "delete", "update"] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "DROP TRIGGER freyja_vectors_text_{trigger}"
        )))
        .execute(&pool)
        .await
        .unwrap();
    }
    let store = SqliteVectorStore::new(pool.clone(), "docs");
    store
        .insert(vec![(
            Document::new("Error E1042 means the disk is full"),
            vec![1.0, 0.0, 0.0],
        )])
        .await
        .unwrap();

    SqliteVectorStore::migrate(&pool).await.unwrap();
    SqliteVectorStore::migrate(&pool).await.unwrap();
    let found = store.search_text("e1042", 5, None).await.unwrap();
    assert_eq!(
        found.len(),
        1,
        "a text stored before the index must be found once"
    );

    store.clear().await.unwrap();
    assert!(
        store
            .search_text("e1042", 5, None)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_filtered_keyword_search_reads_past_the_first_page() {
    let db = Db::new("fts-pages");
    let store = SqliteVectorStore::new(db.open().await, "docs");
    // More matching texts than a page, with the only one Ana may see last.
    let mut entries: Vec<(Document, Vec<f32>)> = (0..1500)
        .map(|i| {
            (
                Document::new(format!("refund refund {i}"))
                    .metadata(serde_json::json!({"user": "bo"})),
                vec![1.0, 0.0, 0.0],
            )
        })
        .collect();
    entries.push((
        Document::new("a long text that mentions a refund once among many other words")
            .metadata(serde_json::json!({"user": "ana"})),
        vec![1.0, 0.0, 0.0],
    ));
    store.insert(entries).await.unwrap();
    let found = store
        .search_text("refund", 5, Some(&serde_json::json!({"user": "ana"})))
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
}
