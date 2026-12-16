//! Time of SQLite search, by vector and by words, on a file in the temp
//! directory.
//!
//! `cargo bench -p freyja-sqlx --features sqlite --bench sqlite`. Numbers
//! move with the machine, its disk and its load, so compare runs on one
//! machine.

use freyja::{Document, VectorStore};
use freyja_sqlx::SqliteVectorStore;
use serde_json::json;
use std::hint::black_box;
use std::time::Instant;

const TEXTS: usize = 20_000;
const DIMENSIONS: usize = 384;

fn vector(seed: usize) -> Vec<f32> {
    (0..DIMENSIONS)
        .map(|at| ((seed * 31 + at * 17) % 97) as f32 / 97.0 - 0.5)
        .collect()
}

/// Runs `search` once to warm up, then `runs` times, and prints the mean.
async fn measure<F: Future<Output = ()>>(label: &str, runs: u32, search: impl Fn() -> F) {
    search().await;
    let started = Instant::now();
    for _ in 0..runs {
        search().await;
    }
    println!("{label:<40} {:>11.2?}", started.elapsed() / runs);
}

#[tokio::main]
async fn main() {
    let path = std::env::temp_dir().join(format!("freyja-bench-{}.db", std::process::id()));
    let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}?mode=rwc", path.display()))
        .await
        .expect("open the database");
    SqliteVectorStore::migrate(&pool).await.expect("migrate");
    let store = SqliteVectorStore::new(pool.clone(), "bench");

    let entries: Vec<(Document, Vec<f32>)> = (0..TEXTS)
        .map(|seed| {
            let text = format!("chunk {seed}: {}", "lorem ipsum dolor sit amet ".repeat(4));
            let user = if seed.is_multiple_of(2) { "ana" } else { "bo" };
            (
                Document::new(text).metadata(json!({"user": user})),
                vector(seed),
            )
        })
        .collect();
    println!("{TEXTS} texts of {DIMENSIONS} numbers, k = 5\n");
    let started = Instant::now();
    store.insert(entries).await.expect("insert");
    println!("{:<40} {:>11.2?}", "insert, one batch", started.elapsed());

    let query = vector(7);
    let ana = json!({"user": "ana"});
    measure("search", 5, || async {
        black_box(store.search(&query, 5).await.unwrap());
    })
    .await;
    measure("search_filtered, half match", 5, || async {
        black_box(store.search_filtered(&query, 5, &ana).await.unwrap());
    })
    .await;
    measure("search_text, a rare word", 20, || async {
        black_box(store.search_text("4242", 5, None).await.unwrap());
    })
    .await;
    measure("search_text, two words in every text", 5, || async {
        black_box(store.search_text("lorem ipsum", 5, None).await.unwrap());
    })
    .await;
    measure("search_text filtered, half match", 5, || async {
        black_box(
            store
                .search_text("lorem ipsum", 5, Some(&ana))
                .await
                .unwrap(),
        );
    })
    .await;

    pool.close().await;
    for suffix in ["", "-shm", "-wal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}
