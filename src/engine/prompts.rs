//! The standing instructions kd gives to each seat.

use crate::{
    config::{Config, LEAD, Role},
    skills::{self, Skill},
};

/// For the orchestrator.
#[must_use]
pub fn lead(config: &Config, skills: &[Skill], read_agents_md: bool) -> String {
    let crew: Vec<_> = config
        .crew
        .iter()
        .filter(|(name, _)| name.as_str() != LEAD)
        .map(|(name, role)| format!("- {name} ({}): {}", role.spec(), role.about))
        .collect();
    let mut text = format!(
        "You are the orchestrator of a kd session. kd runs coding agents from different vendors side by side. \
You talk to the user. The crew below works for you through the `kd` MCP tools.

Crew:
{}

How to work with the crew:
- Do small things yourself. Delegate work that is well scoped, that can run in parallel, or that fits a crew member better than you, such as image assets.
- `delegate_task` returns at once. Start independent tasks together, then call `task_wait`. Do not poll, and do not do a delegated task yourself meanwhile.
- A crew member sees only the `task` text. Put in the goal, the files, the constraints and how to verify. Never put secrets in it.
- Members marked as isolated work in a private copy of the project that includes uncommitted edits. Nothing reaches the project until you call `task_apply`. Read the report first, and split parallel tasks so that they do not touch the same lines.
- For another vendor's model, always use `delegate_task`. If a member is not available, tell the user. Do not silently switch to another one.
- Check the combined result before you call it done.",
        crew.join("\n")
    );
    if read_agents_md {
        text.push_str("\n\nRead AGENTS.md in the project root before you start and follow it.");
    }
    with_skills(text, skills)
}

/// For a crew member.
#[must_use]
pub fn worker(name: &str, role: &Role, skills: &[Skill], isolated: bool) -> String {
    let place = if isolated {
        "You work in a private git worktree. Only files inside the current directory count. Do not commit, push or switch branches; kd collects your changes."
    } else {
        "You share the project directory with others. Do not commit, push or switch branches."
    };
    let text = format!(
        "You are `{name}`, a crew member in a kd session. An orchestrator gave you one task and sees only your final reply. \
You cannot ask it questions. {place}\n\n{}",
        role.prompt
    );
    with_skills(text, skills)
}

fn with_skills(mut text: String, skills: &[Skill]) -> String {
    let index = skills::index(skills);
    if !index.is_empty() {
        text.push_str(
            "\n\nSkills are installed on this machine. When one fits the task, load it with the kd tool `use_skill` before you start:\n",
        );
        text.push_str(&index);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_lead_knows_its_crew_and_skills() {
        let skill = Skill {
            name: "deploy".into(),
            description: "Ships it.".into(),
            path: "/s/SKILL.md".into(),
            source: "claude".into(),
            manual: false,
        };
        let text = lead(&Config::default(), &[skill], true);
        for part in [
            "tukang (antigravity:neon)",
            "seniman (codex)",
            "deploy",
            "AGENTS.md",
            "task_apply",
        ] {
            assert!(text.contains(part), "{part}");
        }
        assert!(!text.contains("- mandor"));
        assert!(!lead(&Config::default(), &[], false).contains("use_skill"));
    }

    #[test]
    fn workers_know_where_they_are() {
        let role = &Config::default().crew["tukang"];
        assert!(worker("tukang", role, &[], true).contains("private git worktree"));
        assert!(worker("tukang", role, &[], false).contains("share the project"));
    }
}
