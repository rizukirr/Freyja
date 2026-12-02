//! `Cassette` records a run when its file is missing and replays it after.

use freyja::testing::{Cassette, ScriptedModel};
use freyja::{Agent, Error};
use std::sync::atomic::{AtomicUsize, Ordering};

fn file(name: &str) -> std::path::PathBuf {
    std::env::temp_dir()
        .join(format!("freyja-cassette-{}", std::process::id()))
        .join(format!("{name}.jsonl"))
}

// One test, because it sets and clears CI, which every case reads.
#[tokio::test]
async fn records_once_then_replays_and_never_records_in_ci() {
    let path = file("greeting");
    std::fs::remove_file(&path).ok();
    let made = AtomicUsize::new(0);
    let make = || {
        made.fetch_add(1, Ordering::SeqCst);
        Ok::<_, Error>(ScriptedModel::new().text("hi"))
    };
    let ci = std::env::var_os("CI");
    // SAFETY: this test binary runs no other test that reads CI.
    unsafe { std::env::remove_var("CI") };

    // The first run records, creating the folder.
    let cassette = Cassette::new(&path, make).unwrap();
    assert!(cassette.is_recording());
    assert_eq!(Agent::new(cassette).ask("hi").await.unwrap().answer, "hi");
    assert!(path.exists());

    // Later runs replay and never make the real model.
    let cassette = Cassette::new(&path, make).unwrap();
    assert!(!cassette.is_recording());
    assert_eq!(Agent::new(cassette).ask("hi").await.unwrap().answer, "hi");
    assert_eq!(made.load(Ordering::SeqCst), 1);

    // In CI a missing recording is an error, not a paid call.
    unsafe { std::env::set_var("CI", "true") };
    let missing = file("missing");
    let error = Cassette::new(&missing, make).unwrap_err().to_string();
    assert!(error.contains("CI is set"), "{error}");
    assert_eq!(made.load(Ordering::SeqCst), 1);
    // A recording that exists still replays in CI.
    assert!(!Cassette::new(&path, make).unwrap().is_recording());

    match ci {
        Some(value) => unsafe { std::env::set_var("CI", value) },
        None => unsafe { std::env::remove_var("CI") },
    }
    std::fs::remove_dir_all(path.parent().unwrap()).ok();
}
