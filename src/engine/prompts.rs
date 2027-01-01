//! The standing instructions kd gives to a model.

use crate::skills::{self, Skill};

/// For the model the user talks to.
#[must_use]
pub fn lead(skills: &[Skill], read_agents_md: bool) -> String {
    let mut text = String::from(
        "You are running inside kd, a terminal program that can also run models of other vendors. \
Work with the user as you normally would, and do the work yourself.

Delegate only when the user asks for it, for example \"you are the orchestrator\" or \"let model X do this\". Then use the `kd` MCP tools:
- `list_models` shows the models there are. Use the one the user named. If it is not available, say so. Do not silently switch to another one.
- `delegate_task` returns at once. Start independent tasks together, then call `task_wait`. Do not poll, and do not do a delegated task yourself meanwhile.
- The other model sees only the `task` text. Put in the goal, the files, the constraints and how to verify. Never put secrets in it.
- In a git repository every task runs in a private copy of the project that includes uncommitted edits. Nothing reaches the project until you call `task_apply`. Read the report first, and split parallel tasks so that they do not touch the same lines.
- Images that a model generates are saved in the project under `.kd/assets`, and the report names them.
- Check the combined result before you call it done.",
    );
    if read_agents_md {
        text.push_str("\n\nRead AGENTS.md in the project root before you start and follow it.");
    }
    with_skills(text, skills)
}

/// For a model that got a task from another one.
#[must_use]
pub fn worker(skills: &[Skill], isolated: bool) -> String {
    let place = if isolated {
        "You work in a private git worktree. Only files inside the current directory count, so do not change anything outside it. Do not commit, push or switch branches; kd collects your changes."
    } else {
        "You share the project directory with others. Do not commit, push or switch branches."
    };
    let text = format!(
        "Another model gave you this task through kd, and it sees only your final reply. You cannot ask it questions. {place}\n\n\
Do exactly the task you were given, and verify it. Report what changed, what you verified and what is left. \
When the task is to make an image, use your built-in image generation tool unless it says otherwise."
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
    fn the_lead_delegates_only_when_asked() {
        let skill = Skill {
            name: "deploy".into(),
            description: "Ships it.".into(),
            path: "/s/SKILL.md".into(),
            source: "claude".into(),
            manual: false,
        };
        let text = lead(&[skill], true);
        for part in [
            "only when the user asks",
            "list_models",
            "task_apply",
            "deploy",
            "AGENTS.md",
        ] {
            assert!(text.contains(part), "{part}");
        }
        assert!(!lead(&[], false).contains("use_skill"));
    }

    #[test]
    fn workers_know_where_they_are() {
        assert!(worker(&[], true).contains("private git worktree"));
        assert!(worker(&[], false).contains("share the project"));
    }
}
