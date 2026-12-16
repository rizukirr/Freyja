//! The rules every `Storage` backend must keep, as one check.

use crate::{Message, Role, Storage, VectorStore};
use serde_json::json;

/// Checks that a [`Storage`] honours the rules the trait documents.
///
/// `make` returns a new, empty backend each time it is called. Run it from
/// the backend crate's own tests, under any async runtime:
///
/// ```
/// # async fn run() {
/// freyja::testing::storage_conformance(freyja::InMemoryStorage::new).await;
/// # }
/// ```
///
/// # Panics
///
/// On the first broken rule, with a message naming it.
pub async fn storage_conformance<S: Storage>(mut make: impl FnMut() -> S) {
    let first = || {
        vec![
            Message::text(Role::User, "one"),
            Message::text(Role::Assistant, "two"),
        ]
    };
    let second = || vec![Message::text(Role::User, "three")];

    let mut storage = make();
    assert!(
        storage
            .load()
            .await
            .expect("load a new conversation")
            .is_empty(),
        "a new backend must load an empty conversation"
    );

    storage.append(first()).await.expect("append");
    storage.append(second()).await.expect("append");
    let mut expected = first();
    expected.extend(second());
    assert_eq!(
        storage.load().await.expect("load"),
        expected,
        "load must return every appended message, oldest first"
    );

    storage
        .clear()
        .await
        .expect("clear a conversation that holds messages");
    assert!(
        storage.load().await.expect("load after clear").is_empty(),
        "clear must empty the conversation"
    );
    storage
        .clear()
        .await
        .expect("clear must succeed on an empty conversation");

    let mut storage = make();
    storage
        .set_state("conformance", json!(1))
        .await
        .expect("set state");
    if storage
        .state("conformance")
        .await
        .expect("read state")
        .is_some()
    {
        storage
            .set_state("conformance", json!(2))
            .await
            .expect("set state");
        assert_eq!(
            storage.state("conformance").await.expect("read state"),
            Some(json!(2)),
            "state must return the latest value set"
        );
        assert_eq!(
            storage.state("unset").await.expect("read state"),
            None,
            "a key never set must read as None"
        );
        storage.clear().await.expect("clear");
        assert_eq!(
            storage.state("conformance").await.expect("read state"),
            None,
            "clear must remove state"
        );
    }
}

/// Checks that a [`VectorStore`] honours the rules the trait documents.
///
/// `make` returns a new, empty store each time it is called, holding vectors
/// of 3 numbers. Run it from the store crate's own tests, under any async
/// runtime:
///
/// ```
/// # async fn run() {
/// freyja::testing::vector_store_conformance(freyja::InMemoryVectors::new).await;
/// # }
/// ```
///
/// # Panics
///
/// On the first broken rule, with a message naming it.
pub async fn vector_store_conformance<S: VectorStore>(mut make: impl FnMut() -> S) {
    let store = make();
    assert_eq!(
        store.len().await.expect("len of a new store"),
        0,
        "a new store must be empty"
    );
    assert!(
        store
            .search(&[1.0, 0.0, 0.0], 3)
            .await
            .expect("search a new store")
            .is_empty(),
        "a new store must find nothing"
    );

    store
        .insert(vec![
            ("east".into(), vec![1.0, 0.0, 0.0]),
            ("north".into(), vec![0.0, 1.0, 0.0]),
            ("northeast".into(), vec![1.0, 1.0, 0.0]),
        ])
        .await
        .expect("insert");
    store
        .insert(vec![("west".into(), vec![-1.0, 0.0, 0.0])])
        .await
        .expect("insert");
    assert_eq!(
        store.len().await.expect("len"),
        4,
        "len must count every inserted text"
    );

    let hits = store.search(&[2.0, 0.0, 0.0], 2).await.expect("search");
    let texts: Vec<&str> = hits.iter().map(|hit| hit.text.as_str()).collect();
    assert_eq!(
        texts,
        ["east", "northeast"],
        "search must return the k nearest texts, nearest first"
    );
    assert!(
        (hits[0].score - 1.0).abs() < 1e-4,
        "the score must be cosine similarity, so the same direction scores 1.0, got {}",
        hits[0].score
    );
    assert!(
        (hits[1].score - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-4,
        "the score must be cosine similarity, so 45 degrees scores 0.707, got {}",
        hits[1].score
    );

    let all = store.search(&[1.0, 0.0, 0.0], 10).await.expect("search");
    assert_eq!(all.len(), 4, "a k past the count must return every text");
    assert!(
        all.windows(2).all(|pair| pair[0].score >= pair[1].score),
        "hits must be ordered nearest first"
    );
    assert_eq!(all[3].text, "west", "the opposite direction must come last");
    assert!(
        (all[3].score + 1.0).abs() < 1e-4,
        "the opposite direction must score -1.0, got {}",
        all[3].score
    );

    for hit in &all {
        assert_eq!(
            hit.metadata,
            serde_json::json!({}),
            "a text inserted without metadata must come back with an empty object"
        );
    }

    let other = make();
    assert_eq!(
        other.len().await.expect("len of a second store"),
        0,
        "each store from make must start empty"
    );

    // Metadata comes back exactly as inserted, and with its own text, even
    // when two texts are the same.
    let tagged = make();
    let first = serde_json::json!({
        "source": "handbook.md",
        "page": 4,
        "tags": ["refunds", "billing"],
        "author": {"name": "Zoë", "team": null},
    });
    let second = serde_json::json!({"source": "faq.md"});
    tagged
        .insert(vec![
            (
                crate::Document::new("same text").metadata(first.clone()),
                vec![1.0, 0.0, 0.0],
            ),
            (
                crate::Document::new("same text").metadata(second.clone()),
                vec![0.0, 1.0, 0.0],
            ),
        ])
        .await
        .expect("insert with metadata");
    let hits = tagged.search(&[1.0, 0.0, 0.0], 2).await.expect("search");
    assert_eq!(
        hits[0].metadata, first,
        "metadata must come back unchanged: nested objects, arrays, numbers, null and unicode"
    );
    assert_eq!(
        hits[1].metadata, second,
        "each text must keep its own metadata, even when two texts are the same"
    );
}

/// Checks that a [`VectorStore`] searches by keyword the way
/// [`VectorStore::search_text`] documents, for a store that implements it.
///
/// `make` returns a new, empty store each time it is called, holding vectors
/// of 3 numbers, as for [`vector_store_conformance`]:
///
/// ```
/// # async fn run() {
/// freyja::testing::keyword_search_conformance(freyja::InMemoryVectors::new).await;
/// # }
/// ```
///
/// # Panics
///
/// On the first broken rule, with a message naming it.
pub async fn keyword_search_conformance<S: VectorStore>(mut make: impl FnMut() -> S) {
    let texts = |hits: &[crate::Hit]| {
        let mut texts: Vec<String> = hits.iter().map(|hit| hit.text.clone()).collect();
        texts.sort();
        texts
    };
    let store = make();
    assert!(
        store
            .search_text("refund", 5, None)
            .await
            .expect("search a new store by keyword")
            .is_empty(),
        "a new store must find nothing"
    );

    let error = json!({"source": "errors.md", "code": 1042});
    store
        .insert(vec![
            (
                crate::Document::new("The refund policy").metadata(json!({"source": "policy.md"})),
                vec![1.0, 0.0, 0.0],
            ),
            (
                crate::Document::new("Error E1042: the disk is full").metadata(error.clone()),
                vec![0.0, 1.0, 0.0],
            ),
            (
                crate::Document::new("Refund, refund, refund")
                    .metadata(json!({"source": "faq.md"})),
                vec![0.0, 0.0, 1.0],
            ),
        ])
        .await
        .expect("insert");

    let found = store
        .search_text("e1042", 5, None)
        .await
        .expect("search by keyword");
    assert_eq!(
        texts(&found),
        ["Error E1042: the disk is full"],
        "a word must find the texts holding it, and only those"
    );
    assert_eq!(
        found[0].metadata, error,
        "metadata must come back unchanged"
    );

    let found = store
        .search_text("REFUND", 5, None)
        .await
        .expect("search by keyword");
    assert_eq!(
        texts(&found),
        ["Refund, refund, refund", "The refund policy"],
        "a word must match whatever its case"
    );
    assert!(
        found.windows(2).all(|pair| pair[0].score >= pair[1].score),
        "hits must come best first"
    );

    let found = store
        .search_text("refund e1042", 5, None)
        .await
        .expect("search by keyword");
    assert_eq!(
        found.len(),
        3,
        "a text holding any word of the query must match"
    );
    assert_eq!(
        store
            .search_text("refund e1042", 1, None)
            .await
            .expect("search by keyword")
            .len(),
        1,
        "a search must return at most k"
    );
    assert!(
        store
            .search_text("?!", 5, None)
            .await
            .expect("search with no words")
            .is_empty(),
        "a query with no words must find nothing"
    );

    let faq = json!({"source": "faq.md"});
    let found = store
        .search_text("refund", 5, Some(&faq))
        .await
        .expect("filtered keyword search");
    assert_eq!(
        texts(&found),
        ["Refund, refund, refund"],
        "a filter must keep only matching texts"
    );
    assert!(
        store
            .search_text("refund", 5, Some(&json!({})))
            .await
            .is_err(),
        "an empty filter must be refused"
    );

    store
        .insert(vec![(
            crate::Document::new("A late refund"),
            vec![1.0, 0.0, 0.0],
        )])
        .await
        .expect("insert after a search");
    assert_eq!(
        store
            .search_text("late", 5, None)
            .await
            .expect("search by keyword")
            .len(),
        1,
        "a text inserted after a search must be found"
    );
}
