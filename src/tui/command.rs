//! Slash commands: parsing and completion.

use crate::{
    config::{Mode, ProviderId},
    event::UiAction,
};

use super::theme::THEMES;

/// What a line in the composer means.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    Theme(String),
    Act(UiAction),
}

struct Spec {
    name: &'static str,
    args: &'static str,
    about: &'static str,
}

const fn spec(name: &'static str, args: &'static str, about: &'static str) -> Spec {
    Spec { name, args, about }
}

const COMMANDS: [Spec; 11] = [
    spec("help", "", "Show commands and keys"),
    spec("mode", "<plan|ask|edits|yolo>", "Set what the crew may do"),
    spec(
        "crew",
        "[role=provider:model/effort]",
        "Show or change the crew",
    ),
    spec("skills", "", "List skills from every harness"),
    spec("mcp", "", "List MCP servers from every harness"),
    spec("usage", "", "Show tokens and cost"),
    spec("diff", "", "Show what changed in the project"),
    spec("undo", "", "Restore files to before the last prompt"),
    spec("new", "", "Start a new session"),
    spec("theme", "<name>", "Change the colours"),
    spec("quit", "", "Leave kd"),
];

/// Whether the composer text is a slash command rather than a prompt. A path such as `/usr/bin`
/// is a prompt.
#[must_use]
pub fn is_command(text: &str) -> bool {
    text.strip_prefix('/')
        .is_some_and(|rest| !rest.split_whitespace().next().unwrap_or("").contains('/'))
}

/// Parses `/name args`. The error is meant for the user.
pub fn parse(text: &str, skills: &[String]) -> Result<Command, String> {
    let body = text.trim().trim_start_matches('/');
    let (name, args) = body
        .split_once(char::is_whitespace)
        .map_or((body, ""), |(name, args)| (name, args.trim()));
    let show = |what: &str| Ok(Command::Act(UiAction::Show(what.into())));
    if let Some(spec) = COMMANDS.iter().find(|spec| spec.name == name)
        && spec.args.is_empty()
        && !args.is_empty()
    {
        return Err(format!("/{name} takes no arguments"));
    }
    match name {
        "help" => Ok(Command::Help),
        "mode" if args.is_empty() => Err("usage: /mode plan, ask, edits or yolo".into()),
        "mode" => match args.parse::<Mode>() {
            Ok(mode) => Ok(Command::Act(UiAction::SetMode(mode))),
            Err(error) => Err(error.to_string()),
        },
        "crew" if args.is_empty() => show("crew"),
        "crew" if args.contains('=') => Ok(Command::Act(UiAction::SetCrew(args.into()))),
        "crew" => {
            Err("usage: /crew role=provider:model/effort, e.g. tukang=antigravity:neon".into())
        }
        "skills" | "mcp" | "usage" | "diff" => show(name),
        "undo" => Ok(Command::Act(UiAction::Undo)),
        "new" => Ok(Command::Act(UiAction::NewSession)),
        "theme" if THEMES.iter().any(|theme| theme.name == args) => Ok(Command::Theme(args.into())),
        "theme" => Err(format!("themes: {}", THEMES.map(|t| t.name).join(", "))),
        "quit" => Ok(Command::Act(UiAction::Quit)),
        _ if skills.iter().any(|skill| skill == name) => {
            Ok(Command::Act(UiAction::Prompt(text.to_string())))
        }
        _ => Err(format!("unknown command /{name}, try /help")),
    }
}

/// One row of the completion popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// What the composer becomes when this is picked.
    pub insert: String,
    pub about: String,
    /// Nothing more to type, so Enter may run it straight away.
    pub complete: bool,
}

/// Completions for what is in the composer, best first.
#[must_use]
pub fn complete(text: &str, skills: &[String], crew: &[(String, String)]) -> Vec<Choice> {
    if !is_command(text) || text.contains('\n') {
        return Vec::new();
    }
    let body = &text[1..];
    let Some((name, arg)) = body.split_once(' ') else {
        return names(body, skills);
    };
    let pick = |value: &str, about: &str| {
        (value.starts_with(arg) && value != arg).then(|| Choice {
            insert: format!("/{name} {value}"),
            about: about.to_string(),
            complete: true,
        })
    };
    match name {
        "theme" => THEMES
            .iter()
            .filter_map(|theme| pick(theme.name, theme.about))
            .collect(),
        // Yolo is left out on purpose: it has to be typed.
        "mode" => [
            (Mode::Plan, "read only"),
            (Mode::Ask, "ask before edits and commands"),
            (Mode::Edits, "edit freely, ask before commands"),
        ]
        .iter()
        .filter_map(|(mode, about)| pick(mode.id(), about))
        .collect(),
        "crew" => match arg.split_once('=') {
            None => crew
                .iter()
                .filter(|(role, _)| role.starts_with(arg))
                .map(|(role, spec)| Choice {
                    insert: format!("/crew {role}="),
                    about: format!("now {spec}"),
                    complete: false,
                })
                .collect(),
            Some((role, _)) => ProviderId::ALL
                .iter()
                .filter_map(|id| pick(&format!("{role}={id}"), id.label()))
                .collect(),
        },
        _ => Vec::new(),
    }
}

fn names(prefix: &str, skills: &[String]) -> Vec<Choice> {
    let commands = COMMANDS.iter().map(|spec| {
        let required = spec.args.starts_with('<');
        Choice {
            insert: format!("/{}{}", spec.name, if required { " " } else { "" }),
            about: spec.about.to_string(),
            complete: !required,
        }
    });
    let skills = skills.iter().map(|skill| Choice {
        insert: format!("/{skill} "),
        about: "skill".into(),
        complete: false,
    });
    commands
        .chain(skills)
        .filter(|choice| choice.insert[1..].starts_with(prefix))
        .collect()
}

/// The text `/help` prints.
#[must_use]
pub fn help() -> String {
    let mut out = String::from("Commands\n");
    for Spec { name, args, about } in COMMANDS {
        out.push_str(&format!("  {:<36}{about}\n", format!("/{name} {args}")));
    }
    out.push_str(&format!(
        "  {:<36}{}\n\nKeys\n",
        "/<skill> [text]", "Run a skill"
    ));
    for (keys, about) in KEYS {
        out.push_str(&format!("  {keys:<36}{about}\n"));
    }
    out
}

const KEYS: [(&str, &str); 11] = [
    ("Enter", "Send, or queue while the crew works"),
    ("Alt+Enter, Ctrl+J", "New line"),
    ("Shift+Tab", "Next mode: plan, ask, edits"),
    (
        "Tab on an empty prompt, Ctrl+O",
        "Look at the next crew member",
    ),
    ("Esc", "Back to the mandor, then stop the crew"),
    ("Ctrl+C", "Stop the crew. Twice when idle to quit"),
    ("Up, Down", "Move, then prompt history"),
    ("PgUp, PgDn, mouse wheel, End", "Scroll, End follows again"),
    ("Ctrl+T", "Show or hide thinking"),
    (
        "Ctrl+W, Ctrl+U, Ctrl+K",
        "Delete a word, to the start, to the end",
    ),
    ("Shift+drag", "Select text with the mouse"),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn skills() -> Vec<String> {
        vec!["review-pr".into(), "deploy".into()]
    }

    fn act(text: &str) -> UiAction {
        match parse(text, &skills()) {
            Ok(Command::Act(action)) => action,
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn every_command_maps_to_its_action() {
        assert_eq!(parse("/help", &[]), Ok(Command::Help));
        assert_eq!(parse("/theme kopi", &[]), Ok(Command::Theme("kopi".into())));
        assert_eq!(act("/mode yolo"), UiAction::SetMode(Mode::Yolo));
        assert_eq!(act("/crew"), UiAction::Show("crew".into()));
        assert_eq!(
            act("/crew tukang=kiro"),
            UiAction::SetCrew("tukang=kiro".into())
        );
        for what in ["skills", "mcp", "usage", "diff"] {
            assert_eq!(act(&format!("/{what}")), UiAction::Show(what.into()));
        }
        assert_eq!(act("/undo"), UiAction::Undo);
        assert_eq!(act("/new"), UiAction::NewSession);
        assert_eq!(act("/quit "), UiAction::Quit);
        assert_eq!(
            act("/deploy to  prod\nnow"),
            UiAction::Prompt("/deploy to  prod\nnow".into())
        );
    }

    #[test]
    fn mistakes_explain_themselves() {
        for (text, part) in [
            ("/nope", "unknown command /nope"),
            ("/", "unknown command /"),
            ("/mode", "usage"),
            ("/mode fast", "unknown mode"),
            ("/theme", "neon-jakarta, batik, kopi"),
            ("/theme pink", "themes"),
            ("/crew tukang", "usage"),
            ("/undo everything", "takes no arguments"),
        ] {
            let error = parse(text, &skills()).unwrap_err();
            assert!(error.contains(part), "{text}: {error}");
        }
    }

    #[test]
    fn paths_are_prompts() {
        assert!(is_command("/help"));
        assert!(!is_command("/usr/bin/env is missing"));
        assert!(!is_command("hi /help"));
    }

    fn inserts(text: &str) -> Vec<String> {
        let crew = [("mandor".to_string(), "claude:opus".to_string())];
        complete(text, &skills(), &crew)
            .into_iter()
            .map(|choice| choice.insert)
            .collect()
    }

    #[test]
    fn completion_offers_commands_skills_and_arguments() {
        assert_eq!(inserts("/").len(), COMMANDS.len() + 2);
        assert_eq!(inserts("/de"), ["/deploy "]);
        assert_eq!(inserts("/th"), ["/theme "]);
        assert_eq!(inserts("/theme b"), ["/theme batik"]);
        assert_eq!(inserts("/crew ma"), ["/crew mandor="]);
        assert_eq!(inserts("/crew mandor=k"), ["/crew mandor=kiro"]);
        for none in ["hi", "/help x", "/usr/bin", "/theme batik", "/de\n"] {
            assert!(inserts(none).is_empty(), "{none}");
        }
    }

    #[test]
    fn yolo_is_never_offered() {
        assert_eq!(inserts("/mode ").len(), 3);
        assert!(inserts("/mode y").is_empty());
    }

    #[test]
    fn help_lists_everything() {
        let help = help();
        for spec in COMMANDS {
            assert!(help.contains(&format!("/{}", spec.name)));
        }
        assert!(help.contains("Shift+Tab") && help.contains("yolo"));
    }
}
