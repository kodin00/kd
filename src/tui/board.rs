//! Papan kru, the crew board: one live card per lane.

use std::time::Instant;

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
};

use crate::event::{LaneStatus, MANDOR};

use super::{
    splash::{gradient, kawung},
    state::{App, Item, Lane, Status, parse_spec},
    text::{clock, count, one_line, put, truncate, width},
    theme::{Rgb, Theme, chip, glyph, ink},
};

const CARD: u16 = 5;
const SLIM: u16 = 2;
const SPINNER: [&str; 8] = ["⣷", "⣯", "⣟", "⡿", "⢿", "⣻", "⣽", "⣾"];
/// What the crew is up to, the way Jakarta would put it.
const VERBS: [&str; 12] = [
    "ngoding",
    "gaspol",
    "ngulik",
    "nyari bug",
    "mikir keras",
    "ngopi dulu",
    "bentar ya",
    "otw",
    "ngebut",
    "beres-beres",
    "nge-grep",
    "dikit lagi",
];

/// The current spinner frame.
#[must_use]
pub fn spinner(app: &App, now: Instant) -> &'static str {
    SPINNER[(app.clock(now).as_millis() / 90) as usize % SPINNER.len()]
}

/// A casual status verb that changes every few seconds and differs between lanes.
#[must_use]
pub fn verb(lane: &Lane, now: Instant) -> &'static str {
    let step = lane.elapsed(now).as_secs() / 4 + u64::from(lane.id) * 5;
    VERBS[step as usize % VERBS.len()]
}

/// The glyph for a tool, by what its name suggests.
#[must_use]
pub fn tool_glyph(name: &str) -> &'static str {
    let name = name.to_ascii_lowercase();
    let has = |words: &[&str]| words.iter().any(|word| name.contains(word));
    if has(&["edit", "write", "patch", "create"]) {
        "✎"
    } else if has(&["image", "draw"]) {
        "▣"
    } else if has(&["bash", "run", "exec", "shell", "command", "terminal"]) {
        "❯"
    } else if has(&["search", "grep", "glob", "find", "fetch", "web"]) {
        "⌕"
    } else if has(&["read", "view", "list"]) {
        "◎"
    } else if has(&["delegate", "task", "agent", "crew"]) {
        "◢"
    } else {
        "◇"
    }
}

/// One line on the last thing a lane did.
#[must_use]
pub fn activity(lane: &Lane) -> String {
    let tail = |text: &str| {
        let from = text.char_indices().rev().nth(300).map_or(0, |(at, _)| at);
        text[from..]
            .lines()
            .rev()
            .map(one_line)
            .find(|line| !line.is_empty())
            .unwrap_or_default()
    };
    match lane.entries.last().map(|entry| &entry.item) {
        Some(Item::Tool { name, detail, .. }) => {
            format!("{} {name} {detail}", tool_glyph(name))
        }
        Some(Item::Text(text)) => tail(text).replace(['`', '*'], ""),
        Some(Item::Thought(text)) => format!("∴ {}", tail(text)),
        Some(Item::Image(path)) => format!("▣ {path}"),
        Some(Item::Sent { role, .. }) => format!("◢◤ sent {role}"),
        Some(Item::Back { role, .. }) => format!("{role} reported back"),
        Some(Item::Error(text)) => tail(text),
        Some(Item::Task(title)) => title.clone(),
        Some(Item::User(_) | Item::Notice(_) | Item::TurnEnd(_)) | None => String::new(),
    }
}

/// The state of a lane in a word, and its colour.
fn state(app: &App, lane: &Lane, now: Instant) -> (String, Rgb) {
    let theme = &app.theme;
    if app.asks.iter().any(|ask| ask.lane == lane.id) {
        return ("needs your OK".into(), theme.warn);
    }
    match lane.status {
        Status::Idle => ("standby".into(), theme.faint),
        Status::Working => (
            format!("{}…", verb(lane, now)),
            theme.provider(lane.provider),
        ),
        Status::Closed(LaneStatus::Running | LaneStatus::Done) => ("beres".into(), theme.ok),
        Status::Closed(LaneStatus::Failed) => ("failed".into(), theme.err),
        Status::Closed(LaneStatus::Cancelled) => ("stopped".into(), theme.muted),
    }
}

fn mark(app: &App, lane: &Lane, now: Instant) -> Span<'static> {
    let theme = &app.theme;
    match lane.status {
        Status::Idle => Span::styled("○", ink(theme.faint)),
        Status::Working => Span::styled(spinner(app, now), ink(theme.provider(lane.provider))),
        Status::Closed(status) => verdict(status, theme),
    }
}

/// The mark for how a lane ended.
#[must_use]
pub fn verdict(status: LaneStatus, theme: &Theme) -> Span<'static> {
    match status {
        LaneStatus::Running | LaneStatus::Done => Span::styled("✓", ink(theme.ok)),
        LaneStatus::Failed => Span::styled("✗", ink(theme.err)),
        LaneStatus::Cancelled => Span::styled("■", ink(theme.muted)),
    }
}

/// Draws a rounded box. `paint` gets the position along the edge in `0..1`, clockwise.
pub fn outline(buf: &mut Buffer, rect: Rect, paint: impl Fn(f32) -> Rgb) {
    if rect.width < 2 || rect.height < 2 {
        return;
    }
    let (w, h) = (rect.width - 1, rect.height - 1);
    let total = f32::from(w) * 2.0 + f32::from(h) * 4.0;
    for y in 0..=h {
        for x in 0..=w {
            let symbol = match (x, y) {
                (0, 0) => "╭",
                (x, 0) if x == w => "╮",
                (0, y) if y == h => "╰",
                (x, y) if x == w && y == h => "╯",
                (_, y) if y == 0 || y == h => "─",
                (x, _) if x == 0 || x == w => "│",
                _ => continue,
            };
            let (fx, fy) = (f32::from(x), f32::from(y) * 2.0);
            let (fw, fh) = (f32::from(w), f32::from(h) * 2.0);
            let along = if y == 0 {
                fx
            } else if x == w {
                fw + fy
            } else if y == h {
                fw + fh + (fw - fx)
            } else {
                2.0 * fw + fh + (fh - fy)
            };
            let line = Line::styled(symbol, ink(paint(along / total)));
            put(buf, rect, rect.x + x, rect.y + y, &line);
        }
    }
}

/// Draws the board into `area`.
pub fn draw(app: &App, area: Rect, buf: &mut Buffer, now: Instant) {
    let theme = &app.theme;
    buf.set_style(area, Style::new().bg(theme.panel.into()));
    let inner = Rect::new(
        area.x + 1,
        area.y,
        area.width.saturating_sub(2),
        area.height,
    );
    put(
        buf,
        inner,
        inner.x + 1,
        inner.y,
        &gradient("PAPAN KRU", theme),
    );
    let lanes = app.board();
    let working = lanes
        .iter()
        .filter(|lane| lane.status == Status::Working)
        .count();
    if working > 0 {
        let text = format!("{working} working");
        let x = inner.right().saturating_sub(width(&text) as u16 + 1);
        put(
            buf,
            inner,
            x,
            inner.y,
            &Line::styled(text, ink(theme.muted)),
        );
    }

    let bench = app.bench();
    let mut y = inner.y + 2;
    let bottom = inner.bottom();
    let bench_h = if bench.is_empty() {
        0
    } else {
        bench.len() as u16 + 1
    };
    // Full cards while there is room for a slim row each for everyone behind them.
    for (at, lane) in lanes.iter().enumerate() {
        let behind = (lanes.len() - at - 1) as u16;
        let left = bottom.saturating_sub(y);
        if left >= CARD + behind * SLIM + bench_h.min(left / 3) {
            card(
                app,
                lane,
                Rect::new(inner.x, y, inner.width, CARD),
                buf,
                now,
            );
            y += CARD;
        } else if left > SLIM || (behind == 0 && left == SLIM) {
            slim(
                app,
                lane,
                Rect::new(inner.x, y, inner.width, SLIM),
                buf,
                now,
            );
            y += SLIM;
        } else {
            let text = format!("+{} more, Tab to look", behind + 1);
            put(
                buf,
                inner,
                inner.x + 1,
                y,
                &Line::styled(text, ink(theme.muted)),
            );
            y += 1;
            break;
        }
    }
    if !bench.is_empty() && y + 1 < bottom {
        y += 1;
        for (role, spec) in bench {
            let provider = parse_spec(spec).map(|(provider, _)| provider);
            let color = provider.map_or(theme.faint, |id| theme.provider(id));
            let line = Line::from(vec![
                Span::styled(
                    format!("{} ", provider.map_or("?", glyph)),
                    ink(color.mix(theme.panel, 0.35)),
                ),
                Span::styled(format!("{role:<9} "), ink(theme.muted)),
                Span::styled(
                    truncate(spec, usize::from(inner.width).saturating_sub(14)),
                    ink(theme.faint),
                ),
            ]);
            if y < bottom {
                put(buf, inner, inner.x + 1, y, &line);
            }
            y += 1;
        }
    }
    let rest = Rect::new(area.x, y + 1, area.width, bottom.saturating_sub(y + 1));
    if y < bottom {
        kawung(buf, rest, |x, row| {
            let depth = f32::from(row) / f32::from(rest.height.max(1));
            let hue = theme.sweep(f32::from(x) / f32::from(rest.width.max(1)));
            Some(theme.panel.mix(hue, 0.05 + 0.17 * depth))
        });
    }
}

fn card(app: &App, lane: &Lane, rect: Rect, buf: &mut Buffer, now: Instant) {
    let theme = &app.theme;
    let color = theme.provider(lane.provider);
    let asking = app.asks.iter().any(|ask| ask.lane == lane.id);
    let viewed = app.focus == lane.id && lane.id != MANDOR;
    let working = lane.status == Status::Working;
    // A light chases round the edge of whoever is working.
    let beat = lane.elapsed(now).as_secs_f32() / 3.2;
    outline(buf, rect, |at| {
        if asking {
            let blink = (app.clock(now).as_secs_f32() * 4.0).sin() * 0.5 + 0.5;
            return theme.warn.mix(theme.line, blink * 0.6);
        }
        if working {
            let behind = (beat - at).rem_euclid(1.0);
            let heat = (1.0 - behind / 0.45).max(0.0);
            return theme.line.mix(color, 0.3 + 0.7 * heat);
        }
        if viewed { theme.fg } else { theme.line }
    });
    let clip = Rect::new(
        rect.x + 2,
        rect.y,
        rect.width.saturating_sub(4),
        rect.height,
    );
    let room = usize::from(clip.width);

    let time = if lane.status == Status::Idle {
        String::new()
    } else {
        format!(" {}", clock(lane.elapsed(now)))
    };
    let right = Line::from(vec![
        Span::raw(" "),
        mark(app, lane, now),
        Span::styled(format!("{time} "), ink(theme.muted)),
    ]);
    let right_w = right.width() as u16;
    let pointer = if viewed { "▸ " } else { "" };
    let name = truncate(
        &format!(" {pointer}{} ", lane.role),
        room.saturating_sub(right_w.into()),
    );
    let name_style = ink(if working || viewed {
        theme.fg
    } else {
        theme.muted
    });
    put(
        buf,
        rect,
        clip.x - 1,
        rect.y,
        &Line::styled(name, name_style.add_modifier(Modifier::BOLD)),
    );
    put(
        buf,
        rect,
        (rect.right() - 2).saturating_sub(right_w),
        rect.y,
        &right,
    );

    let badge = format!(" {} {} ", glyph(lane.provider), lane.provider.label());
    let badge_style = if matches!(lane.status, Status::Closed(_) | Status::Idle) {
        ink(color).bg(theme.raised.into())
    } else {
        chip(theme, color)
    };
    let model = truncate(
        lane.model.as_deref().unwrap_or("default"),
        room.saturating_sub(width(&badge) + 1),
    );
    let line = Line::from(vec![
        Span::styled(badge, badge_style),
        Span::styled(format!(" {model}"), ink(theme.muted)),
    ]);
    put(buf, clip, clip.x, rect.y + 1, &line);

    let doing = match activity(lane) {
        text if text.is_empty() && working => "starting up".to_string(),
        text if text.is_empty() => "waiting for a job".to_string(),
        text => text,
    };
    let doing_style = ink(if working { theme.fg } else { theme.faint });
    put(
        buf,
        clip,
        clip.x,
        rect.y + 2,
        &Line::styled(truncate(&doing, room), doing_style),
    );

    let (word, word_color) = state(app, lane, now);
    put(
        buf,
        clip,
        clip.x,
        rect.y + 3,
        &Line::styled(word, ink(word_color).add_modifier(Modifier::ITALIC)),
    );
    let tokens = lane.usage.input_tokens + lane.usage.output_tokens;
    if tokens > 0 {
        let text = format!("{} tok", count(tokens));
        let x = clip.right().saturating_sub(width(&text) as u16);
        put(
            buf,
            clip,
            x,
            rect.y + 3,
            &Line::styled(text, ink(theme.faint)),
        );
    }
}

/// Two rows for when cards do not fit.
fn slim(app: &App, lane: &Lane, rect: Rect, buf: &mut Buffer, now: Instant) {
    let theme = &app.theme;
    let color = theme.provider(lane.provider);
    let (word, word_color) = state(app, lane, now);
    let bar = Span::styled("▌", ink(color));
    let top = Line::from(vec![
        bar.clone(),
        mark(app, lane, now),
        Span::styled(
            format!(" {} ", lane.role),
            ink(theme.fg).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("{} ", glyph(lane.provider)), ink(color)),
        Span::styled(word, ink(word_color)),
    ]);
    let doing = truncate(&activity(lane), usize::from(rect.width).saturating_sub(3));
    let low = Line::from(vec![
        bar,
        Span::styled(format!("  {doing}"), ink(theme.faint)),
    ]);
    put(buf, rect, rect.x, rect.y, &top);
    put(buf, rect, rect.x, rect.y + 1, &low);
}

/// The board folded into one row, for narrow windows.
pub fn strip(app: &App, area: Rect, buf: &mut Buffer, now: Instant) {
    let theme = &app.theme;
    buf.set_style(area, Style::new().bg(theme.panel.into()));
    let lanes = app.board();
    let mut x = area.x + 1;
    for (at, lane) in lanes.iter().enumerate() {
        let (word, word_color) = state(app, lane, now);
        let viewed = app.focus == lane.id && lane.id != MANDOR;
        let name = ink(if viewed { theme.fg } else { theme.muted }).add_modifier(Modifier::BOLD);
        let line = Line::from(vec![
            Span::styled(
                format!("{} ", glyph(lane.provider)),
                ink(theme.provider(lane.provider)),
            ),
            Span::styled(format!("{} ", lane.role), name),
            mark(app, lane, now),
            Span::styled(format!(" {word}   "), ink(word_color)),
        ]);
        let behind = lanes.len() - at;
        if usize::from(x) + line.width() > usize::from(area.right()) && at > 0 {
            let text = format!("+{behind}");
            let x = x.min(area.right().saturating_sub(width(&text) as u16 + 1));
            put(buf, area, x, area.y, &Line::styled(text, ink(theme.muted)));
            return;
        }
        put(buf, area, x, area.y, &line);
        x = x.saturating_add(line.width() as u16);
    }
}
