//! Checks for the agent skill in `skills/freyja`.

#[doc = include_str!("../../skills/freyja/SKILL.md")]
#[doc = include_str!("../../skills/freyja/references/best-practices.md")]
#[doc = include_str!("../../skills/freyja/references/long-runs.md")]
#[doc = include_str!("../../skills/freyja/references/data-and-agents.md")]
#[doc = include_str!("../../skills/freyja/references/testing.md")]
#[cfg(doctest)]
pub struct Examples;

#[cfg(test)]
mod tests {
    const SKILL: &str = include_str!("../../skills/freyja/SKILL.md");

    /// A release that changes the minor version must review the skill.
    #[test]
    fn the_skill_names_the_current_version() {
        let version = include_str!("../../Cargo.toml")
            .lines()
            .find_map(|line| line.strip_prefix("version = \"")?.strip_suffix('"'))
            .unwrap();
        let minor = version.rsplit_once('.').unwrap().0;
        for text in [
            format!("version: \"{minor}\""),
            format!("describes freyja {minor}."),
            format!("cargo add freyja@{minor}"),
            format!("freyja-mcp@{minor}"),
            format!("freyja-sqlx@{minor}"),
        ] {
            assert!(SKILL.contains(&text), "SKILL.md does not say {text:?}");
        }
    }

    /// The limits of https://agentskills.io/specification.
    #[test]
    fn the_skill_fits_the_format() {
        let description = SKILL
            .lines()
            .find_map(|line| line.strip_prefix("description: "))
            .unwrap();
        assert!(description.len() <= 1024);
        // YAML reads ": " inside a plain value as a new key.
        assert!(!description.contains(": "));
        assert!(SKILL.lines().count() < 500);
    }
}
