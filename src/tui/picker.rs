//! The lists behind `/model` and `/login`, one group per provider.

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    text::{Line, Span},
};

use crate::{config::ProviderId, event::ModelInfo};

use super::{
    state::App,
    text::{clean, one_line, put, truncate, width},
    theme::{FG, MUTED, PURPLE, bold, ink, selected},
};

/// The most rows it takes, heading included.
const MAX_ROWS: usize = 18;
/// Heading, a blank row and the keys.
const CHROME: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Model,
    Login,
}

/// What Enter does with a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pick {
    Model(ProviderId, String),
    Login(ProviderId),
}

/// An open list.
#[derive(Debug)]
pub struct Picker {
    pub kind: Kind,
    pub filter: String,
    /// The row the user moved to. `None` stands for the most likely one.
    at: Option<Pick>,
}

/// What a provider answered when asked for its models.
#[derive(Debug)]
pub struct Offer {
    pub provider: ProviderId,
    pub models: Vec<ModelInfo>,
    pub problem: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Row {
    Group(&'static str),
    Loading,
    Problem(String),
    Item {
        name: String,
        about: String,
        pick: Pick,
    },
}

impl Row {
    const fn pick(&self) -> Option<&Pick> {
        match self {
            Self::Item { pick, .. } => Some(pick),
            _ => None,
        }
    }
}

impl Picker {
    pub const fn new(kind: Kind) -> Self {
        Self {
            kind,
            filter: String::new(),
            at: None,
        }
    }

    pub fn type_in(&mut self, text: &str) {
        self.filter.push_str(&clean(text).replace('\n', " "));
        self.at = None;
    }

    pub fn backspace(&mut self) {
        self.filter.pop();
        self.at = None;
    }

    pub fn clear(&mut self) {
        self.filter.clear();
        self.at = None;
    }

    /// Moves the selection, around the ends for single steps.
    pub fn step(&mut self, offers: &Offers, by: isize) {
        let rows = self.rows(offers, &self.filter);
        let picks: Vec<&Pick> = rows.iter().filter_map(Row::pick).collect();
        if picks.is_empty() {
            return;
        }
        let at = self.picked(offers, &rows);
        let at = picks.iter().position(|pick| Some(*pick) == at.as_ref());
        let (at, last) = (at.unwrap_or(0), picks.len() - 1);
        let to = match by {
            -1 if at == 0 => last,
            1 if at == last => 0,
            _ => at.saturating_add_signed(by).min(last),
        };
        self.at = Some(picks[to].clone());
    }

    /// Keeps the selection where it is while more providers answer.
    pub fn settle(&mut self, offers: &Offers) {
        let rows = self.rows(offers, &self.filter);
        if self.at.is_none()
            && offers.current.is_none()
            && let Some(pick @ Pick::Model(..)) = self.picked(offers, &rows)
        {
            self.at = Some(pick);
        }
    }

    /// The selected row, if there is anything to select.
    pub fn selection(&self, offers: &Offers) -> Option<Pick> {
        self.picked(offers, &self.rows(offers, &self.filter))
    }

    /// Where the user moved to, else the model in use, else the first model, else the first row.
    fn picked(&self, offers: &Offers, rows: &[Row]) -> Option<Pick> {
        let picks = || rows.iter().filter_map(Row::pick);
        let current = offers
            .current
            .as_ref()
            .map(|model| Pick::Model(model.provider, model.id.clone()));
        picks()
            .find(|pick| Some(*pick) == self.at.as_ref())
            .or_else(|| picks().find(|pick| Some(*pick) == current.as_ref()))
            .or_else(|| picks().find(|pick| matches!(pick, Pick::Model(..))))
            .or_else(|| picks().next())
            .cloned()
    }

    fn rows(&self, offers: &Offers, filter: &str) -> Vec<Row> {
        let words: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
        let fits = |provider: ProviderId, text: &str| {
            let text = format!("{text} {provider} {}", provider.label()).to_lowercase();
            words.iter().all(|word| text.contains(word))
        };
        let mut rows = Vec::new();
        for provider in ProviderId::ALL {
            let offer = offers.of(provider);
            let problem = offer.and_then(|offer| offer.problem.as_deref());
            if self.kind == Kind::Login {
                if fits(provider, "") {
                    rows.push(Row::Item {
                        name: provider.label().into(),
                        about: match (offer, problem) {
                            (None, _) => "checking".into(),
                            (_, Some(problem)) => problem.into(),
                            (Some(offer), None) => match offer.models.len() {
                                1 => "ready, 1 model".into(),
                                n => format!("ready, {n} models"),
                            },
                        },
                        pick: Pick::Login(provider),
                    });
                }
                continue;
            }
            rows.push(Row::Group(provider.label()));
            let before = rows.len();
            match (offer, problem) {
                (None, _) if fits(provider, "") => rows.push(Row::Loading),
                (_, Some(problem)) if fits(provider, "") && signed_out(problem) => {
                    rows.push(Row::Item {
                        name: problem.into(),
                        about: format!("/login {provider}"),
                        pick: Pick::Login(provider),
                    });
                }
                (_, Some(problem)) if fits(provider, "") => {
                    rows.push(Row::Problem(problem.into()));
                }
                _ => {}
            }
            let models = offer.map_or(&[][..], |offer| &offer.models);
            let wanted = |m: &&ModelInfo| fits(provider, &format!("{} {}", m.name, m.id));
            rows.extend(models.iter().filter(wanted).map(|model| Row::Item {
                name: model.name.clone(),
                about: model.about.clone(),
                pick: Pick::Model(provider, model.id.clone()),
            }));
            if rows.len() == before {
                rows.pop();
            }
        }
        rows
    }

    /// The height it would like. It does not shrink while the user types.
    pub fn height(&self, offers: &Offers) -> usize {
        (self.rows(offers, "").len().max(1) + CHROME).min(MAX_ROWS)
    }

    /// Whether anything in it still moves.
    pub fn is_loading(&self, offers: &Offers) -> bool {
        ProviderId::ALL.iter().any(|id| offers.of(*id).is_none())
    }

    /// Draws it and returns where the cursor belongs.
    pub fn draw(&self, app: &App, area: Rect, buf: &mut Buffer, spinner: &str) -> (u16, u16) {
        let offers = &app.offers;
        let title = match self.kind {
            Kind::Model => "Choose a model",
            Kind::Login => "Sign in",
        };
        let hint = if self.filter.is_empty() {
            "type to filter"
        } else {
            ""
        };
        let head = Line::from(vec![
            Span::styled(format!("{title}  "), bold(PURPLE)),
            Span::styled(self.filter.clone(), ink(FG)),
            Span::styled(hint, ink(MUTED)),
        ]);
        put(buf, area, area.x, area.y, &head);
        let x = area.x + (width(title) + 2 + width(&self.filter)) as u16;
        let cursor = (x.min(area.right().saturating_sub(1)), area.y);

        let rows = self.rows(offers, &self.filter);
        let picked = self.picked(offers, &rows);
        let at = rows
            .iter()
            .position(|row| row.pick().is_some() && row.pick() == picked.as_ref());
        let chrome = if usize::from(area.height) > CHROME {
            3
        } else {
            1
        };
        let list = Rect::new(
            area.x,
            area.y + 1.min(area.height),
            area.width,
            area.height.saturating_sub(chrome),
        );
        let first = (at.unwrap_or(0) + 1).saturating_sub(list.height.into());
        let names = rows.iter().filter_map(|row| match row {
            Row::Item { name, .. } => Some(width(name)),
            _ => None,
        });
        let names = names.max().unwrap_or(0).min(36);
        for (y, (n, row)) in (list.y..list.bottom()).zip(rows.iter().enumerate().skip(first)) {
            let line = match row {
                Row::Group(name) => Line::styled(*name, ink(MUTED)),
                Row::Loading => Line::from(vec![
                    Span::styled(format!("  {spinner} "), ink(PURPLE)),
                    Span::styled("loading", ink(MUTED)),
                ]),
                Row::Problem(text) => Line::styled(format!("  {text}"), ink(MUTED)),
                Row::Item { name, about, pick } => {
                    let current = offers.current.as_ref().is_some_and(
                        |model| matches!(pick, Pick::Model(provider, id) if *provider == model.provider && *id == model.id),
                    );
                    let mark = if current { "✓" } else { " " };
                    let name = truncate(name, names);
                    let pad = " ".repeat(names.saturating_sub(width(&name)));
                    let (mut strong, mut quiet) = (ink(FG), ink(MUTED));
                    if at == Some(n) {
                        buf.set_style(Rect::new(list.x, y, list.width, 1), selected());
                        (strong, quiet) = (selected(), selected());
                    }
                    Line::from(vec![
                        Span::styled(format!("{mark} {name}{pad}"), strong),
                        Span::styled(format!("   {about}"), quiet),
                    ])
                }
            };
            put(buf, list, list.x, y, &line);
        }
        if rows.is_empty() {
            put(
                buf,
                list,
                list.x,
                list.y,
                &Line::styled("  Nothing fits", ink(MUTED)),
            );
        }
        if chrome == 3 {
            let keys = match self.kind {
                Kind::Model => "Enter picks   ↑↓ move   Esc closes",
                Kind::Login => "Enter signs in   ↑↓ move   Esc closes",
            };
            let y = area.bottom() - 1;
            put(buf, area, area.x, y, &Line::styled(keys, ink(MUTED)));
        }
        cursor
    }
}

/// The drivers say so in these words when a login would help.
fn signed_out(problem: &str) -> bool {
    problem.to_lowercase().contains("not signed in")
}

/// Everything known about what the providers offer.
#[derive(Debug)]
pub struct Offers {
    /// The model the user talks to.
    pub current: Option<ModelInfo>,
    answers: Vec<Offer>,
}

impl Offers {
    pub const fn new(current: Option<ModelInfo>) -> Self {
        Self {
            current,
            answers: Vec::new(),
        }
    }

    fn of(&self, provider: ProviderId) -> Option<&Offer> {
        self.answers.iter().find(|offer| offer.provider == provider)
    }

    /// Takes a provider's answer, cleaned for display. Ids stay as they came.
    pub fn answer(&mut self, mut offer: Offer) {
        for model in &mut offer.models {
            model.name = one_line(&model.name);
            model.about = one_line(&model.about);
            if model.name.is_empty() {
                model.name = one_line(&model.id);
            }
        }
        offer.problem = offer.problem.map(|text| match one_line(&text) {
            text if signed_out(&text) => "Not signed in".into(),
            text => text,
        });
        self.forget(offer.provider);
        self.answers.push(offer);
    }

    /// The provider has to answer again before anything is shown for it.
    pub fn forget(&mut self, provider: ProviderId) {
        self.answers.retain(|offer| offer.provider != provider);
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyCode;

    use super::*;
    use crate::tui::testing::*;

    fn answer(app: &mut App, provider: ProviderId, problem: &str) {
        app.offers.answer(Offer {
            provider,
            models: Vec::new(),
            problem: Some(problem.into()),
        });
    }

    #[test]
    fn providers_answer_in_any_order_and_keep_their_place() {
        let (mut app, now) = app();
        send(&mut app, "/model", now);
        answer(
            &mut app,
            ProviderId::Kiro,
            "Kiro is not signed\n in\x1b[2J. Use this",
        );
        answer(&mut app, ProviderId::Antigravity, "`agy` is not installed");
        offer(&mut app, ProviderId::Claude, now);
        let text = screen(&app, 100, 30, now);
        let mut from = 0;
        for part in [
            "Choose a model  type to filter",
            "Claude Code",
            "✓ Claude Opus 5.6     Deep work",
            "  Claude Sonnet 5.6",
            "Antigravity",
            "  `agy` is not installed",
            "Kiro",
            "  Not signed in       /login kiro",
            "Codex",
            "⣷ loading",
            "Enter picks",
        ] {
            let at = text[from..].find(part);
            assert!(at.is_some(), "{part} is missing or early\n{text}");
            from += at.unwrap();
        }
    }

    #[test]
    fn typing_filters_by_name_id_and_provider() {
        let (mut app, now) = app();
        send(&mut app, "/model", now);
        for provider in [ProviderId::Claude, ProviderId::Codex] {
            offer(&mut app, provider, now);
        }
        answer(&mut app, ProviderId::Kiro, "Not signed in");
        let mut shown = |typed: &str| {
            app.picker.as_mut().unwrap().clear();
            type_text(&mut app, typed, now);
            let picker = app.picker.as_ref().unwrap();
            let rows = picker.rows(&app.offers, &picker.filter);
            rows.iter()
                .filter_map(|row| match row {
                    Row::Item { name, .. } => Some(name.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        assert_eq!(shown("OPUS"), "Claude Opus 5.6");
        assert_eq!(shown("claude son"), "Claude Sonnet 5.6");
        assert_eq!(shown("gpt-6.2-sol"), "GPT-6.2-Sol");
        assert_eq!(shown("codex"), "GPT-6.2-Sol");
        assert_eq!(shown("kiro"), "Not signed in");
        assert_eq!(shown("nothing"), "");
        assert!(screen(&app, 80, 24, now).contains("Nothing fits"));
        press(&mut app, KeyCode::Down, now);
        assert!(press(&mut app, KeyCode::Enter, now).is_empty());
        assert!(app.picker.is_some());
    }

    #[test]
    fn the_selection_stays_put_while_answers_come_in() {
        let (mut app, now) = app();
        app.offers.current = None;
        send(&mut app, "/model", now);
        offer(&mut app, ProviderId::Codex, now);
        offer(&mut app, ProviderId::Claude, now);
        let picker = app.picker.as_ref().unwrap();
        let sol = Pick::Model(ProviderId::Codex, "gpt-6.2-sol".into());
        assert_eq!(picker.selection(&app.offers), Some(sol));
    }

    #[test]
    fn a_long_list_scrolls_to_the_selection() {
        let (mut app, now) = app();
        send(&mut app, "/model", now);
        let models = (0..60)
            .map(|n| model(ProviderId::Kiro, &format!("m{n}"), &format!("Model {n}")))
            .collect();
        app.offers.answer(Offer {
            provider: ProviderId::Kiro,
            models,
            problem: None,
        });
        press(&mut app, KeyCode::Up, now);
        let text = screen(&app, 80, 24, now);
        assert!(text.contains("Model 59") && !text.contains("Model 1 "));
        let row = text.lines().position(|line| line.contains("Model 59"));
        let cell = &frame(&app, 80, 24, now)[(9, row.unwrap() as u16)];
        assert_eq!(cell.bg, selected().bg.unwrap());
    }

    #[test]
    fn the_sign_in_list_says_what_is_known() {
        let (mut app, now) = app();
        send(&mut app, "/login", now);
        offer(&mut app, ProviderId::Claude, now);
        offer(&mut app, ProviderId::Codex, now);
        answer(&mut app, ProviderId::Kiro, "Not signed in");
        let text = screen(&app, 80, 24, now);
        for part in [
            "Sign in",
            "  Claude Code   ready, 2 models",
            "  Antigravity   checking",
            "  Kiro          Not signed in",
            "  Codex         ready, 1 model ",
            "Enter signs in",
        ] {
            assert!(text.contains(part), "{part}\n{text}");
        }
        type_text(&mut app, "ki", now);
        let picker = app.picker.as_ref().unwrap();
        let kiro = Pick::Login(ProviderId::Kiro);
        assert_eq!(picker.selection(&app.offers), Some(kiro));
    }

    #[test]
    fn a_model_without_a_name_goes_by_its_id() {
        let (mut app, _) = app();
        app.offers.answer(Offer {
            provider: ProviderId::Kiro,
            models: vec![model(ProviderId::Kiro, "auto", " ")],
            problem: None,
        });
        let offer = app.offers.of(ProviderId::Kiro).unwrap();
        assert_eq!(offer.models[0].name, "auto");
    }
}
