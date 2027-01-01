//! Puts a frame together: header, conversation, crew board, composer and status line.

use std::time::Instant;

use ratatui::{
    Frame,
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Widget},
};

use crate::{config::Mode, event::MANDOR};

use super::{
    board::{self, outline, spinner, verb},
    modal, splash,
    state::App,
    text::{clock, count, put, truncate, width},
    theme::{chip, glyph, ink},
    transcript,
};

/// From this width on, the crew board gets its own column.
const WIDE: u16 = 100;
const MAX_POPUP: usize = 8;
const MAX_QUEUE: usize = 3;

/// Where everything goes. Empty rectangles mean there is no room.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Areas {
    header: Rect,
    strip: Rect,
    body: Rect,
    board: Rect,
    queue: Rect,
    info: Rect,
    composer: Rect,
    status: Rect,
}

fn areas(app: &App, area: Rect, composer_rows: usize, info: bool) -> Areas {
    let h = area.height;
    let wide = area.width >= WIDE && h >= 10;
    let status = u16::from(h >= 3);
    let border = if h >= 9 { 2 } else { 0 };
    let rows = (composer_rows.min(8) as u16).clamp(1, (h / 4).max(1));
    let composer = (rows + border).min(h);
    let info = u16::from(info && h >= 6);
    let queue = if h >= 12 {
        app.queue.len().min(MAX_QUEUE) as u16
    } else {
        0
    };
    let header = u16::from(h >= 8);
    let strip = u16::from(!wide && h >= 10);

    let row = |y: u16, height: u16| Rect::new(area.x, area.y + y, area.width, height);
    let mut bottom = h - status;
    let status = row(bottom, status);
    bottom = bottom.saturating_sub(composer);
    let mut out = Areas {
        header: row(0, header),
        strip: row(header, strip),
        status,
        composer: row(bottom, composer),
        ..Areas::default()
    };
    bottom = bottom.saturating_sub(info);
    out.info = row(bottom, info);
    bottom = bottom.saturating_sub(queue);
    out.queue = row(bottom, queue);
    let top = header + strip;
    out.body = row(top.min(h), bottom.saturating_sub(top));
    if wide {
        let board = (area.width / 3).clamp(32, 42);
        let left = area.width - board;
        // The board runs the full height down to the status line.
        out.board = Rect::new(
            area.x + left,
            area.y + header,
            board,
            h - header - out.status.height,
        );
        for part in [
            &mut out.body,
            &mut out.queue,
            &mut out.info,
            &mut out.composer,
        ] {
            part.width = left;
        }
    }
    out
}

/// Draws the whole interface.
pub fn render(app: &App, frame: &mut Frame, now: Instant) {
    let area = frame.area();
    let theme = &app.theme;
    // Borders and padding on both sides, and the mark in front of the text.
    let chrome = if area.height >= 9 { 6 } else { 2 };
    let inner = usize::from(area.width).saturating_sub(chrome);
    let room = if area.width >= WIDE {
        inner - usize::from((area.width / 3).clamp(32, 42))
    } else {
        inner
    };
    let (rows, cursor) = app.composer.layout(room);
    let info = info_line(app, now);
    let at = areas(app, area, rows.len(), info.is_some());
    let buf = frame.buffer_mut();
    buf.set_style(area, theme.base());

    header(app, at.header, buf, now);
    if at.strip.height > 0 {
        board::strip(app, at.strip, buf, now);
    }
    if app.is_fresh() {
        splash::welcome(app, at.body, buf, app.splash(now).unwrap_or(1.0));
    } else {
        let air = u16::from(at.body.height >= 16);
        let pane = Rect::new(
            at.body.x + 1.min(at.body.width),
            at.body.y + air,
            at.body.width.saturating_sub(2),
            at.body.height - 2 * air,
        );
        transcript::draw(app, app.focused(), pane, buf, now);
    }
    if at.board.width > 0 {
        board::draw(app, at.board, buf, now);
    }
    for (y, text) in (at.queue.y..at.queue.bottom()).zip(&app.queue) {
        let line = Line::from(vec![
            Span::styled("  » queued ", ink(theme.sweep[1])),
            Span::styled(
                truncate(
                    &text.replace('\n', " "),
                    usize::from(at.queue.width).saturating_sub(12),
                ),
                ink(theme.muted),
            ),
        ]);
        put(buf, at.queue, at.queue.x, y, &line);
    }
    if let Some(line) = info {
        put(buf, at.info, at.info.x, at.info.y, &line);
    }
    let cursor = composer(app, at.composer, buf, &rows, cursor);
    popup(app, at, buf);
    status(app, at.status, buf);
    modal::draw(app, area, buf, now);
    app.depth.apply(buf, theme);
    if let Some(cursor) = cursor
        && app.asks.is_empty()
    {
        frame.set_cursor_position(cursor);
    }
}

/// The logo chip, where you are, and a parang strip that flows while the crew works.
fn header(app: &App, area: Rect, buf: &mut Buffer, now: Instant) {
    if area.height == 0 {
        return;
    }
    let theme = &app.theme;
    let mut spans = vec![
        Span::styled(" k", chip(theme, theme.sweep(0.0))),
        Span::styled("d ", chip(theme, theme.sweep(0.3))),
        Span::raw(" "),
    ];
    if app.focus == MANDOR {
        spans.push(Span::styled(
            truncate(&app.project, 32),
            ink(theme.fg).add_modifier(Modifier::BOLD),
        ));
    } else {
        let lane = app.focused();
        let color = theme.provider(lane.provider);
        spans.push(Span::styled("mandor ▸ ", ink(theme.muted)));
        spans.push(Span::styled(
            format!("{} {}", glyph(lane.provider), lane.role),
            ink(color).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled("  Esc goes back", ink(theme.muted)));
    }
    spans.push(Span::raw(" "));
    let line = Line::from(spans);
    put(buf, area, area.x, area.y, &line);
    let drift = if app.turn.is_some() {
        app.clock(now).as_secs_f32() * 0.35
    } else {
        0.0
    };
    let dull = if app.turn.is_some() { 0.15 } else { 0.5 };
    let wide = f32::from(area.width.max(1));
    for x in area.x + line.width() as u16..area.right() {
        let t = f32::from(x - area.x) / wide;
        let symbol = if x % 2 == 0 { "◢" } else { "◤" };
        let color = theme.wave(t * 0.5 - drift).mix(theme.bg, dull);
        put(buf, area, x, area.y, &Line::styled(symbol, ink(color)));
    }
}

/// One line above the composer: an error, the quit warning or what the mandor is up to.
fn info_line(app: &App, now: Instant) -> Option<Line<'static>> {
    let theme = &app.theme;
    if let Some(error) = &app.flash {
        let style = ink(theme.err).add_modifier(Modifier::BOLD);
        return Some(Line::styled(format!("  ✗ {error}"), style));
    }
    if app.is_quit_armed(now) {
        let style = ink(theme.warn).add_modifier(Modifier::BOLD);
        return Some(Line::styled("  Press Ctrl+C again to quit", style));
    }
    let turn = app.turn?;
    let spin = Span::styled(
        format!("  {} ", spinner(app, now)),
        ink(theme.wave(app.clock(now).as_secs_f32() * 0.35)),
    );
    if turn.cancelling {
        return Some(Line::from(vec![
            spin,
            Span::styled("Stopping the crew", ink(theme.warn)),
        ]));
    }
    let time = clock(now.saturating_duration_since(turn.since));
    let word = format!("{}…", verb(app.mandor(), now));
    let mut spans = vec![spin];
    // A light runs along the verb.
    let head = (app.clock(now).as_millis() / 90) as usize % (word.chars().count() + 6);
    for (i, c) in word.chars().enumerate() {
        let heat = 1.0 - (head.abs_diff(i) as f32 / 3.0).min(1.0);
        let color = theme.sweep[1].mix(theme.fg, heat);
        spans.push(Span::styled(
            c.to_string(),
            ink(color).add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::styled(format!("  {time}"), ink(theme.muted)));
    spans.push(Span::styled("  Esc to stop", ink(theme.faint)));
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
    let theme = &app.theme;
    let boxed = area.height >= 3;
    let text = if boxed {
        let yolo = app.mode == Mode::Yolo;
        outline(buf, area, |at| {
            // The sweep runs left to right on both long edges.
            let t = if at < 0.5 { at * 2.0 } else { 2.0 - at * 2.0 };
            let color = if yolo { theme.err } else { theme.sweep(t) };
            color.mix(theme.bg, 0.25)
        });
        Rect::new(
            area.x + 2,
            area.y + 1,
            area.width.saturating_sub(4),
            area.height - 2,
        )
    } else {
        area
    };
    let text = text.intersection(area);
    put(
        buf,
        text,
        text.x,
        text.y,
        &Line::styled("❯", ink(theme.sweep[0]).add_modifier(Modifier::BOLD)),
    );
    let height = usize::from(text.height);
    let first = (cursor.0 + 1).saturating_sub(height);
    let x = text.x + 2;
    if app.composer.is_empty() {
        let hint = if app.turn.is_some() {
            "Keep typing, it queues up for the mandor"
        } else {
            "What needs doing?"
        };
        put(buf, text, x, text.y, &Line::styled(hint, ink(theme.faint)));
    }
    for (y, row) in (text.y..).zip(rows.iter().skip(first).take(height)) {
        put(buf, text, x, y, &Line::styled(row.as_str(), ink(theme.fg)));
    }
    let at = (x + cursor.1 as u16, text.y + (cursor.0 - first) as u16);
    text.contains(at.into()).then_some(at)
}

/// Completions, floating over the conversation.
fn popup(app: &App, at: Areas, buf: &mut Buffer) {
    let choices = app.popup();
    let room = usize::from(at.composer.y.saturating_sub(at.header.bottom()));
    let rows = choices.len().min(MAX_POPUP).min(room);
    if rows == 0 {
        return;
    }
    let theme = &app.theme;
    let area = Rect::new(
        at.composer.x + 1.min(at.composer.width),
        at.composer.y - rows as u16,
        at.composer.width.saturating_sub(2).min(72),
        rows as u16,
    );
    Clear.render(area, buf);
    buf.set_style(area, Style::new().bg(theme.raised.into()));
    let names = choices.iter().map(|c| width(&c.insert)).max().unwrap_or(0);
    let names = names.min(28);
    let first = (app.picked + 1).saturating_sub(rows);
    for (y, (n, choice)) in (area.y..).zip(choices.iter().enumerate().skip(first).take(rows)) {
        let picked = n == app.picked;
        let style = if picked {
            buf.set_style(
                Rect::new(area.x, y, area.width, 1),
                chip(theme, theme.sweep[1]),
            );
            chip(theme, theme.sweep[1])
        } else {
            ink(theme.fg)
        };
        let about = if picked { style } else { ink(theme.muted) };
        let name = truncate(choice.insert.trim_end(), names);
        let line = Line::from(vec![
            Span::styled(if picked { " ◢ " } else { "   " }, style),
            Span::styled(format!("{name:<names$}  "), style),
            Span::styled(choice.about.clone(), about.remove_modifier(Modifier::BOLD)),
        ]);
        put(buf, area, area.x, y, &line);
    }
}

/// Mode, seat, usage and key hints. Hints go first when space runs out.
fn status(app: &App, area: Rect, buf: &mut Buffer) {
    if area.height == 0 {
        return;
    }
    let theme = &app.theme;
    let color = theme.mode(app.mode);
    let label = match app.mode {
        Mode::Yolo if area.width >= WIDE => {
            " ▲ YOLO: RUNS EVERYTHING WITHOUT ASKING ▲ ".to_string()
        }
        Mode::Yolo => " ▲ YOLO ▲ ".to_string(),
        mode => format!(" {} ", mode.id().to_uppercase()),
    };
    let lead = app.mandor();
    let model = lead.model.as_deref().map(|model| format!(":{model}"));
    let mut parts = vec![
        Span::styled(label, chip(theme, color)),
        Span::styled(
            format!("  {} ", glyph(lead.provider)),
            ink(theme.provider(lead.provider)),
        ),
        Span::styled(
            format!("{}{}", lead.provider, model.unwrap_or_default()),
            ink(theme.fg),
        ),
    ];
    let usage = app.usage();
    if usage.input_tokens + usage.output_tokens > 0 {
        parts.push(Span::styled(
            format!(
                "  ↑{} ↓{}",
                count(usage.input_tokens),
                count(usage.output_tokens)
            ),
            ink(theme.muted),
        ));
    }
    if let Some(cost) = usage.cost_usd {
        parts.push(Span::styled(format!("  ${cost:.2}"), ink(theme.sweep[1])));
    }
    parts.push(Span::styled(
        format!("  {}", truncate(&app.project, 24)),
        ink(theme.faint),
    ));
    let line = Line::from(parts);
    put(buf, area, area.x, area.y, &line);
    let hints = ["/ commands", "Shift+Tab mode", "Tab crew", "^T thinking"];
    let mut x = area.right();
    for hint in hints {
        let size = width(hint) as u16 + 2;
        if x < area.x + line.width() as u16 + size + 2 {
            break;
        }
        x -= size;
        put(buf, area, x, area.y, &Line::styled(hint, ink(theme.faint)));
    }
}

#[cfg(test)]
mod tests {
    use ratatui::{crossterm::event::KeyCode, style::Color};

    use super::*;
    use crate::{
        event::{AgentEvent, EngineEvent, PermissionRequest, ToolKind, Usage},
        tui::{state::SPLASH, testing::*, theme::Depth},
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
            screen(&app, w, h, now + SPLASH / 2);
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
            " ASK ",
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
        assert!(screen(&app, 60, 20, now).contains("▲ YOLO ▲"));
        let border = frame(&app, 60, 20, now)[(0, 16)].clone();
        assert_eq!(border.symbol(), "╭");
        assert_eq!(border.fg, app.theme.err.mix(app.theme.bg, 0.25).into());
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
        assert!(text.contains("queued two lines") && text.contains("queued three"));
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
        assert!(text.contains(" ◢ /theme"), "{text}");
        assert!(text.contains("Change the colours") && !text.contains("/help"));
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
    fn colour_depth_and_themes_apply_to_the_whole_frame() {
        let (mut app, now) = app();
        for theme in ["neon-jakarta", "batik", "kopi"] {
            send(&mut app, &format!("/theme {theme}"), now);
            let bg = app.theme.bg.into();
            assert_eq!(frame(&app, 120, 30, now)[(1, 25)].bg, bg);
        }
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
