//! Time and memory of in-memory retrieval, with no network and no key.
//!
//! `cargo bench --bench retrieval`. Each line prints the time per search, the
//! allocations per search, and the peak memory a search adds. Numbers move
//! with the machine and its load, so compare runs on one machine.

use freyja::testing::HashEmbedder;
use freyja::{Document, InMemoryVectors, Index, VectorStore};
use serde_json::json;
use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

/// Counts allocations and the bytes held, to report memory as well as time.
struct Counting;

static ALLOCATIONS: AtomicUsize = AtomicUsize::new(0);
static HELD: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: forwards every call to the system allocator unchanged, and only
// updates counters around it.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Relaxed);
        let held = HELD.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(held, Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        HELD.fetch_sub(layout.size(), Relaxed);
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Relaxed);
        if size > layout.size() {
            let held = HELD.fetch_add(size - layout.size(), Relaxed) + size - layout.size();
            PEAK.fetch_max(held, Relaxed);
        } else {
            HELD.fetch_sub(layout.size() - size, Relaxed);
        }
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const TEXTS: usize = 50_000;
const DIMENSIONS: usize = 384;
const WORDS: [&str; 20] = [
    "refund", "shipping", "canada", "error", "disk", "router", "invoice", "policy", "account",
    "password", "login", "billing", "order", "return", "warranty", "battery", "screen", "update",
    "install", "network",
];

/// A fixed vector per seed, the same on every run.
fn vector(seed: usize) -> Vec<f32> {
    (0..DIMENSIONS)
        .map(|at| ((seed * 31 + at * 17) % 97) as f32 / 97.0 - 0.5)
        .collect()
}

/// A chunk of thirty common words and one word only it holds, with two
/// metadata keys, as a store of small chunks holds.
fn document(seed: usize) -> Document {
    let words: Vec<&str> = (0..30)
        .map(|at| WORDS[(seed * 7 + at * 13 + at * at) % WORDS.len()])
        .collect();
    Document::new(format!("{} code{seed}", words.join(" "))).metadata(json!({
        "source": format!("doc{}.md", seed % 50),
        "user": if seed.is_multiple_of(2) { "ana" } else { "bo" },
    }))
}

fn entries() -> Vec<(Document, Vec<f32>)> {
    (0..TEXTS)
        .map(|seed| (document(seed), vector(seed)))
        .collect()
}

/// Runs `search` once to warm up, then `runs` times, and prints the mean.
async fn measure<F: Future<Output = ()>>(label: &str, runs: u32, search: impl Fn() -> F) {
    search().await;
    let before = HELD.load(Relaxed);
    PEAK.store(before, Relaxed);
    let allocations = ALLOCATIONS.load(Relaxed);
    let started = Instant::now();
    for _ in 0..runs {
        search().await;
    }
    let time = started.elapsed() / runs;
    let allocations = (ALLOCATIONS.load(Relaxed) - allocations) / runs as usize;
    let peak = (PEAK.load(Relaxed) - before) as f64 / 1024.0;
    println!("{label:<40} {time:>11.2?}  {allocations:>7} allocations  peak +{peak:>8.1} KiB");
}

/// Fills a store and prints the memory it holds.
async fn filled(label: &str, store: InMemoryVectors) -> InMemoryVectors {
    // Before the entries are made, since the store takes them and frees
    // what it does not keep.
    let before = HELD.load(Relaxed);
    store.insert(entries()).await.expect("insert");
    let held = (HELD.load(Relaxed) - before) as f64 / (1024.0 * 1024.0);
    println!("{label:<40} holds {held:.1} MiB");
    store
}

#[tokio::main]
async fn main() {
    println!("{TEXTS} texts of {DIMENSIONS} numbers, k = 5\n");
    let query = vector(7);
    let ana = json!({"user": "ana"});

    let store = filled("InMemoryVectors::new", InMemoryVectors::new()).await;
    measure("search", 20, || async {
        black_box(store.search(&query, 5).await.unwrap());
    })
    .await;
    measure("search_filtered, half match", 20, || async {
        black_box(store.search_filtered(&query, 5, &ana).await.unwrap());
    })
    .await;

    let started = Instant::now();
    let before = HELD.load(Relaxed);
    store.search_text("warm", 1, None).await.unwrap();
    println!(
        "{:<40} {:>11.2?}  builds the word index, +{:.1} MiB",
        "first search_text",
        started.elapsed(),
        (HELD.load(Relaxed) - before) as f64 / (1024.0 * 1024.0)
    );
    measure("search_text, a rare word", 20, || async {
        black_box(store.search_text("code4242", 5, None).await.unwrap());
    })
    .await;
    measure("search_text, two words in every text", 20, || async {
        black_box(store.search_text("refund battery", 5, None).await.unwrap());
    })
    .await;
    measure("search_text filtered, half match", 20, || async {
        black_box(
            store
                .search_text("refund battery", 5, Some(&ana))
                .await
                .unwrap(),
        );
    })
    .await;

    let index = Index::with_store(HashEmbedder, "hash", store).dimensions(DIMENSIONS as u32);
    measure("Index::search, local embedder", 20, || async {
        black_box(index.search("refund battery code4242", 5).await.unwrap());
    })
    .await;
    measure("Index::search_hybrid, local embedder", 20, || async {
        black_box(
            index
                .search_hybrid("refund battery code4242", 5)
                .await
                .unwrap(),
        );
    })
    .await;
    drop(index);

    println!();
    let quantized = filled("InMemoryVectors::quantized", InMemoryVectors::quantized()).await;
    measure("search", 20, || async {
        black_box(quantized.search(&query, 5).await.unwrap());
    })
    .await;
}
