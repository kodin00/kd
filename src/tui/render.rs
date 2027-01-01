//! Puts a frame together: conversation, agents, composer and status line.

use std::time::Instant;

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    text::{Line, Span},
};

use crate::event::{MAIN, Usage};

use super::{
    agents,
    command::Choice,
    state::{App, Item, Status},
    text::{Fold, clock, count, one_line, put, truncate, width, wrap},
    theme::{ERR, FG, MUTED, PURPLE, WARN, bold, ink, selected},
    transcript,
};

const MAX_POPUP: usize = 8;
const MAX_QUEUE: usize = 3;
const SPINNER: [&str; 8] = ["⣷", "⣯", "⣟", "⡿", "⢿", "⣻", "⣽", "⣾"];

/// Where everything goes, top to bottom. Empty rectangles mean there is no room.
#[derive(Debug, Clone, Copy)]
struct Areas {
    /// The agents on narrow windows.
    strip: Rect,
    body: Rect,
    /// The agents on wide ones, in the top right corner of the body.
    agents: Option<Rect>,
    queue: Rect,
    info: Rect,
    /// Completions, or the list the user picks from.
    panel: Rect,
    composer: Rect,
    status: Rect,
}

fn areas(app: &App, area: Rect, composer_rows: usize, info: bool, panel: usize) -> Areas {
    let h = area.height;
    let status = u16::from(h >= 3);
    let composer = (composer_rows.min(8) as u16).clamp(1, (h / 4).max(1));
    // Blank rows are all that sets the text field apart.
    let above = u16::from(h >= 8);
    let below = u16::from(h >= 14);
    let info = if info && h >= 6 { 1 + above } else { 0 };
    let queue = if h >= 12 {
        app.queue.len().min(MAX_QUEUE) as u16
    } else {
        0
    };
    let fixed = above + queue + info + composer + below + status;
    let panel = match (panel as u16).min(h.saturating_sub(fixed + above)) {
        0 => 0,
        rows => rows + above,
    };
    let body = h.saturating_sub(fixed + panel);
    let row = |y: u16, height: u16| Rect::new(area.x, area.y + y.min(h), area.width, height);
    let mut out = Areas {
        strip: row(0, 0),
        body: row(0, body),
        agents: agents::place(app, row(0, body)),
        queue: row(body + above, queue),
        info: row(body + above + queue, info.min(1)),
        panel: row(body + above + queue + info, panel.saturating_sub(above)),
        composer: row(body + above + queue + info + panel, composer.min(h)),
        status: row(h - status, status),
    };
    if out.agents.is_none() && app.lanes.len() > 1 && body >= 4 {
        out.strip = row(0, 1);
        out.body = row(2, body - 2);
    }
    out
}

/// Draws the whole interface.
pub fn render(app: &App, frame: &mut Frame, now: Instant) {
    let area = frame.area();
    // A margin on both sides and the mark in front of the text.
    let room = usize::from(area.width).saturating_sub(4);
    let (rows, cursor) = app.composer.layout(room);
    let info = info_line(app, now);
    let choices = app.popup();
    let panel = match &app.picker {
        Some(picker) => picker.height(&app.offers),
        None => choices.len().min(MAX_POPUP),
    };
    let at = areas(app, area, rows.len(), info.is_some(), panel);
    let buf = frame.buffer_mut();

    if at.strip.height > 0 {
        agents::strip(app, at.strip, buf);
    }
    if app.is_fresh() {
        welcome(app, at.body, buf);
    } else {
        // Text stays left of the list of agents.
        let taken = at.agents.map_or(0, |list| list.width + 1);
        let pane = Rect::new(
            at.body.x + 1.min(at.body.width),
            at.body.y,
            at.body.width.saturating_sub(2 + taken),
            at.body.height,
        );
        transcript::draw(app, app.focused(), pane, buf);
    }
    if let Some(rect) = at.agents {
        agents::draw(app, rect, buf, now);
    }
    for (y, text) in (at.queue.y..at.queue.bottom()).zip(&app.queue) {
        let room = usize::from(at.queue.width).saturating_sub(10);
        let text = truncate(&text.replace('\n', " "), room);
        let line = Line::styled(format!(" queued  {text}"), ink(MUTED));
        put(buf, at.queue, at.queue.x, y, &line);
    }
    if let Some(line) = info {
        put(buf, at.info, at.info.x + 1, at.info.y, &line);
    }
    let mut cursor = composer(app, at.composer, buf, &rows, cursor);
    let panel = Rect::new(
        at.panel.x + 1.min(at.panel.width),
        at.panel.y,
        at.panel.width.saturating_sub(2),
        at.panel.height,
    );
    if let Some(picker) = &app.picker {
        cursor = (panel.area() > 0).then(|| picker.draw(app, panel, buf, spinner(app, now)));
    } else {
        popup(app, &choices, panel, buf);
    }
    status(app, at.status, buf);
    app.depth.apply(buf);
    if let Some(cursor) = cursor {
        frame.set_cursor_position(cursor);
    }
}

/// The screen before the first prompt.
fn welcome(app: &App, area: Rect, buf: &mut Buffer) {
    let quiet = |text: &str| Line::styled(text.to_string(), ink(MUTED));
    let model = match &app.main().name {
        name if name.is_empty() => quiet("No model yet"),
        name => Line::styled(name.clone(), ink(FG)),
    };
    let mut lines = vec![
        Line::default(),
        Line::styled("kd", bold(PURPLE)),
        quiet(&app.project),
        model,
        Line::default(),
    ];
    let room = usize::from(area.width.saturating_sub(4)).min(90);
    for entry in &app.main().entries {
        if let Item::Notice(text) = &entry.item {
            let text = Span::styled(one_line(text), ink(WARN));
            let mark = [Span::styled("! ", ink(WARN))];
            lines.extend(wrap(&[text], room, &mark, &[Span::raw("  ")], Fold::Words));
            lines.push(Line::default());
        }
    }
    lines.push(quiet(
        "/model switches the model, /login signs in, / lists the rest.",
    ));
    lines.push(quiet("Agents run with full access and never ask."));
    for (y, line) in (area.y..area.bottom()).zip(&lines) {
        put(buf, area, area.x + 1, y, line);
    }
}

fn spinner(app: &App, now: Instant) -> &'static str {
    SPINNER[(app.clock(now).as_millis() / 90) as usize % SPINNER.len()]
}

/// One line above the composer: an error, the quit warning, the worker on screen or the turn.
fn info_line(app: &App, now: Instant) -> Option<Line<'static>> {
    if let Some(error) = &app.flash {
        return Some(Line::styled(format!("✗ {error}"), bold(ERR)));
    }
    if app.is_quit_armed(now) {
        return Some(Line::styled("Press Ctrl+C again to quit", bold(WARN)));
    }
    let lane = app.focused();
    let working = lane.status == Status::Working;
    let (text, hint) = if app.turn.is_some_and(|turn| turn.cancelling) {
        ("Stopping".to_string(), "")
    } else if lane.id != MAIN {
        (lane.name.clone(), "Esc goes back")
    } else if app.turn.is_some() {
        ("Working".to_string(), "Esc to stop")
    } else {
        return None;
    };
    let mut spans = Vec::new();
    if working {
        spans.push(Span::styled(format!("{} ", spinner(app, now)), ink(PURPLE)));
    }
    spans.push(Span::styled(text, ink(FG)));
    let time = clock(lane.elapsed(now));
    spans.push(Span::styled(format!("  {time}  {hint}"), ink(MUTED)));
    Some(Line::from(spans))
}

/// Draws the prompt editor and returns where the cursor belongs.
fn composer(
    app: &App,
    area: Rect,
    buf: &mut Buffer,
    rows: &[String],
    cursor: (usize, usize),
) -> Option<(u16, u16)> {
    let text = Rect::new(
        area.x + 1.min(area.width),
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    put(buf, text, text.x, text.y, &Line::styled("❯", bold(PURPLE)));
    let height = usize::from(text.height);
    let first = (cursor.0 + 1).saturating_sub(height);
    let x = text.x + 2;
    if app.composer.is_empty() {
        let hint = if app.turn.is_some() {
            "Keep typing, it queues up"
        } else {
            "What needs doing?"
        };
        put(buf, text, x, text.y, &Line::styled(hint, ink(MUTED)));
    }
    for (y, row) in (text.y..).zip(rows.iter().skip(first).take(height)) {
        put(buf, text, x, y, &Line::styled(row.as_str(), ink(FG)));
    }
    let at = (x + cursor.1 as u16, text.y + (cursor.0 - first) as u16);
    text.contains(at.into()).then_some(at)
}

/// Completions for the slash command being typed.
fn popup(app: &App, choices: &[Choice], area: Rect, buf: &mut Buffer) {
    let rows = usize::from(area.height);
    let names = choices.iter().map(|c| width(&c.insert)).max().unwrap_or(0);
    let names = names.min(28);
    let first = (app.picked + 1).saturating_sub(rows);
    for (y, (n, choice)) in (area.y..).zip(choices.iter().enumerate().skip(first).take(rows)) {
        let (mut name, mut about) = (ink(FG), ink(MUTED));
        if n == app.picked {
            buf.set_style(Rect::new(area.x, y, area.width, 1), selected());
            name = selected();
            about = selected();
        }
        let insert = truncate(choice.insert.trim_end(), names);
        let line = Line::from(vec![
            Span::styled(format!(" {insert:<names$}  "), name),
            Span::styled(choice.about.clone(), about),
        ]);
        put(buf, area, area.x, y, &line);
    }
}

/// Model and folder on the left, context, tokens and speed on the right. What was not reported
/// is left out, and so is what does not fit, least important first.
fn status(app: &App, area: Rect, buf: &mut Buffer) {
    let lane = app.focused();
    let (name, ink_name) = match lane.name.as_str() {
        "" => ("No model", ink(MUTED)),
        name => (name, ink(FG)),
    };
    let branch = app.branch.as_ref().map(|name| format!(" ⎇ {name}"));
    let share = |used: u64, window: u64| used as f64 / window as f64 * 100.0;
    let (context, short) = match lane.context {
        None => (None, None),
        Some((used, Some(window))) if window > 0 => {
            let share = format!("ctx {:.0}%", share(used, window));
            let full = format!("{share} ({}/{})", count(used), count(window));
            (Some(full), Some(share))
        }
        Some((used, _)) => {
            let text = format!("ctx {}", count(used));
            (Some(text.clone()), Some(text))
        }
    };
    let Usage {
        input_tokens: input,
        output_tokens: output,
        ..
    } = lane.usage;
    let tokens = (input + output > 0).then(|| format!("↑{} ↓{}", count(input), count(output)));
    let speed = lane.speed.map(|speed| format!("{speed:.0} tok/s"));

    let room = usize::from(area.width.saturating_sub(2));
    let layout = |level: usize| {
        let place = match (&branch, level) {
            (Some(branch), 2..) => format!("   {}{branch}", app.project),
            _ => format!("   {}", app.project),
        };
        let facts = [
            if level > 0 { &context } else { &short },
            if level > 2 { &tokens } else { &None },
            if level > 3 { &speed } else { &None },
        ];
        let facts: Vec<&str> = facts.into_iter().flatten().map(String::as_str).collect();
        (place, facts.join("  "))
    };
    let fits =
        |(place, facts): &(String, String)| width(name) + width(place) + width(facts) + 3 <= room;
    let (place, facts) = (0..5)
        .rev()
        .map(layout)
        .find(fits)
        .unwrap_or_else(|| layout(0));
    let left = Line::from(vec![
        Span::styled(name, ink_name),
        Span::styled(place, ink(MUTED)),
    ]);
    let size = width(&facts).min(room) as u16;
    let inner = Rect::new(area.x + 1.min(area.width), area.y, room as u16, area.height);
    let (x, gap) = (inner.right() - size, u16::from(size > 0));
    let clip = Rect::new(
        inner.x,
        inner.y,
        inner.width.saturating_sub(size + gap),
        inner.height,
    );
    put(buf, clip, clip.x, clip.y, &left);
    put(buf, inner, x, inner.y, &Line::styled(facts, ink(MUTED)));
}

#[cfg(test)]
mod tests {
    use ratatui::{crossterm::event::KeyCode, style::Color};

    use super::*;
    use crate::{
        config::ProviderId,
        event::{AgentEvent, EngineEvent},
        tui::{testing::*, theme::Depth},
    };

    #[test]
    fn no_size_panics() {
        let (mut app, now) = app();
        let sizes = || {
            (1..14).flat_map(|w| (1..14).map(move |h| (w, h))).chain([
                (300, 1),
                (1, 100),
                (99, 24),
                (100, 9),
                (100, 10),
                (100, 30),
            ])
        };
        for (w, h) in sizes() {
            screen(&app, w, h, now);
        }
        send(&mut app, "go", now);
        for id in 1..6 {
            open(&mut app, id, "Gemini 4 Neon", now);
        }
        agent(
            &mut app,
            0,
            AgentEvent::Text {
                text: "# hi\n```rust\nfn a() {}\n```\n- 日本語 x".into(),
            },
            now,
        );
        for text in ["a", "b", "c", "d"] {
            send(&mut app, text, now);
        }
        for list in ["/model", "/login"] {
            send(&mut app, list, now);
            for (w, h) in sizes() {
                screen(&app, w, h, now);
            }
            press(&mut app, KeyCode::Esc, now);
        }
        for text in ["/", "日本語\nmore\nlines", "/wat"] {
            app.composer.set(text);
            for (w, h) in sizes() {
                screen(&app, w, h, now);
            }
        }
    }

    fn status_line(app: &App, width: u16) -> String {
        let text = screen(app, width, 20, Instant::now());
        text.lines().last().unwrap().trim().to_string()
    }

    fn report(app: &mut App, lane: u32, window: Option<u64>, now: Instant) {
        let usage = Usage {
            input_tokens: 13_700,
            output_tokens: 2_100,
            ..Usage::default()
        };
        for event in [
            AgentEvent::Usage { usage },
            AgentEvent::Context {
                used: 84_000,
                window,
            },
            AgentEvent::Speed {
                tokens_per_second: 62.4,
            },
        ] {
            agent(app, lane, event, now);
        }
    }

    #[test]
    fn the_status_line_drops_the_least_important_first() {
        let (mut app, now) = app();
        assert_eq!(status_line(&app, 100), "Claude Opus 5.6   shop ⎇ master");
        report(&mut app, 0, Some(200_000), now);
        let left = "Claude Opus 5.6   shop";
        for (width, place, facts) in [
            (
                100,
                " ⎇ master",
                "ctx 42% (84k/200k)  ↑13.7k ↓2.1k  62 tok/s",
            ),
            (72, " ⎇ master", "ctx 42% (84k/200k)  ↑13.7k ↓2.1k"),
            (60, " ⎇ master", "ctx 42% (84k/200k)"),
            (48, "", "ctx 42% (84k/200k)"),
            (38, "", "ctx 42%"),
        ] {
            let line = status_line(&app, width);
            assert!(line.starts_with(&format!("{left}{place}  ")), "{line}");
            assert!(line.ends_with(&format!("  {facts}")), "{line}");
        }
        // Too narrow for everything: the context still shows.
        assert!(status_line(&app, 24).ends_with(" ctx 42%"));
    }

    #[test]
    fn the_status_line_follows_the_agent_on_screen() {
        let (mut app, now) = app();
        open(&mut app, 1, "Gemini 4 Neon", now);
        report(&mut app, 1, None, now);
        assert!(!status_line(&app, 100).contains("ctx"));
        app.focus = 1;
        let line = status_line(&app, 100);
        assert!(line.starts_with("Gemini 4 Neon   shop"), "{line}");
        assert!(line.contains("  ctx 84k  ↑13.7k"), "{line}");
    }

    #[test]
    fn a_new_model_starts_without_numbers() {
        let (mut app, now) = app();
        report(&mut app, 0, Some(0), now);
        assert!(status_line(&app, 100).contains("ctx 84k "));
        let model = model(ProviderId::Codex, "sol", "GPT-6.2-Sol");
        app.on_event(EngineEvent::ModelChanged { model }, now);
        let line = status_line(&app, 100);
        assert!(line.starts_with("GPT-6.2-Sol   shop"), "{line}");
        assert!(!line.contains("ctx") && !line.contains("tok/s"), "{line}");
        // The provider knows its own name best.
        let name = "GPT-6.2-Sol (high)".into();
        agent(&mut app, 0, AgentEvent::Model { name }, now);
        assert!(status_line(&app, 100).starts_with("GPT-6.2-Sol (high)   shop"));
    }

    #[test]
    fn the_line_above_the_composer_tells_what_is_going_on() {
        let (mut app, now) = app();
        let info = |app: &App, at| info_line(app, at).map(|line| line.to_string());
        assert_eq!(info(&app, now), None);
        ctrl(&mut app, 'c', now);
        assert!(info(&app, now).unwrap().contains("Ctrl+C again to quit"));
        send(&mut app, "/wat", now);
        assert!(info(&app, now).unwrap().contains("unknown command /wat"));
        send(&mut app, "go", now);
        assert!(
            info(&app, now + secs(3))
                .unwrap()
                .contains("0:03  Esc to stop")
        );
        press(&mut app, KeyCode::Esc, now);
        assert!(info(&app, now).unwrap().contains("Stopping"));
    }

    #[test]
    fn queued_prompts_are_visible() {
        let (mut app, now) = app();
        for text in ["one", "two\nlines", "three"] {
            send(&mut app, text, now);
        }
        let text = screen(&app, 80, 24, now);
        assert!(text.contains("queued  two lines") && text.contains("queued  three"));
        assert!(text.contains("it queues up"));
    }

    #[test]
    fn completions_sit_above_the_composer() {
        let (mut app, now) = app();
        type_text(&mut app, "/", now);
        press(&mut app, KeyCode::Up, now);
        let text = screen(&app, 80, 24, now);
        assert!(text.contains("/deploy"), "{text}");
        assert!(!text.contains("/help"));
    }

    #[test]
    fn the_cursor_follows_the_text() {
        let (mut app, now) = app();
        let cursor = |app: &App| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 20)).unwrap();
            terminal.draw(|frame| render(app, frame, now)).unwrap();
            let backend = terminal.backend();
            (backend.cursor_visible(), backend.cursor_position())
        };
        app.composer.set("text");
        assert_eq!(cursor(&app), (true, (7, 17).into()));
        app.composer.set("a\nb\nc\nd\ne\nf\ng\nh");
        assert_eq!(cursor(&app).1, (4, 17).into());
    }

    #[test]
    fn the_first_screen_says_where_you_are() {
        let (app, now) = app();
        let text = screen(&app, 80, 24, now);
        for part in [
            "kd ",
            "shop",
            "Claude Opus 5.6",
            "full access",
            "! boot warning",
            "/model switches",
        ] {
            assert!(text.contains(part), "{part}\n{text}");
        }
    }

    #[test]
    fn a_full_row_in_the_composer_is_not_clipped() {
        let (mut app, now) = app();
        for (w, h, room) in [(40, 20, 36), (40, 8, 36)] {
            for rows in [1, 2] {
                app.composer.set(&"#".repeat(room * rows - 1));
                let text = screen(&app, w, h, now);
                assert_eq!(text.matches('#').count(), room * rows - 1, "{text}");
            }
        }
    }

    #[test]
    fn colour_depth_applies_to_the_whole_frame() {
        let (mut app, now) = app();
        assert!(
            frame(&app, 120, 30, now)
                .content
                .iter()
                .all(|cell| cell.bg == Color::Reset)
        );
        app.depth = Depth::Ansi256;
        let rgb = |color| matches!(color, Color::Rgb(..));
        assert!(
            frame(&app, 120, 30, now)
                .content
                .iter()
                .all(|cell| !rgb(cell.fg) && !rgb(cell.bg))
        );
        app.depth = Depth::Mono;
        assert!(
            frame(&app, 120, 30, now)
                .content
                .iter()
                .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset)
        );
    }
}
