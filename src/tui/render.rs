//! Puts a frame together: conversation, crew box, composer and status line.

use std::time::Instant;

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Widget},
};

use crate::{config::Mode, event::MANDOR};

use super::{
    crew, modal,
    state::{App, Item, Status},
    text::{Fold, clean, clock, count, put, truncate, width, wrap},
    theme::{BLACK, ERR, FG, LILAC, MUTED, PURPLE, WARN, bold, ink, selected},
    transcript,
};

const MAX_POPUP: usize = 8;
const MAX_QUEUE: usize = 3;
const SPINNER: [&str; 8] = ["⣷", "⣯", "⣟", "⡿", "⢿", "⣻", "⣽", "⣾"];

/// Where everything goes, top to bottom. Empty rectangles mean there is no room.
#[derive(Debug, Clone, Copy)]
struct Areas {
    /// The crew on narrow windows.
    strip: Rect,
    body: Rect,
    /// The crew on wide ones, in the top right corner of the body.
    crew: Option<Rect>,
    queue: Rect,
    info: Rect,
    composer: Rect,
    status: Rect,
}

/// Whether the composer has a border at this height.
const fn boxed(area: Rect) -> bool {
    area.height >= 9
}

fn areas(app: &App, area: Rect, composer_rows: usize, info: bool) -> Areas {
    let h = area.height;
    let status = u16::from(h >= 3);
    let border = if boxed(area) { 2 } else { 0 };
    let rows = (composer_rows.min(8) as u16).clamp(1, (h / 4).max(1));
    let composer = (rows + border).min(h);
    let info = u16::from(info && h >= 6);
    let queue = if h >= 12 {
        app.queue.len().min(MAX_QUEUE) as u16
    } else {
        0
    };
    let body = h.saturating_sub(status + composer + info + queue);
    let row = |y: u16, height: u16| Rect::new(area.x, area.y + y.min(h), area.width, height);
    let mut out = Areas {
        strip: row(0, 0),
        body: row(0, body),
        crew: crew::place(app, row(0, body)),
        queue: row(body, queue),
        info: row(body + queue, info),
        composer: row(body + queue + info, composer),
        status: row(h - status, status),
    };
    if out.crew.is_none() && app.lanes.len() > 1 && body >= 4 {
        out.strip = row(0, 1);
        out.body = row(2, body - 2);
    }
    out
}

/// Draws the whole interface.
pub fn render(app: &App, frame: &mut Frame, now: Instant) {
    let area = frame.area();
    // Borders and padding on both sides, and the mark in front of the text.
    let chrome = if boxed(area) { 6 } else { 2 };
    let room = usize::from(area.width).saturating_sub(chrome);
    let (rows, cursor) = app.composer.layout(room);
    let info = info_line(app, now);
    let at = areas(app, area, rows.len(), info.is_some());
    let buf = frame.buffer_mut();
    buf.set_style(area, ink(FG).bg(BLACK));

    if at.strip.height > 0 {
        crew::strip(app, at.strip, buf);
    }
    if app.is_fresh() {
        welcome(app, at.body, buf);
    } else {
        // Text stays left of the crew box, and off the line above the composer.
        let taken = at.crew.map_or(0, |crew| crew.width + 1);
        let air = u16::from(at.body.height >= 8);
        let pane = Rect::new(
            at.body.x + 1.min(at.body.width),
            at.body.y,
            at.body.width.saturating_sub(2 + taken),
            at.body.height - air,
        );
        transcript::draw(app, app.focused(), pane, buf);
    }
    if let Some(rect) = at.crew {
        crew::draw(app, rect, buf, now);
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
    let cursor = composer(app, at.composer, buf, &rows, cursor);
    popup(app, at.composer, buf);
    status(app, at.status, buf);
    modal::draw(app, area, buf, now);
    app.depth.apply(buf);
    if let Some(cursor) = cursor
        && app.asks.is_empty()
    {
        frame.set_cursor_position(cursor);
    }
}

/// The screen before the first prompt.
fn welcome(app: &App, area: Rect, buf: &mut Buffer) {
    let quiet = |text: String| Line::styled(text, ink(MUTED));
    let mut lines = vec![
        Line::default(),
        Line::from(vec![
            Span::styled("kd", bold(LILAC)),
            Span::styled("  KerjainDong", bold(FG)),
        ]),
        quiet(app.project.clone()),
        Line::default(),
    ];
    let names = app.crew.iter().map(|(role, _)| width(role)).max();
    let names = names.unwrap_or(0);
    lines.extend(app.crew.iter().map(|(role, spec)| {
        Line::from(vec![
            Span::styled(format!("{role:<names$}   "), ink(FG)),
            Span::styled(spec.clone(), ink(MUTED)),
        ])
    }));
    lines.push(Line::default());
    let room = usize::from(area.width.saturating_sub(4)).min(90);
    for entry in &app.mandor().entries {
        if let Item::Notice(text) = &entry.item {
            let text = Span::styled(clean(text).replace('\n', " "), ink(WARN));
            let mark = [Span::styled("! ", ink(WARN))];
            lines.extend(wrap(&[text], room, &mark, &[Span::raw("  ")], Fold::Words));
            lines.push(Line::default());
        }
    }
    lines.push(quiet(
        "Type a job and press Enter. / lists the commands.".into(),
    ));
    for (y, line) in (area.y..area.bottom()).zip(&lines) {
        put(buf, area, area.x + 2, y, line);
    }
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
        ("Stopping the crew".to_string(), "")
    } else if lane.id != MANDOR {
        (format!("{}  {}", lane.role, lane.seat()), "Esc goes back")
    } else if app.turn.is_some() {
        ("Working".to_string(), "Esc to stop")
    } else {
        return None;
    };
    let mut spans = Vec::new();
    if working {
        let frame = (app.clock(now).as_millis() / 90) as usize % SPINNER.len();
        spans.push(Span::styled(format!("{} ", SPINNER[frame]), ink(LILAC)));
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
    let mut text = area;
    if area.height >= 3 {
        let yolo = app.mode == Mode::Yolo;
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(ink(if yolo { ERR } else { PURPLE }))
            .render(area, buf);
        let w = area.width.saturating_sub(4);
        text = Rect::new(area.x + 2, area.y + 1, w, area.height - 2).intersection(area);
    }
    put(buf, text, text.x, text.y, &Line::styled("❯", bold(LILAC)));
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

/// Completions, floating over the conversation.
fn popup(app: &App, composer: Rect, buf: &mut Buffer) {
    let choices = app.popup();
    let rows = choices.len().min(MAX_POPUP).min(composer.y.into());
    if rows == 0 {
        return;
    }
    let area = Rect::new(
        composer.x + 1.min(composer.width),
        composer.y - rows as u16,
        composer.width.saturating_sub(2).min(72),
        rows as u16,
    );
    Clear.render(area, buf);
    buf.set_style(area, ink(FG).bg(BLACK));
    let names = choices.iter().map(|c| width(&c.insert)).max().unwrap_or(0);
    let names = names.min(28);
    let first = (app.picked + 1).saturating_sub(rows);
    for (y, (n, choice)) in (area.y..).zip(choices.iter().enumerate().skip(first).take(rows)) {
        let (mut name, mut about) = (ink(FG), ink(MUTED));
        if n == app.picked {
            buf.set_style(Rect::new(area.x, y, area.width, 1), selected());
            name = selected();
            about = selected().remove_modifier(Modifier::BOLD);
        }
        let insert = truncate(choice.insert.trim_end(), names);
        let line = Line::from(vec![
            Span::styled(format!(" {insert:<names$}  "), name),
            Span::styled(choice.about.clone(), about),
        ]);
        put(buf, area, area.x, y, &line);
    }
}

/// Mode, seat, usage and key hints. Hints go first when space runs out.
fn status(app: &App, area: Rect, buf: &mut Buffer) {
    if area.height == 0 {
        return;
    }
    let mode = match app.mode {
        Mode::Yolo => {
            let text = if area.width >= 90 {
                " YOLO: RUNS EVERYTHING WITHOUT ASKING "
            } else {
                " YOLO "
            };
            Span::styled(text, bold(BLACK).bg(ERR))
        }
        mode => Span::styled(format!(" {mode} "), selected()),
    };
    let mut facts = vec![app.mandor().seat()];
    let usage = app.usage();
    if usage.input_tokens + usage.output_tokens > 0 {
        facts.push(format!(
            "↑{} ↓{}",
            count(usage.input_tokens),
            count(usage.output_tokens)
        ));
    }
    if let Some(cost) = usage.cost_usd {
        facts.push(format!("${cost:.2}"));
    }
    facts.push(truncate(&app.project, 24));
    let facts = Span::styled(format!("  {}", facts.join("  ")), ink(MUTED));
    let line = Line::from(vec![mode, facts]);
    put(buf, area, area.x, area.y, &line);
    let mut x = area.right();
    for hint in ["/ commands", "Shift+Tab mode", "Tab crew"] {
        let size = width(hint) as u16 + 2;
        if x < area.x + line.width() as u16 + size + 2 {
            break;
        }
        x -= size;
        put(buf, area, x, area.y, &Line::styled(hint, ink(MUTED)));
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{crossterm::event::KeyCode, style::Color};

    use super::*;
    use crate::{
        event::{AgentEvent, EngineEvent, PermissionRequest, ToolKind, Usage},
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
            open(&mut app, id, "tukang", now);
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
        for text in ["/", "日本語\nmore\nlines", "/wat"] {
            app.composer.set(text);
            for (w, h) in sizes() {
                screen(&app, w, h, now);
            }
        }
        let (reply, _answer) = std::sync::mpsc::channel();
        let request = PermissionRequest {
            title: "t".into(),
            detail: "d\n".repeat(50),
            kind: ToolKind::Other,
        };
        app.on_event(
            EngineEvent::Permission {
                lane: 1,
                request,
                reply,
            },
            now,
        );
        for (w, h) in sizes() {
            screen(&app, w, h, now);
        }
    }

    #[test]
    fn the_status_line_has_the_essentials() {
        let (mut app, now) = app();
        let usage = Usage {
            input_tokens: 12_000,
            output_tokens: 340,
            cached_tokens: 0,
            cost_usd: Some(0.5),
        };
        agent(&mut app, 0, AgentEvent::Usage { usage }, now);
        let text = screen(&app, 120, 30, now);
        let status = text.lines().last().unwrap();
        for part in [
            " ask ",
            "claude:opus",
            "↑12.0k ↓340",
            "$0.50",
            "warung",
            "/ commands",
            "Shift+Tab mode",
        ] {
            assert!(status.contains(part), "{part}: {status}");
        }
        let text = screen(&app, 50, 20, now);
        assert!(!text.lines().last().unwrap().contains("commands"));
    }

    #[test]
    fn yolo_is_loud() {
        let (mut app, now) = app();
        app.mode = Mode::Yolo;
        assert!(screen(&app, 120, 30, now).contains("YOLO: RUNS EVERYTHING WITHOUT ASKING"));
        assert!(screen(&app, 60, 20, now).contains(" YOLO "));
        let border = frame(&app, 60, 20, now)[(0, 16)].clone();
        assert_eq!(border.symbol(), "╭");
        assert_eq!(border.fg, ERR);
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
        assert!(info(&app, now).unwrap().contains("Stopping the crew"));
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
    fn completions_float_above_the_composer() {
        let (mut app, now) = app();
        type_text(&mut app, "/", now);
        for _ in 0..9 {
            press(&mut app, KeyCode::Down, now);
        }
        let text = screen(&app, 80, 24, now);
        assert!(text.contains("/quit"), "{text}");
        assert!(!text.contains("/help"));
    }

    #[test]
    fn the_cursor_follows_the_text_and_hides_behind_a_modal() {
        let (mut app, now) = app();
        let cursor = |app: &App| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 20)).unwrap();
            terminal.draw(|frame| render(app, frame, now)).unwrap();
            let backend = terminal.backend();
            (backend.cursor_visible(), backend.cursor_position())
        };
        app.composer.set("halo");
        assert_eq!(cursor(&app), (true, (8, 17).into()));
        app.composer.set("a\nb\nc\nd\ne\nf\ng\nh");
        assert_eq!(cursor(&app).1, (5, 17).into());
        let (reply, _answer) = std::sync::mpsc::channel();
        let request = PermissionRequest {
            title: "t".into(),
            detail: "d".into(),
            kind: ToolKind::Other,
        };
        app.on_event(
            EngineEvent::Permission {
                lane: 0,
                request,
                reply,
            },
            now,
        );
        assert!(!cursor(&app).0);
    }

    #[test]
    fn the_first_screen_introduces_the_crew() {
        let (app, now) = app();
        let text = screen(&app, 80, 24, now);
        for part in [
            "kd  KerjainDong",
            "warung",
            "mandor     claude:opus",
            "tukang     antigravity:neon",
            "! boot warning",
            "press Enter",
        ] {
            assert!(text.contains(part), "{part}\n{text}");
        }
    }

    #[test]
    fn a_full_row_in_the_composer_is_not_clipped() {
        let (mut app, now) = app();
        for (w, h, room) in [(40, 20, 34), (40, 8, 38)] {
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
                .all(|cell| matches!(cell.bg, BLACK | PURPLE))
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
