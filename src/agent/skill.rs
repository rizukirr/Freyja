//! Skill folders the app names, offered to the model through one tool.

use crate::{Context, InputContent, Message, Role, Tool, ToolDefinition, ToolError, ToolFuture};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use std::fs::File;
use std::io::{Error, ErrorKind, Read, Result};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// The tool every skill is read through.
pub(crate) const TOOL_NAME: &str = "read_skill";

/// The most bytes read from one file of a skill.
const MAX_BYTES: u64 = 256 * 1024;

/// One skill, its `SKILL.md` already read and checked.
#[derive(Debug)]
pub(crate) struct Skill {
    pub(crate) name: String,
    description: String,
    body: String,
    /// The real path of the folder, which every file read stays inside.
    root: PathBuf,
}

impl Skill {
    /// Reads and checks the `SKILL.md` in `folder`.
    pub(crate) fn read(folder: &Path) -> Result<Self> {
        let path = folder.join("SKILL.md");
        let named = |error: Error| Error::new(error.kind(), format!("{}: {error}", path.display()));
        let root = folder.canonicalize().map_err(named)?;
        let text = read_inside(&root, "SKILL.md").map_err(named)?;
        let (name, description, body) = parse(&text).map_err(|why| named(invalid(why)))?;
        Ok(Self {
            name,
            description,
            body,
            root,
        })
    }

    /// How [`Skill::text`] starts. Tells a loaded skill from a refused or
    /// failed read, whose output starts with `denied:` or `error:`.
    fn opening(&self) -> String {
        format!("<skill name=\"{}\">\n", self.name)
    }

    /// The instructions as the model reads them.
    fn text(&self) -> String {
        format!("{}{}\n</skill>", self.opening(), self.body)
    }
}

/// A skill the model has read, and the call that first read it.
pub(crate) struct Loaded {
    skill: Arc<Skill>,
    call_id: String,
}

/// Every `read_skill` result in `messages`: the index of its message, its call
/// id and its output.
pub(crate) fn results(messages: &[Message]) -> Vec<(usize, &str, &str)> {
    // The latest call under an id is the one a result answers, since some
    // servers use an id again on a later turn.
    let mut calls: HashMap<&str, bool> = HashMap::new();
    let mut found = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        for part in message.content.iter() {
            match part {
                InputContent::ToolCall { id, name, .. } => {
                    calls.insert(id, name == TOOL_NAME);
                }
                InputContent::ToolResult { call_id, output }
                    if calls.get(call_id.as_str()) == Some(&true) =>
                {
                    found.push((index, call_id.as_str(), output.as_str()));
                }
                _ => {}
            }
        }
    }
    found
}

/// Adds each of `skills` that `messages` loads and `loaded` does not hold yet,
/// in the order they were read.
pub(crate) fn note(skills: &[Arc<Skill>], messages: &[Message], loaded: &mut Vec<Loaded>) {
    if skills.is_empty() {
        return;
    }
    for (_, call_id, output) in results(messages) {
        let read = skills
            .iter()
            .find(|skill| output.starts_with(&skill.opening()));
        if let Some(skill) = read
            && !loaded.iter().any(|old| old.skill.name == skill.name)
        {
            loaded.push(Loaded {
                skill: skill.clone(),
                call_id: call_id.to_string(),
            });
        }
    }
}

/// The `loaded` skills whose first read is gone from `sent`, as messages that
/// go after the system instruction.
///
/// Older messages go first and stay gone, so a skill that moved here stays
/// here, in the same order, which keeps the start of the prompt the same for
/// the provider's cache.
pub(crate) fn dropped(loaded: &[Loaded], sent: &[Message]) -> Vec<Message> {
    if loaded.is_empty() {
        return Vec::new();
    }
    let present = results(sent);
    loaded
        .iter()
        .filter(|old| {
            !present.iter().any(|(_, call_id, output)| {
                *call_id == old.call_id && output.starts_with(&old.skill.opening())
            })
        })
        .map(|old| {
            Message::text(
                Role::System,
                format!(
                    "You read this skill earlier in the conversation. It still applies.\n\n{}",
                    old.skill.text()
                ),
            )
        })
        .collect()
}

/// Reads a skill, or a file in its folder, when the model asks.
pub(crate) struct ReadSkill(pub(crate) Vec<Arc<Skill>>);

#[derive(Deserialize)]
struct Arguments {
    skill: String,
    file: Option<String>,
}

impl Tool for ReadSkill {
    fn name(&self) -> &str {
        TOOL_NAME
    }

    fn definition(&self) -> ToolDefinition {
        // The list sits in the schema, not in the tool's description, because
        // some providers cap a tool description at 1024 characters.
        let mut list = String::from("The skill to read:");
        for skill in &self.0 {
            list.push_str(&format!("\n- {}: {}", skill.name, skill.description));
        }
        let names: Vec<&str> = self.0.iter().map(|skill| skill.name.as_str()).collect();
        ToolDefinition::new(
            TOOL_NAME,
            "Reads a skill, which is instructions for one kind of task. When a \
             skill matches the task, read it before you start.",
        )
        .parameters(json!({
            "type": "object",
            "properties": {
                "skill": { "type": "string", "enum": names, "description": list },
                "file": {
                    "type": "string",
                    "description": "A file the skill mentions, as a path inside \
                                    its folder. Leave it out to read the skill."
                }
            },
            "required": ["skill"],
            "additionalProperties": false
        }))
        .strict(false)
    }

    fn call<'a>(&'a self, arguments: &'a str, _cx: &'a Context) -> ToolFuture<'a> {
        Box::pin(async move {
            let arguments: Arguments =
                serde_json::from_str(arguments).map_err(ToolError::Arguments)?;
            let skill = self
                .0
                .iter()
                .find(|skill| skill.name == arguments.skill)
                .ok_or_else(|| {
                    ToolError::Execution(format!("no skill named {}", arguments.skill))
                })?;
            match arguments.file.as_deref() {
                None | Some("" | "SKILL.md") => Ok(skill.text()),
                Some(file) => read_inside(&skill.root, file)
                    .map_err(|error| ToolError::Execution(format!("{file}: {error}"))),
            }
        })
    }
}

fn invalid(why: impl Into<String>) -> Error {
    Error::new(ErrorKind::InvalidData, why.into())
}

/// Reads `file` when its real path is inside `root`, which is a real path.
fn read_inside(root: &Path, file: &str) -> Result<String> {
    // One message for a file that is missing, outside or hidden, so an answer
    // says nothing about files outside the folder.
    let missing = || Error::new(ErrorKind::NotFound, "no such file in the skill folder");
    let real = root.join(file).canonicalize().map_err(|_| missing())?;
    let inside = real.strip_prefix(root).map_err(|_| missing())?;
    let hidden = inside.components().any(|part| match part {
        Component::Normal(name) => name.to_string_lossy().starts_with('.'),
        _ => true,
    });
    // Checked before opening, because opening a pipe would wait forever.
    if hidden || !real.is_file() {
        return Err(missing());
    }

    let mut bytes = Vec::new();
    File::open(&real)?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(invalid(format!("larger than {} KiB", MAX_BYTES / 1024)));
    }
    let text = String::from_utf8(bytes).map_err(|_| invalid("not UTF-8 text"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    check_visible(text).map_err(invalid)?;
    Ok(text.to_string())
}

/// Refuses characters that a model reads and a person reviewing the text does
/// not see.
///
/// The two zero-width joiners and the emoji variation selectors pass, because
/// ordinary text in several languages needs them.
fn check_visible(text: &str) -> std::result::Result<(), String> {
    for (index, line) in text.split('\n').enumerate() {
        let hidden = line.trim_end_matches('\r').chars().find(|c| {
            (c.is_control() && *c != '\t')
                || matches!(*c,
                    '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}' | '\u{200e}' | '\u{200f}'
                    | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}'
                    | '\u{fe00}'..='\u{fe0d}' | '\u{fff9}'..='\u{fffb}'
                    | '\u{e0000}'..='\u{e0fff}')
        });
        if let Some(c) = hidden {
            return Err(format!(
                "hidden character U+{:04X} on line {}",
                c as u32,
                index + 1
            ));
        }
    }
    Ok(())
}

/// The name, the description and the text below the header.
fn parse(text: &str) -> std::result::Result<(String, String, String), String> {
    let mut lines = text.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some("---") {
        return Err("does not start with a --- header".into());
    }
    let mut header = Vec::new();
    loop {
        match lines.next().map(str::trim_end) {
            Some("---") => break,
            Some(line) => header.push(line),
            None => return Err("the --- header is not closed".into()),
        }
    }
    let body: String = lines.collect();

    let name = field(&header, "name")?;
    let allowed = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if name.is_empty()
        || name.len() > 64
        || !name.chars().all(allowed)
        || name.starts_with('-')
        || name.ends_with('-')
        || name.contains("--")
    {
        return Err(format!(
            "the name {name:?} must be 1 to 64 lowercase letters, digits and single hyphens"
        ));
    }
    let description = field(&header, "description")?;
    if !(1..=1024).contains(&description.chars().count()) {
        return Err("the description must be 1 to 1024 characters".into());
    }
    // A quoted value can spell a hidden character as an escape.
    check_visible(&description).map_err(|_| "the description has a hidden character")?;
    Ok((name, description, body.trim().to_string()))
}

/// The text of one top-level `key` in the header, on one line.
///
/// Reads the ways YAML writes a string, and refuses any other value rather
/// than guess at it.
fn field(header: &[&str], key: &str) -> std::result::Result<String, String> {
    let value = |line: &str| {
        let rest = line.strip_prefix(key)?.trim_start().strip_prefix(':')?;
        (rest.is_empty() || rest.starts_with([' ', '\t'])).then(|| rest.trim().to_string())
    };
    let mut found = header
        .iter()
        .enumerate()
        .filter_map(|(at, line)| Some((at, value(line)?)));
    let (at, first) = found
        .next()
        .ok_or_else(|| format!("the header has no {key}"))?;
    if found.next().is_some() {
        return Err(format!("the header has {key} twice"));
    }
    let more = header[at + 1..]
        .iter()
        .take_while(|line| line.is_empty() || line.starts_with([' ', '\t']))
        .copied();

    let one_line = |text: String| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let whole = || {
        one_line(
            std::iter::once(first.as_str())
                .chain(more.clone())
                .collect::<Vec<_>>()
                .join(" "),
        )
    };
    let unreadable = || format!("cannot read the {key}, write it as one quoted line");
    match first.chars().next() {
        Some('|' | '>') => {
            let style = first[1..].split(" #").next().unwrap_or_default().trim();
            if !style.chars().all(|c| matches!(c, '+' | '-' | '1'..='9')) {
                return Err(unreadable());
            }
            Ok(one_line(more.collect::<Vec<_>>().join(" ")))
        }
        Some('"') => serde_json::from_str(&whole())
            .map(one_line)
            .map_err(|_| unreadable()),
        Some('\'') => {
            let whole = whole();
            let inner = whole
                .strip_prefix('\'')
                .and_then(|rest| rest.strip_suffix('\''))
                .ok_or_else(unreadable)?;
            if inner.replace("''", "").contains('\'') {
                return Err(unreadable());
            }
            Ok(inner.replace("''", "'"))
        }
        Some('[' | ']' | '{' | '}' | '&' | '*' | '!' | '%' | '@' | '`') => Err(unreadable()),
        _ => {
            let plain = std::iter::once(first.as_str())
                .chain(more)
                .map(|line| match line.trim_start().starts_with('#') {
                    true => "",
                    false => line.split(" #").next().unwrap_or_default(),
                })
                .collect::<Vec<_>>();
            Ok(one_line(plain.join(" ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{field, parse};

    fn description(yaml: &str) -> Result<String, String> {
        field(&yaml.lines().collect::<Vec<_>>(), "description")
    }

    #[test]
    fn every_way_yaml_writes_a_string_reads_the_same() {
        for yaml in [
            "description: Refunds an order: use it",
            "description: Refunds an order: use it # a note",
            "description: Refunds an\n  order: use it\nlicense: MIT",
            "description:\n  Refunds an order: use it",
            "description: \"Refunds an order: use it\"",
            "description: 'Refunds an order: use it'",
            "description: >-\n  Refunds an\n  order: use it\nlicense: MIT",
            "description: |\n  Refunds an order:\n\n  use it",
        ] {
            assert_eq!(
                description(yaml).as_deref(),
                Ok("Refunds an order: use it"),
                "{yaml}"
            );
        }
        assert_eq!(description("description: 'it''s'").as_deref(), Ok("it's"));
    }

    #[test]
    fn a_value_that_is_not_a_plain_string_is_refused() {
        for yaml in [
            "description: [a, b]",
            "description: \"open",
            "description: 'a' b'",
            "description: a\ndescription: b",
            "metadata:\n  description: nested",
        ] {
            assert!(description(yaml).is_err(), "{yaml}");
        }
    }

    #[test]
    fn a_header_that_breaks_the_format_is_refused() {
        let skill = |name: &str, about: &str| {
            parse(&format!(
                "---\nname: {name}\ndescription: {about}\n---\nBody\n"
            ))
        };
        assert_eq!(skill("refunds", "a").expect("valid").2, "Body");
        for name in ["", "Refunds", "a b", "-a", "a-", "a--b", &"a".repeat(65)] {
            assert!(skill(name, "a").is_err(), "{name:?}");
        }
        assert!(skill("a", "").is_err());
        assert!(skill("a", &"a".repeat(1025)).is_err());
        assert!(skill("a", "\"a\\u202eb\"").is_err());
        assert!(parse("Body").is_err());
        assert!(parse("---\nname: a\n").is_err());
    }
}
