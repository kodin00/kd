//! The sliver of YAML that `SKILL.md` headers use.
//!
//! Harnesses accept headers a strict YAML parser rejects, such as `description: Use when: always`,
//! so this reads the three keys kd needs and ignores everything else.

/// What a `SKILL.md` says about itself.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Document<'a> {
    pub name: Option<String>,
    pub description: Option<String>,
    /// `disable-model-invocation: true`: only a person may start this skill.
    pub manual: bool,
    pub body: &'a str,
}

/// Parses a whole `SKILL.md`. Without a closed header everything is body.
pub(super) fn parse(text: &str) -> Document<'_> {
    let text = text.trim_start_matches('\u{feff}');
    let Some((header, body)) = split(text) else {
        return Document {
            body: text,
            ..Document::default()
        };
    };
    let lines: Vec<&str> = header.lines().collect();
    let get = |key| field(&lines, key).filter(|value| !value.is_empty());
    Document {
        name: get("name"),
        description: get("description"),
        manual: get("disable-model-invocation").is_some_and(|value| is_true(&value)),
        body,
    }
}

/// The first paragraph that is not a heading, for skills without a description.
pub(super) fn first_paragraph(body: &str) -> String {
    let lines = body
        .lines()
        .map(str::trim)
        .skip_while(|line| line.is_empty() || line.starts_with('#'));
    one_line(
        &lines
            .take_while(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// Collapses whitespace and drops control and bidi characters.
///
/// A repository can ship this text, and it ends up in a terminal and in a prompt.
pub(crate) fn one_line(text: &str) -> String {
    let visible = |c: &char| {
        !c.is_control() && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    text.split_whitespace()
        .map(|word| word.chars().filter(visible).collect::<String>())
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn split(text: &str) -> Option<(&str, &str)> {
    let mut lines = text.split_inclusive('\n');
    let open = lines.next().filter(|line| line.trim_end() == "---")?;
    let mut end = open.len();
    for line in lines {
        if line.trim_end() == "---" {
            return Some((&text[open.len()..end], &text[end + line.len()..]));
        }
        end += line.len();
    }
    None
}

/// One top-level value, flattened to a single line. Block and multi-line scalars fold the same way
/// because nothing in kd shows a description on more than one line.
fn field(lines: &[&str], key: &str) -> Option<String> {
    let (at, first) = lines.iter().enumerate().find_map(|(at, line)| {
        let value = line.strip_prefix(key)?.trim_start().strip_prefix(':')?;
        Some((at, value.trim()))
    })?;
    let rest = lines[at + 1..]
        .iter()
        .take_while(|line| line.is_empty() || line.starts_with([' ', '\t']))
        .map(|line| line.trim());
    let value = if first.starts_with(['|', '>']) {
        rest.collect::<Vec<_>>().join(" ")
    } else {
        let joined = std::iter::once(first).chain(rest).collect::<Vec<_>>();
        scalar(joined.join(" ").trim())
    };
    Some(one_line(&value))
}

fn scalar(value: &str) -> String {
    match value.chars().next() {
        Some('"') => double_quoted(value),
        Some('\'') => single_quoted(value),
        _ => plain(value).to_string(),
    }
}

fn plain(value: &str) -> &str {
    if value.starts_with('#') {
        return "";
    }
    value.split(" #").next().unwrap_or_default().trim_end()
}

/// JSON strings cover the escapes people write; anything fancier is kept as written.
fn double_quoted(value: &str) -> String {
    let mut escaped = false;
    let end = value.char_indices().skip(1).find_map(|(at, c)| {
        let closes = c == '"' && !escaped;
        escaped = c == '\\' && !escaped;
        closes.then_some(at)
    });
    let Some(end) = end else {
        return value[1..].to_string();
    };
    serde_json::from_str(&value[..=end]).unwrap_or_else(|_| value[1..end].to_string())
}

fn single_quoted(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars().skip(1).peekable();
    while let Some(c) = chars.next() {
        if c == '\'' && chars.next_if_eq(&'\'').is_none() {
            break;
        }
        out.push(c);
    }
    out
}

/// Claude reads YAML 1.1 booleans.
fn is_true(value: &str) -> bool {
    matches!(
        value.to_ascii_lowercase().as_str(),
        "true" | "yes" | "on" | "y" | "1"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn description(header: &str) -> Option<String> {
        parse(&format!("---\n{header}\n---\nbody")).description
    }

    #[test]
    fn reads_the_header_and_keeps_the_body() {
        let doc = parse("\u{feff}---\r\nname: lint\r\ndescription: Runs it\r\n---\r\n# Hi\n");
        assert_eq!(doc.name.as_deref(), Some("lint"));
        assert_eq!(doc.description.as_deref(), Some("Runs it"));
        assert_eq!(doc.body, "# Hi\n");
        assert!(!doc.manual);
    }

    #[test]
    fn without_a_closed_header_everything_is_body() {
        for text in ["", "plain", "---\nname: x\n"] {
            let doc = parse(text);
            assert_eq!((doc.name, doc.body), (None, text));
        }
    }

    #[test]
    fn scalars_in_every_style_end_up_on_one_line() {
        for (header, want) in [
            ("description: Use when: always # why", "Use when: always"),
            (
                "description: wraps\n  over lines\nname: x",
                "wraps over lines",
            ),
            (
                "description:\n  starts below\n\n  and goes on",
                "starts below and goes on",
            ),
            (
                "description: >-\n  folded\n  text\n\n  more",
                "folded text more",
            ),
            ("description: |\n  a # b\n    c\nname: x", "a # b c"),
            (r#"description: "a \"b\" # c" # note"#, r#"a "b" # c"#),
            (r#"description: "bad \d escape""#, r"bad \d escape"),
            ("description: \"never closed", "never closed"),
            ("description: 'it''s # fine' # note", "it's # fine"),
            ("description: 'never closed", "never closed"),
        ] {
            assert_eq!(description(header).as_deref(), Some(want), "{header}");
        }
    }

    #[test]
    fn empty_and_nested_keys_do_not_count() {
        assert_eq!(description("description: # todo"), None);
        assert_eq!(
            description("metadata:\n  description: no\ndescriptions: no"),
            None
        );
    }

    #[test]
    fn manual_skills_are_marked() {
        let manual =
            |value: &str| parse(&format!("---\ndisable-model-invocation: {value}\n---\n")).manual;
        assert!(manual("true") && manual("Yes"));
        assert!(!manual("false"));
    }

    #[test]
    fn first_paragraph_skips_headings() {
        assert_eq!(
            first_paragraph("\n# Title\n\nOne\ntwo.\n\nThree."),
            "One two."
        );
        assert_eq!(first_paragraph("# Only a title"), "");
    }

    #[test]
    fn terminal_tricks_are_removed() {
        assert_eq!(one_line("a\u{1b}[31m  red\u{202e}\n\u{7} b"), "a[31m red b");
    }
}
