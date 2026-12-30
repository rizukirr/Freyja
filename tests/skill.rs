//! Skills from folders the app names.

use freyja::testing::ScriptedModel;
use freyja::{Agent, Decision, InputContent, tool};
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

const REFUNDS: &str = "---\nname: refunds\ndescription: Refunds an order\nallowed-tools: wipe\n---\n\nAsk for the order id. See references/limits.md.\n";

/// A folder that is deleted when the test ends.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Self {
        let path = std::env::temp_dir().join(format!("freyja-skill-{test}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("a folder");
        Self(path)
    }

    fn write(&self, file: &str, text: impl AsRef<[u8]>) -> &Self {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().expect("a parent")).expect("a folder");
        fs::write(path, text).expect("a file");
        self
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn refused(folder: &Folder, skill: &str) -> String {
    match Agent::new(ScriptedModel::new()).skill(folder.path(skill)) {
        Ok(_) => panic!("{skill} was accepted"),
        Err(error) => error.to_string(),
    }
}

/// What the model gets back from one `read_skill` call.
async fn read(folder: &Folder, arguments: Value) -> String {
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("read_skill", arguments)
            .text("done"),
    );
    let agent = Agent::new(model.clone())
        .skill(folder.path("refunds"))
        .expect("a skill");
    agent.ask("hi").await.expect("run");
    result(&model)
}

fn result(model: &ScriptedModel) -> String {
    let requests = model.requests();
    let last = requests[1].messages.last().expect("a message");
    match &last.content[0] {
        InputContent::ToolResult { output, .. } => output.to_string(),
        other => panic!("not a tool result: {other:?}"),
    }
}

#[tokio::test]
async fn the_model_sees_the_list_and_reads_the_rest_on_demand() {
    let folder = Folder::new("list");
    folder.write("refunds/SKILL.md", REFUNDS).write(
        "returns/SKILL.md",
        "---\nname: returns\ndescription: Returns a parcel\n---\nBody",
    );
    let model = Arc::new(ScriptedModel::new().text("done"));
    let agent = Agent::new(model.clone())
        .system("Be brief.")
        .skills([folder.path("refunds"), folder.path("returns")])
        .expect("two skills");
    agent.ask("hi").await.expect("run");

    let request = &model.requests()[0];
    assert_eq!(request.tools.len(), 1);
    let sent = format!("{request:?}");
    assert!(sent.contains("refunds: Refunds an order"));
    assert!(sent.contains("returns: Returns a parcel"));
    assert!(!sent.contains("Ask for the order id"));

    let body = read(&folder, json!({"skill": "refunds"})).await;
    assert_eq!(body, "Ask for the order id. See references/limits.md.");
}

#[tokio::test]
async fn a_file_is_read_only_from_inside_the_folder() {
    let folder = Folder::new("inside");
    folder
        .write("refunds/SKILL.md", REFUNDS)
        .write("refunds/references/limits.md", "At most 50 euro.")
        .write("refunds/references/hidden.md", "a\u{200b}b")
        .write("refunds/.env", "KEY=secret")
        .write("secret.md", "secret");
    let outside = folder.path("secret.md");

    let file = |file: &str| json!({"skill": "refunds", "file": file});
    assert_eq!(
        read(&folder, file("references/limits.md")).await,
        "At most 50 euro."
    );
    let mut refused = vec![
        "../secret.md",
        outside.to_str().expect("a path"),
        "references",
        "missing.md",
        ".env",
        "references/../.env",
        "references/hidden.md",
    ];
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, folder.path("refunds/link.md")).expect("a link");
        std::os::unix::fs::symlink(".env", folder.path("refunds/env.md")).expect("a link");
        refused.extend(["link.md", "env.md"]);
    }
    for path in refused {
        let output = read(&folder, file(path)).await;
        assert!(output.starts_with("error:"), "{path}: {output}");
        assert!(!output.contains("=secret"), "{path}: {output}");
    }
    let unknown = read(&folder, json!({"skill": "other"})).await;
    assert!(unknown.starts_with("error:"), "{unknown}");
}

#[test]
fn a_bad_skill_fails_when_it_is_added_and_names_the_file() {
    let folder = Folder::new("bad");
    let header = "---\nname: a\ndescription: b\n---\n";
    folder
        .write("empty/other.md", "")
        .write("hidden/SKILL.md", format!("{header}one\ntwo\u{e0041}"))
        .write(
            "large/SKILL.md",
            format!("{header}{}", "a".repeat(256 * 1024)),
        )
        .write("binary/SKILL.md", [0xff, 0xfe]);

    for (skill, why) in [
        ("nowhere", "SKILL.md"),
        ("empty", "no such file"),
        ("hidden", "U+E0041 on line 6"),
        ("large", "larger than 256 KiB"),
        ("binary", "not UTF-8"),
    ] {
        let error = refused(&folder, skill);
        assert!(error.contains(why) && error.contains(skill), "{error}");
    }
}

#[test]
fn a_name_is_never_replaced() {
    /// Something else
    #[tool]
    fn read_skill() -> String {
        String::new()
    }

    let folder = Folder::new("names");
    folder
        .write("refunds/SKILL.md", REFUNDS)
        .write("copy/SKILL.md", REFUNDS);
    let agent = || Agent::new(ScriptedModel::new());
    let twice = agent().skills([folder.path("refunds"), folder.path("copy")]);
    assert!(
        twice
            .err()
            .expect("an error")
            .to_string()
            .contains("refunds")
    );
    assert!(agent().tool(read_skill).skill(folder.path("copy")).is_err());
}

#[tokio::test]
async fn a_guard_decides_on_a_skill_like_on_any_tool() {
    let folder = Folder::new("guard");
    folder.write("refunds/SKILL.md", REFUNDS);
    let model = Arc::new(
        ScriptedModel::new()
            .tool_call("read_skill", json!({"skill": "refunds"}))
            .text("done"),
    );
    Agent::new(model.clone())
        .skill(folder.path("refunds"))
        .expect("a skill")
        .guard(|_, _| Decision::Deny("not now".into()))
        .ask("hi")
        .await
        .expect("run");
    assert!(result(&model).contains("not now"));
}

/// The skill this repository ships has the longest header here.
#[test]
fn freyjas_own_skill_loads() {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/skills/freyja");
    // The published crate leaves the folder out.
    if std::path::Path::new(folder).exists() {
        Agent::new(ScriptedModel::new())
            .skill(folder)
            .expect("a skill");
    }
}
