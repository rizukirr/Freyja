//! `PgVectorStore` against the rules every `VectorStore` keeps, and what a
//! shared table adds. Runs when `POSTGRES_URL` names a Postgres with
//! pgvector 0.8 or later, and skips otherwise, so CI needs no server.

#![cfg(feature = "pgvector")]

use freyja::{Document, VectorStore};
use freyja_sqlx::PgVectorStore;
use sqlx::PgPool;
use std::sync::atomic::{AtomicUsize, Ordering};

/// A prefix no earlier run used, so a database can be reused between runs.
fn run_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{nanos}-{}", std::process::id())
}

async fn pool() -> Option<PgPool> {
    let Ok(url) = std::env::var("POSTGRES_URL") else {
        eprintln!("POSTGRES_URL is not set, skipping pgvector");
        return None;
    };
    let pool = PgPool::connect(&url).await.unwrap();
    PgVectorStore::migrate(&pool, 3).await.unwrap();
    Some(pool)
}

#[tokio::test]
async fn keeps_the_vector_store_rules() {
    let Some(pool) = pool().await else { return };
    let run = run_id();
    let next = AtomicUsize::new(0);
    freyja::testing::vector_store_conformance(|| {
        let id = next.fetch_add(1, Ordering::Relaxed);
        PgVectorStore::new(pool.clone(), format!("{run}-rules-{id}"))
    })
    .await;
}

#[tokio::test]
async fn a_collection_survives_a_restart() {
    let Some(pool) = pool().await else { return };
    let collection = format!("{}-restart", run_id());
    PgVectorStore::new(pool.clone(), &collection)
        .insert(vec![("east".into(), vec![1.0, 0.0, 0.0])])
        .await
        .unwrap();
    pool.close().await;

    let pool = self::pool().await.unwrap();
    let store = PgVectorStore::new(pool, &collection);
    let hits = store.search(&[1.0, 0.0, 0.0], 1).await.unwrap();
    assert_eq!(hits[0].text, "east");
}

#[tokio::test]
async fn collections_do_not_see_each_other() {
    let Some(pool) = pool().await else { return };
    let run = run_id();
    let mine = PgVectorStore::new(pool.clone(), format!("{run}-mine"));
    let theirs = PgVectorStore::new(pool.clone(), format!("{run}-theirs"));

    // Many vectors elsewhere sit nearer the query than any of mine, so a
    // search that filtered after a plain index scan would come back short.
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
async fn migrate_refuses_another_size() {
    let Some(pool) = pool().await else { return };
    let error = PgVectorStore::migrate(&pool, 4).await.unwrap_err();
    assert!(
        error.to_string().contains("3 numbers, not 4"),
        "unexpected error: {error}"
    );
}

/// A new, empty database on the `POSTGRES_URL` server, since a race between
/// migrations only shows before the tables exist.
async fn fresh_database(name: &str) -> Option<String> {
    let url = std::env::var("POSTGRES_URL").ok()?;
    let admin = PgPool::connect(&url).await.unwrap();
    let database = format!("freyja_{name}_{}", run_id().replace('-', "_"));
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {database}")))
        .execute(&admin)
        .await
        .unwrap();
    let (server, _) = url.rsplit_once('/').unwrap();
    Some(format!("{server}/{database}"))
}

#[tokio::test]
async fn migrate_is_safe_to_run_at_once() {
    let Some(url) = fresh_database("vectors").await else {
        return;
    };
    let pool = PgPool::connect(&url).await.unwrap();
    let mut runs = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let pool = pool.clone();
        runs.spawn(async move { PgVectorStore::migrate(&pool, 3).await });
    }
    while let Some(run) = runs.join_next().await {
        run.unwrap().unwrap();
    }
}

#[tokio::test]
async fn conversation_migrate_is_safe_to_run_at_once() {
    let Some(url) = fresh_database("messages").await else {
        return;
    };
    let pool = PgPool::connect(&url).await.unwrap();
    let mut runs = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let pool = pool.clone();
        runs.spawn(async move { freyja_sqlx::PgStorage::migrate(&pool).await });
    }
    while let Some(run) = runs.join_next().await {
        run.unwrap().unwrap();
    }
}

#[tokio::test]
async fn delete_matches_metadata_within_one_collection() {
    let Some(pool) = pool().await else { return };
    let run = run_id();
    let mine = PgVectorStore::new(pool.clone(), format!("{run}-delete-mine"));
    let other = PgVectorStore::new(pool.clone(), format!("{run}-delete-other"));
    let entries = || {
        vec![
            (
                Document::new("one").metadata(serde_json::json!({"source": "a"})),
                vec![1.0, 0.0, 0.0],
            ),
            (
                Document::new("two").metadata(serde_json::json!({"source": "a", "page": 2})),
                vec![0.0, 1.0, 0.0],
            ),
            (
                Document::new("three").metadata(serde_json::json!({"source": "b"})),
                vec![0.0, 0.0, 1.0],
            ),
        ]
    };
    mine.insert(entries()).await.unwrap();
    other.insert(entries()).await.unwrap();

    let deleted = mine
        .delete(&serde_json::json!({"source": "a", "page": 2}))
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    let deleted = mine
        .delete(&serde_json::json!({"source": "a"}))
        .await
        .unwrap();
    assert_eq!(deleted, 1);
    assert_eq!(mine.len().await.unwrap(), 1);
    assert_eq!(other.len().await.unwrap(), 3);
    assert!(mine.delete(&serde_json::json!({})).await.is_err());
}

#[tokio::test]
async fn search_filtered_matches_metadata_within_one_collection() {
    use serde_json::json;
    let Some(pool) = pool().await else { return };
    let run = run_id();
    let mine = PgVectorStore::new(pool.clone(), format!("{run}-filter-mine"));
    let other = PgVectorStore::new(pool.clone(), format!("{run}-filter-other"));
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
async fn keeps_the_keyword_rules() {
    let Some(pool) = pool().await else { return };
    let run = run_id();
    let next = AtomicUsize::new(0);
    freyja::testing::keyword_search_conformance(|| {
        let id = next.fetch_add(1, Ordering::Relaxed);
        PgVectorStore::new(pool.clone(), format!("{run}-words-{id}"))
    })
    .await;
}

#[tokio::test]
async fn a_keyword_search_uses_the_word_index() {
    let Some(pool) = pool().await else { return };
    // With sequential scans off and no other index on the words, a plan
    // naming the index proves a search on them can use it.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let plan: Vec<String> = sqlx::query_scalar(
        "EXPLAIN SELECT id FROM freyja_vectors, to_tsquery('simple', 'refund') q \
         WHERE words @@ q",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert!(
        plan.iter()
            .any(|line| line.contains("freyja_vectors_by_words")),
        "{plan:#?}"
    );
}
