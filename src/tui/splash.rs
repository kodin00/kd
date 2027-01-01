//! The batik backdrop, the `kd` wordmark and the welcome screen.

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
};

use super::{
    state::{App, parse_spec},
    text::{Fold, clean, put, truncate, width, wrap},
    theme::{Depth, Rgb, Theme, glyph, ink},
};

/// Half the repeat of the kawung motif, in braille dots. Must be a multiple of four.
const KAWUNG: i32 = 16;

/// The letters, one character per pixel. Two pixels share a cell vertically.
const LETTERS: [&str; 16] = [
    "####.....................####",
    "####.....................####",
    "####.....................####",
    "####.....................####",
    "####.....................####",
    "####.....####......##########",
    "####....####.....############",
    "####...####.....#####....####",
    "####..####......####.....####",
    "####.####.......####.....####",
    "########........####.....####",
    "#########.......####.....####",
    "####.#####......####.....####",
    "####..#####.....#####....####",
    "####...#####.....############",
    "####....#####......##########",
];
const MARK_W: u16 = 31;
const MARK_H: u16 = 9;

/// Whether the canting leaves a dot of wax here. Kawung is a lattice of overlapping circles whose
/// overlaps are the petals of the sugar palm fruit.
fn wax(x: i32, y: i32) -> bool {
    let side = KAWUNG as f32;
    let (cx, cy) = (x.div_euclid(KAWUNG), y.div_euclid(KAWUNG));
    let (mut best, mut second) = (f32::MIN, f32::MIN);
    for i in cx - 1..=cx + 2 {
        for j in cy - 1..=cy + 2 {
            if (i + j).rem_euclid(2) != 0 {
                continue;
            }
            let (dx, dy) = ((x - i * KAWUNG) as f32, (y - j * KAWUNG) as f32);
            let inside = side - dx.hypot(dy);
            if inside > best {
                (best, second) = (inside, best);
            } else if inside > second {
                second = inside;
            }
        }
    }
    let core = side * (1.0 - std::f32::consts::FRAC_1_SQRT_2);
    let outline = (1.1..=2.3).contains(&second);
    let seed = second > core - 0.9;
    // A small bead between the petals, at each circle's centre.
    let bead = (side - best) < 1.3;
    outline || seed || bead
}

/// Fills the blank cells of `area` with the motif. `paint` picks the colour, or skips the cell.
pub fn kawung(buf: &mut Buffer, area: Rect, mut paint: impl FnMut(u16, u16) -> Option<Rgb>) {
    const DOTS: [[u32; 2]; 4] = [[0x01, 0x08], [0x02, 0x10], [0x04, 0x20], [0x40, 0x80]];
    let (cols, rows) = (KAWUNG as usize, KAWUNG as usize / 2);
    let mut tile = vec![' '; cols * rows];
    for (at, cell) in tile.iter_mut().enumerate() {
        let (x, y) = ((at % cols * 2) as i32, (at / cols * 4) as i32);
        let mut bits = 0;
        for (dy, row) in DOTS.iter().enumerate() {
            for (dx, bit) in row.iter().enumerate() {
                if wax(x + dx as i32, y + dy as i32) {
                    bits |= bit;
                }
            }
        }
        if bits != 0 {
            *cell = char::from_u32(0x2800 + bits).unwrap_or(' ');
        }
    }
    let area = area.intersection(buf.area);
    for y in 0..area.height {
        for x in 0..area.width {
            let symbol = tile[y as usize % rows * cols + x as usize % cols];
            if symbol != ' '
                && let Some(color) = paint(x, y)
                && let Some(cell) = buf.cell_mut((area.x + x, area.y + y))
                && cell.symbol() == " "
            {
                cell.set_char(symbol).set_fg(color.into());
            }
        }
    }
}

fn lit(x: i32, y: i32) -> bool {
    usize::try_from(y)
        .ok()
        .and_then(|y| LETTERS.get(y))
        .zip(usize::try_from(x).ok())
        .and_then(|(row, x)| row.as_bytes().get(x))
        == Some(&b'#')
}

/// Draws the wordmark with its top left corner at `at`. `shown` wipes it in from the left.
fn wordmark(buf: &mut Buffer, at: (u16, u16), theme: &Theme, shown: f32, drift: f32) {
    let edge = (shown * 42.0) as i32;
    let pixel = |x: i32, y: i32| -> Option<Rgb> {
        let slant = x + y / 2;
        if slant >= edge {
            return None;
        }
        let t = (x as f32 + y as f32 * 0.6) / 38.0 + drift;
        if lit(x, y) {
            let face = theme.sweep(t);
            // The wipe leaves a hot edge, like a tube striking.
            return Some(if edge - slant < 3 && shown < 1.0 {
                face.mix(theme.fg, 0.8)
            } else {
                face
            });
        }
        // A short extrusion down and to the right.
        (lit(x - 1, y - 1) || lit(x - 2, y - 2)).then(|| theme.sweep(t + 0.12).mix(theme.bg, 0.68))
    };
    for row in 0..MARK_H {
        for col in 0..MARK_W {
            let (x, y) = (i32::from(col), i32::from(row) * 2);
            let (symbol, style) = match (pixel(x, y), pixel(x, y + 1)) {
                (None, None) => continue,
                (Some(a), None) => ("▀", ink(a)),
                (None, Some(b)) => ("▄", ink(b)),
                (Some(a), Some(b)) if lit(x, y) && lit(x, y + 1) => ("█", ink(a.mix(b, 0.5))),
                (Some(a), Some(b)) => ("▀", ink(a).bg(b.into())),
            };
            put(
                buf,
                buf.area,
                at.0 + col,
                at.1 + row,
                &Line::styled(symbol, style),
            );
        }
    }
}

/// One centred row of the welcome screen.
enum Row {
    Blank,
    Mark,
    Text(Line<'static>),
}

/// The screen before the first prompt. `progress` runs from 0 to 1 while it opens.
pub fn welcome(app: &App, area: Rect, buf: &mut Buffer, progress: f32) {
    let theme = &app.theme;
    let rows = content(app, area);
    let height: u16 = rows.iter().map(row_height).sum();
    let top = area.y + (area.height - height.min(area.height)) / 2;
    let mut taken = vec![0; usize::from(area.height)];
    let mut y = top;
    for row in &rows {
        let size = match row {
            Row::Text(line) => line.width() as u16,
            Row::Mark => MARK_W,
            Row::Blank => 0,
        };
        for at in y..y + row_height(row) {
            if let Some(cell) = taken.get_mut(usize::from(at - area.y)) {
                *cell = size;
            }
        }
        match row {
            Row::Blank => {}
            Row::Mark => {
                let x = area.x + area.width.saturating_sub(MARK_W - 2) / 2;
                let shown = ((progress - 0.15) / 0.55).clamp(0.0, 1.0);
                wordmark(buf, (x, y), theme, shown, (1.0 - progress) * 0.5);
            }
            Row::Text(line) => {
                let fade = ((progress - 0.55) / 0.35).clamp(0.0, 1.0);
                let mut line = line.clone();
                for style in line.spans.iter_mut().map(|span| &mut span.style) {
                    if let Some(Color::Rgb(r, g, b)) = style.fg {
                        style.fg = Some(theme.bg.mix(Rgb(r, g, b), fade).into());
                    }
                }
                if fade > 0.0 {
                    let x = area.x + area.width.saturating_sub(size) / 2;
                    put(buf, area, x, y, &line);
                }
            }
        }
        y += row_height(row);
    }
    backdrop(app, area, buf, progress, &taken);
}

/// The motif opens from the middle and settles, staying dark behind the text.
fn backdrop(app: &App, area: Rect, buf: &mut Buffer, progress: f32, taken: &[u16]) {
    let theme = &app.theme;
    let (w, h) = (f32::from(area.width), f32::from(area.height));
    let reach = w.hypot(h * 2.0) / 2.0 * (1.0 - (1.0 - progress).powi(2)) * 1.15;
    // Keep clear of the text on this row and the two next to it.
    let clear = |y: u16| {
        let y = usize::from(y);
        let near = taken[y.saturating_sub(1)..(y + 2).min(taken.len())].iter();
        f32::from(near.copied().max().unwrap_or(0)) / 2.0
    };
    kawung(buf, area, |x, y| {
        let (dx, dy) = (f32::from(x) + 0.5 - w / 2.0, f32::from(y) + 0.5 - h / 2.0);
        let half = clear(y);
        let out = dx.abs() - half - 3.0;
        let distance = dx.hypot(dy * 2.0);
        if distance > reach || (half > 0.0 && out < 0.0) {
            return None;
        }
        let rest = 0.12 + 0.34 * (distance / (w / 2.0)).min(1.0).powi(2);
        let crest = (1.0 - (reach - distance) / 14.0).clamp(0.0, 1.0) * (1.0 - progress);
        let hue = theme.sweep((f32::from(x) / w + f32::from(y) / h) / 2.0);
        Some(theme.bg.mix(hue, rest + crest * 0.9))
    });
    // Neon light on the wet street. Skipped where the steps would show.
    if app.depth == Depth::True && area.height >= MARK_H {
        let reach = 30.0;
        for y in 0..area.height {
            for x in 0..area.width {
                let (dx, dy) = (f32::from(x) - w / 2.0, f32::from(y) - h / 2.0 + 3.0);
                let glow = 1.0 - dx.hypot(dy * 2.2) / reach;
                if glow > 0.0
                    && let Some(cell) = buf.cell_mut((area.x + x, area.y + y))
                    && cell.bg == theme.bg.into()
                {
                    let hue = theme.sweep(0.5 + dx / 40.0);
                    let light = glow * glow * 0.16 * progress;
                    cell.set_bg(theme.bg.mix(hue, light).into());
                }
            }
        }
    }
}

const fn row_height(row: &Row) -> u16 {
    match row {
        Row::Mark => MARK_H,
        _ => 1,
    }
}

/// Picks what fits, most important first.
fn content(app: &App, area: Rect) -> Vec<Row> {
    let theme = &app.theme;
    let room = usize::from(area.width.saturating_sub(4));
    let mark = area.height >= MARK_H + 2 && area.width >= MARK_W + 4;
    let mut rows = Vec::new();
    if mark {
        rows.push(Row::Mark);
        if area.height >= 20 {
            rows.push(Row::Blank);
        }
    }
    let name = "K E R J A I N   D O N G";
    rows.push(Row::Text(if room >= width(name) {
        gradient(name, theme)
    } else {
        gradient("kd", theme)
    }));
    let mut left = usize::from(area.height)
        .saturating_sub(usize::from(rows.iter().map(row_height).sum::<u16>()));
    let mut add = |block: Vec<Row>| {
        if block.len() <= left {
            left -= block.len();
            rows.extend(block);
        }
    };
    let quiet =
        |text: &str, color| Row::Text(Line::from(Span::styled(truncate(text, room), ink(color))));
    add(vec![quiet("just get it done, c'mon", theme.muted)]);
    let notices: Vec<Row> = app
        .mandor()
        .entries
        .iter()
        .filter_map(|entry| match &entry.item {
            super::state::Item::Notice(text) => Some(clean(text)),
            _ => None,
        })
        .flat_map(|text| {
            wrap(
                &[Span::styled(text.replace('\n', " "), ink(theme.warn))],
                room.min(70),
                &[Span::styled("! ", ink(theme.warn))],
                &[Span::raw("  ")],
                Fold::Words,
            )
        })
        .map(Row::Text)
        .collect();
    if !notices.is_empty() {
        add(std::iter::once(Row::Blank).chain(notices).collect());
    }
    if let Some(crew) = lineup(app, room) {
        add(crew);
    }
    add(vec![
        Row::Blank,
        quiet(
            "Type a job and press Enter   / for commands   Shift+Tab for mode",
            theme.faint,
        ),
    ]);
    rows
}

/// The crew, one seat per row with aligned columns.
fn lineup(app: &App, room: usize) -> Option<Vec<Row>> {
    let theme = &app.theme;
    let role_w = app.crew.iter().map(|(role, _)| width(role)).max()?;
    let cells: Vec<_> = app
        .crew
        .iter()
        .filter_map(|(role, spec)| {
            let (provider, model) = parse_spec(spec)?;
            let label = match model {
                Some(model) => format!("{} · {model}", provider.label()),
                None => provider.label().to_string(),
            };
            Some((role, provider, label))
        })
        .collect();
    let label_w = cells.iter().map(|(.., label)| width(label)).max()?;
    if role_w + label_w + 5 > room {
        return None;
    }
    let rows = cells.into_iter().map(|(role, provider, label)| {
        let color = theme.provider(provider);
        Row::Text(Line::from(vec![
            Span::styled(format!("{} ", glyph(provider)), ink(color)),
            Span::styled(
                format!("{role:<role_w$}   "),
                ink(theme.fg).add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("{label:<label_w$}"), ink(theme.muted)),
        ]))
    });
    Some(std::iter::once(Row::Blank).chain(rows).collect())
}

/// Text coloured with the theme's sweep, one span per character.
#[must_use]
pub fn gradient(text: &str, theme: &Theme) -> Line<'static> {
    let count = text.chars().count().max(2);
    let style = Style::new().add_modifier(Modifier::BOLD);
    text.chars()
        .enumerate()
        .map(|(i, c)| {
            let color = theme.sweep(i as f32 / (count - 1) as f32);
            Span::styled(c.to_string(), style.fg(color.into()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::{state::SPLASH, testing::*};

    #[test]
    fn letters_are_aligned() {
        assert!(LETTERS.iter().all(|row| row.len() == 29));
        assert!(lit(0, 0) && !lit(-1, 0) && !lit(0, -1) && !lit(29, 0) && !lit(0, 16));
    }

    #[test]
    fn the_motif_repeats_and_is_symmetric() {
        for (x, y) in [(3, 5), (11, 2), (16, 0), (30, 9)] {
            assert_eq!(wax(x, y), wax(x + 2 * KAWUNG, y));
            assert_eq!(wax(x, y), wax(x + KAWUNG, y + KAWUNG));
            assert_eq!(wax(x, y), wax(-x, y));
            assert_eq!(wax(x, y), wax(y, x));
        }
        assert!(wax(0, 0));
    }

    #[test]
    fn the_welcome_screen_opens_up() {
        let (app, now) = app();
        let first = screen(&app, 120, 36, now);
        assert!(!first.contains("K E R J A I N") && !first.contains('█'));
        let middle = screen(&app, 120, 36, now + SPLASH / 2);
        let last = screen(&app, 120, 36, now + SPLASH);
        let ink = |text: &str| text.chars().filter(|c| *c == '█').count();
        assert!(ink(&first) < ink(&middle) && ink(&middle) < ink(&last));
        for part in [
            "K E R J A I N   D O N G",
            "just get it done",
            "! boot warning",
            "Claude Code · opus",
            "Type a job",
        ] {
            assert!(last.contains(part), "{part}\n{last}");
        }
    }

    #[test]
    fn the_welcome_screen_drops_what_does_not_fit() {
        let (app, now) = app();
        let now = now + SPLASH;
        let small = screen(&app, 80, 24, now);
        assert!(small.contains('█') && small.contains("boot warning"));
        let tiny = screen(&app, 30, 12, now);
        assert!(!tiny.contains('█') && tiny.contains("K E R J A I N"));
        assert!(screen(&app, 20, 12, now).contains("kd"));
    }

    #[test]
    fn a_strange_crew_is_left_out() {
        let (mut app, now) = app();
        app.crew = vec![("odd".into(), "llama".into())];
        assert!(!screen(&app, 80, 30, now + SPLASH).contains("odd"));
    }
}
