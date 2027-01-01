//! The crew box: one line per worker, pinned to the top right while there are workers.

use std::time::Instant;

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::Modifier,
    text::{Line, Span},
    widgets::{Block, BorderType, Widget},
};

use crate::event::LaneStatus;

use super::{
    state::{App, Item, Lane, Status},
    text::{clock, one_line, put, truncate, width},
    theme::{ERR, FG, LILAC, MUTED, OK, PURPLE, WARN, ink, selected},
};

/// From this width on, the workers get a box. Below it, a strip.
const WIDE: u16 = 90;
/// Workers listed before the rest is only counted.
const MAX_ROWS: usize = 6;

/// Where the box goes inside the transcript's area. `None` without workers or without room.
#[must_use]
pub fn place(app: &App, body: Rect) -> Option<Rect> {
    let workers = app.lanes.len() - 1;
    if workers == 0 || body.width < WIDE || body.height < 5 {
        return None;
    }
    let rows = workers.min(MAX_ROWS) + usize::from(workers > MAX_ROWS);
    let size = (body.width / 3).clamp(32, 46);
    let height = (rows as u16 + 2).min(body.height - 1);
    Some(Rect::new(body.right() - size, body.y, size, height))
}

/// Draws the box into the rectangle from [`place`].
pub fn draw(app: &App, area: Rect, buf: &mut Buffer, now: Instant) {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(ink(PURPLE))
        .title(Span::styled(" crew ", ink(LILAC)))
        .render(area, buf);
    let clip = Rect::new(area.x + 2, area.y + 1, area.width - 4, area.height - 2);
    let board = app.board();
    let workers = &board[1..];
    let rows = usize::from(clip.height);
    let shown = if workers.len() > rows { rows - 1 } else { rows };
    // The worker being looked at stays on the list.
    let at = workers.iter().position(|lane| lane.id == app.focus);
    let first = (at.unwrap_or(0) + 1).saturating_sub(shown);
    let names = workers.iter().map(|lane| width(&lane.role)).max();
    let names = names.unwrap_or(0).min(12);
    for (y, lane) in (clip.y..).zip(workers.iter().skip(first).take(shown)) {
        let time = clock(lane.elapsed(now));
        let room = usize::from(clip.width).saturating_sub(names + time.len() + 5);
        let name = truncate(&lane.role, names);
        let doing = truncate(&doing(app, lane), room);
        let mut line = Line::from(vec![
            mark(app, lane),
            Span::styled(format!(" {name:<names$}  "), ink(FG)),
            Span::styled(format!("{doing}{} ", pad(&doing, room)), ink(MUTED)),
            Span::styled(time, ink(MUTED)),
        ]);
        if lane.id == app.focus {
            let row = Rect::new(clip.x, y, clip.width, 1);
            buf.set_style(row, selected());
            line = Line::styled(line.to_string(), selected());
        }
        put(buf, clip, clip.x, y, &line);
    }
    if workers.len() > shown {
        let more = format!("+{} more, Tab to look", workers.len() - shown);
        put(
            buf,
            clip,
            clip.x,
            clip.bottom() - 1,
            &Line::styled(more, ink(MUTED)),
        );
    }
}

/// The workers in one row, for narrow windows.
pub fn strip(app: &App, area: Rect, buf: &mut Buffer) {
    let board = app.board();
    let mut x = area.x + 1;
    for (at, lane) in board.iter().enumerate().skip(1) {
        let style = if app.focus == lane.id {
            selected()
        } else {
            ink(FG)
        };
        let line = Line::from(vec![
            mark(app, lane),
            Span::raw(" "),
            Span::styled(lane.role.clone(), style),
            Span::raw("   "),
        ]);
        let size = line.width() as u16;
        // Everyone but the last leaves room for the count.
        let after = if at + 1 == board.len() { 0 } else { 11 };
        if at > 1 && x.saturating_add(size + after) > area.right() + 3 {
            let more = format!("+{} more", board.len() - at);
            put(buf, area, x, area.y, &Line::styled(more, ink(MUTED)));
            return;
        }
        put(buf, area, x, area.y, &line);
        x = x.saturating_add(size);
    }
}

fn pad(text: &str, room: usize) -> String {
    " ".repeat(room.saturating_sub(width(text)))
}

fn mark(app: &App, lane: &Lane) -> Span<'static> {
    if app.asks.iter().any(|ask| ask.lane == lane.id) {
        return Span::styled("!", ink(WARN).add_modifier(Modifier::BOLD));
    }
    match lane.status {
        Status::Idle => Span::styled("○", ink(MUTED)),
        Status::Working => Span::styled("●", ink(LILAC)),
        Status::Closed(status) => verdict(status),
    }
}

/// The mark for how a lane ended.
#[must_use]
pub fn verdict(status: LaneStatus) -> Span<'static> {
    match status {
        LaneStatus::Running | LaneStatus::Done => Span::styled("✓", ink(OK)),
        LaneStatus::Failed => Span::styled("✗", ink(ERR)),
        LaneStatus::Cancelled => Span::styled("■", ink(MUTED)),
    }
}

/// What a worker is up to, in a few words.
fn doing(app: &App, lane: &Lane) -> String {
    if app.asks.iter().any(|ask| ask.lane == lane.id) {
        return "needs your OK".into();
    }
    match lane.status {
        Status::Closed(LaneStatus::Failed) => return "failed".into(),
        Status::Closed(LaneStatus::Cancelled) => return "stopped".into(),
        Status::Closed(_) => return "done".into(),
        Status::Idle | Status::Working => {}
    }
    match lane.entries.last().map(|entry| &entry.item) {
        Some(Item::Tool { name, detail, .. }) => format!("{name} {detail}"),
        Some(Item::Text(text)) => last_line(text).replace(['`', '*'], ""),
        Some(Item::Thought(_)) => "thinking".into(),
        Some(Item::Image(path)) => path.clone(),
        _ => lane.seat(),
    }
}

fn last_line(text: &str) -> String {
    let from = text.char_indices().rev().nth(300).map_or(0, |(at, _)| at);
    text[from..]
        .lines()
        .rev()
        .map(one_line)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyCode;

    use super::*;
    use crate::{
        event::{AgentEvent, EngineEvent, PermissionRequest, ToolKind},
        tui::testing::*,
    };

    fn busy(workers: u32) -> (App, Instant) {
        let (mut app, now) = app();
        send(&mut app, "go", now);
        for id in 1..=workers {
            open(&mut app, id, "tukang", now);
        }
        (app, now)
    }

    fn ask(app: &mut App, now: Instant) {
        let (reply, _answer) = std::sync::mpsc::channel();
        let request = PermissionRequest {
            title: "Bash".into(),
            detail: "ls".into(),
            kind: ToolKind::Execute,
        };
        let event = EngineEvent::Permission {
            lane: 1,
            request,
            reply,
        };
        app.on_event(event, now);
    }

    #[test]
    fn the_box_sits_in_the_top_right_corner_and_is_as_tall_as_its_content() {
        let (app, now) = busy(2);
        let text = screen(&app, 120, 36, now + secs(65));
        let rows: Vec<&str> = text.lines().collect();
        assert!(
            rows[0].ends_with('╮') && rows[0].contains(" crew "),
            "{text}"
        );
        for row in &rows[1..3] {
            assert!(row.contains("● tukang  antigravity:m1"), "{text}");
            assert!(row.ends_with("1:05 │"), "{text}");
        }
        assert!(rows[3].ends_with('╯') && rows[4].trim_end().len() < 80);
    }

    #[test]
    fn it_covers_neither_the_conversation_nor_the_text_field() {
        let (mut app, now) = busy(1);
        let words = (0..400).map(|n| format!("w{n} ")).collect::<String>();
        agent(&mut app, 0, AgentEvent::Text { text: words }, now);
        for (w, h) in [(90, 20), (120, 36), (200, 60)] {
            let buf = frame(&app, w, h, now);
            let rect = place(&app, Rect::new(0, 0, w, h - 5)).unwrap();
            for y in 0..h - 5 {
                for x in rect.x - 1..w {
                    let cell = &buf[(x, y)];
                    assert!(rect.contains((x, y).into()) || cell.symbol() == " ");
                }
            }
            // The text field and the status line keep the whole width.
            assert_eq!(buf[(0, h - 4)].symbol(), "╭");
            assert_eq!(buf[(w - 1, h - 4)].symbol(), "╮");
        }
    }

    #[test]
    fn it_is_gone_without_workers() {
        let (app, now) = busy(0);
        assert!(!screen(&app, 120, 36, now).contains("crew ─"));
    }

    #[test]
    fn a_big_crew_is_counted_and_keeps_the_worker_on_screen() {
        let (mut app, now) = busy(9);
        open(&mut app, 10, "seniman", now);
        let text = screen(&app, 120, 36, now);
        assert!(text.contains("+4 more, Tab to look") && !text.contains("● seniman"));
        app.focus = 10;
        let text = screen(&app, 120, 36, now);
        assert!(text.contains("● seniman"), "{text}");
        // Five rows leave room for two workers and the count.
        let rect = place(&app, Rect::new(0, 0, 120, 6)).unwrap();
        assert_eq!(rect.height, 5);
    }

    #[test]
    fn narrow_windows_get_a_strip() {
        let (mut app, now) = busy(2);
        close(&mut app, 2, LaneStatus::Done, now);
        let text = screen(&app, 80, 24, now);
        assert!(text.starts_with(" ● tukang   ✓ tukang "), "{text}");
        assert!(!text.contains("crew ─"));
        press(&mut app, KeyCode::Tab, now);
        assert_eq!(frame(&app, 80, 24, now)[(3, 0)].bg, PURPLE);
        let (app, now) = busy(9);
        let text = screen(&app, 60, 24, now);
        assert!(text.lines().next().unwrap().contains("+5 more"), "{text}");
    }

    #[test]
    fn a_worker_that_waits_for_the_user_says_so() {
        let (mut app, now) = busy(1);
        ask(&mut app, now);
        assert!(screen(&app, 80, 24, now).contains("! tukang"));
        let text = screen(&app, 120, 36, now);
        assert!(text.contains("! tukang  needs your OK"), "{text}");
    }

    #[test]
    fn endings_read_differently() {
        let (mut app, now) = busy(3);
        for (id, status) in [
            (1, LaneStatus::Done),
            (2, LaneStatus::Failed),
            (3, LaneStatus::Cancelled),
        ] {
            close(&mut app, id, status, now);
        }
        let text = screen(&app, 120, 40, now);
        for part in ["✓ tukang  done", "✗ tukang  failed", "■ tukang  stopped"] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        app.lanes[1].status = Status::Idle;
        assert!(screen(&app, 120, 40, now).contains("○ tukang"));
    }

    #[test]
    fn activity_follows_the_last_event() {
        let (mut app, now) = busy(1);
        let mut after = |event: AgentEvent| {
            agent(&mut app, 1, event, now);
            doing(&app, app.lane(1).unwrap())
        };
        let text = "one\n**two** `x`\n\n".into();
        assert_eq!(after(AgentEvent::Text { text }), "two x");
        let tool = AgentEvent::ToolStart {
            id: "1".into(),
            name: "Bash".into(),
            detail: "cargo test".into(),
        };
        assert_eq!(after(tool), "Bash cargo test");
        assert_eq!(after(AgentEvent::Thought { text: "hm".into() }), "thinking");
        let path = "a.png".into();
        assert_eq!(after(AgentEvent::Image { path }), "a.png");
    }

    #[test]
    fn only_the_spinner_and_the_clocks_move() {
        let (mut app, now) = busy(1);
        let (a, b) = (
            frame(&app, 120, 36, now + ms(2000)),
            frame(&app, 120, 36, now + ms(2400)),
        );
        let moved = a.content.iter().zip(&b.content).filter(|(a, b)| a != b);
        assert_eq!(moved.count(), 1);
        close(&mut app, 1, LaneStatus::Done, now);
        app.on_event(EngineEvent::TurnFinished { error: None }, now);
        assert_eq!(
            frame(&app, 120, 36, now + secs(2)),
            frame(&app, 120, 36, now + secs(3))
        );
    }
}
