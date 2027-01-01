//! The permission prompt. Everything the agent wants to do is spelled out, never cut silently.

use std::time::Instant;

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Clear, Widget},
};

use super::{
    board::outline,
    state::{App, MIN_ASK, readable},
    text::{Fold, put, truncate, wrap},
    theme::{Rgb, chip, glyph, ink},
};

/// Draws the front of the permission queue over everything else.
pub fn draw(app: &App, area: Rect, buf: &mut Buffer, now: Instant) {
    let Some(ask) = app.asks.front() else {
        return;
    };
    let theme = &app.theme;
    if !readable(area) {
        let style = chip(theme, theme.warn);
        Clear.render(area, buf);
        buf.set_style(area, style);
        let text = "Permission needed. Make the window bigger to read it, or Ctrl+C to stop.";
        let lines = wrap(
            &[Span::styled(text, style)],
            area.width.into(),
            &[],
            &[],
            Fold::Words,
        );
        for (y, line) in (area.y..).zip(&lines) {
            put(buf, area, area.x, y, line);
        }
        return;
    }
    dim(buf, area, app);

    let w = (area.width - 4).clamp(MIN_ASK.0 - 2, 88);
    let inner = usize::from(w) - 4;
    let strong = ink(theme.warn).add_modifier(Modifier::BOLD);
    let title = Span::styled(ask.title.clone(), strong);
    let mut body = wrap(&[title], inner, &[], &[], Fold::Anywhere);
    let bar = [Span::styled("▎ ", ink(theme.warn.mix(theme.bg, 0.4)))];
    for raw in ask.detail.split('\n') {
        let text = Span::styled(raw.to_string(), ink(theme.fg));
        body.extend(wrap(&[text], inner, &bar, &bar, Fold::Anywhere));
    }

    // Borders, who asks, a gap, what is left below, the keys.
    let chrome = 6;
    let h = (body.len() as u16)
        .saturating_add(chrome)
        .min(area.height.saturating_sub(2).max(MIN_ASK.1 - 1));
    let rows = usize::from(h - chrome);
    let rect = Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    );
    let max = body.len().saturating_sub(rows);
    let top = ask.scroll.min(max);
    let mut view = app.view.get();
    view.modal_max = max;
    app.view.set(view);

    Clear.render(rect, buf);
    buf.set_style(
        rect,
        Style::new().fg(theme.fg.into()).bg(theme.raised.into()),
    );
    let beat = app.clock(now).as_secs_f32() * 0.4;
    outline(buf, rect, |at| {
        theme
            .warn
            .mix(theme.sweep[0], ((at * 2.0 - beat).sin() + 1.0) / 2.0)
    });
    let x = rect.x + 2;
    let clip = Rect::new(x, rect.y, w - 4, h);
    let heading = match app.asks.len() {
        1 => " PERMISSION ".to_string(),
        n => format!(" PERMISSION 1 of {n} "),
    };
    put(
        buf,
        clip,
        x,
        rect.y,
        &Line::styled(heading, chip(theme, theme.warn)),
    );
    let color = ask.provider.map_or(theme.fg, |id| theme.provider(id));
    let who = Line::from(vec![
        Span::styled(format!("{} ", ask.provider.map_or("?", glyph)), ink(color)),
        Span::styled(
            truncate(&ask.role, 20),
            ink(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" wants to use", ink(theme.muted)),
    ]);
    put(buf, clip, x, rect.y + 1, &who);
    for (y, line) in (rect.y + 2..).zip(body.iter().skip(top).take(rows)) {
        put(buf, clip, x, y, line);
    }
    let below = max - top;
    if max > 0 {
        let more = match below {
            0 => format!("↑ {top} more above, Up to read"),
            _ => format!("↓ {below} more below, Down to read"),
        };
        put(buf, clip, x, rect.bottom() - 4, &Line::styled(more, strong));
    }
    let keys = keys(app, &ask.title, inner, ask.ready(now));
    put(buf, clip, x, rect.bottom() - 2, &keys);
}

fn keys(app: &App, title: &str, room: usize, ready: bool) -> Line<'static> {
    let theme = &app.theme;
    // The session answer covers every later call of that tool, so the label says so.
    let always = format!("every \"{}\" this session", truncate(title, 18));
    let labels = if room >= 32 + always.len() {
        ["allow once", &always, "deny"]
    } else if room >= 48 {
        ["allow once", "allow this session", "deny"]
    } else {
        ["once", "session", "deny"]
    };
    let colors = [theme.ok, theme.warn, theme.err];
    let mut spans = Vec::new();
    for ((key, label), color) in ["y", "a", "n"].iter().zip(labels).zip(colors) {
        let (key_style, text) = if ready {
            (chip(theme, color), theme.fg)
        } else {
            (ink(theme.muted), theme.muted)
        };
        let (key, label) = if room >= 48 {
            (format!(" {key} "), format!(" {label}  "))
        } else {
            ((*key).to_string(), format!(" {label} "))
        };
        spans.push(Span::styled(key, key_style));
        spans.push(Span::styled(label, ink(text)));
    }
    Line::from(spans)
}

/// Turns the lights down behind the prompt.
fn dim(buf: &mut Buffer, area: Rect, app: &App) {
    let down = |color: Color| match color {
        Color::Rgb(r, g, b) => Rgb(r, g, b).mix(app.theme.bg, 0.6).into(),
        other => other,
    };
    for at in area.intersection(buf.area).positions() {
        if let Some(cell) = buf.cell_mut(at) {
            cell.fg = down(cell.fg);
            cell.bg = down(cell.bg);
        }
    }
}
