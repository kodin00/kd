//! Everything the interface knows, and how events and keys change it. No terminal in here.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
    time::{Duration, Instant},
};

use anyhow::Result;
use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind},
    text::Line,
};

use crate::{
    config::ProviderId,
    event::{AgentEvent, EngineEvent, LaneId, LaneStatus, MAIN, UiAction, Usage},
};

use super::{
    Boot,
    command::{self, Choice, Command},
    composer::Composer,
    picker::{Kind, Offer, Offers, Pick, Picker},
    text::one_line,
    theme::Depth,
};

/// How long the first Ctrl+C stays armed.
const QUIT_WINDOW: Duration = Duration::from_secs(2);
/// Finished workers kept around to look back at.
const MAX_CLOSED: usize = 12;
const WHEEL: isize = 3;
const BUSY: &str = "An agent is still working. Press Esc to stop it first.";

/// One block of a transcript. Agent text is stored raw and cleaned when drawn, because an escape
/// sequence can arrive split over two deltas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// What the user asked, or the job a worker was handed.
    User(String),
    Text(String),
    Thought(String),
    Tool {
        id: String,
        name: String,
        detail: String,
        /// `None` while it runs.
        ok: Option<bool>,
    },
    Image(String),
    Notice(String),
    Error(String),
    /// A worker was sent off.
    Sent {
        name: String,
        title: String,
    },
    /// A worker came back.
    Back {
        name: String,
        status: LaneStatus,
        took: Duration,
        summary: String,
    },
    TurnEnd(Duration),
}

/// What a folded block depends on besides its content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheKey {
    pub width: usize,
    pub thoughts: bool,
}

/// A transcript block and its folded lines.
#[derive(Debug)]
pub struct Entry {
    pub item: Item,
    pub cache: RefCell<Option<(CacheKey, Rc<Vec<Line<'static>>>)>>,
}

impl Entry {
    fn new(item: Item) -> Self {
        Self {
            item,
            cache: RefCell::new(None),
        }
    }
}

/// What a lane is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Nothing to do yet.
    Idle,
    Working,
    Closed(LaneStatus),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scroll {
    Follow,
    /// Index of the first visible line.
    At(usize),
}

/// One agent and its transcript.
#[derive(Debug)]
pub struct Lane {
    pub id: LaneId,
    /// The full name of its model. Empty until the user picked one.
    pub name: String,
    /// What it was asked to do.
    pub title: String,
    pub status: Status,
    pub since: Instant,
    pub took: Option<Duration>,
    pub usage: Usage,
    /// Tokens in its context, and how many fit when the provider says so.
    pub context: Option<(u64, Option<u64>)>,
    /// Tokens per second of its latest step.
    pub speed: Option<f64>,
    pub entries: Vec<Entry>,
    pub scroll: Scroll,
}

impl Lane {
    fn new(id: LaneId, name: String, now: Instant) -> Self {
        Self {
            id,
            name,
            title: String::new(),
            status: Status::Idle,
            since: now,
            took: None,
            usage: Usage::default(),
            context: None,
            speed: None,
            entries: Vec::new(),
            scroll: Scroll::Follow,
        }
    }

    pub fn elapsed(&self, now: Instant) -> Duration {
        self.took
            .unwrap_or_else(|| now.saturating_duration_since(self.since))
    }

    fn push(&mut self, item: Item) {
        // The same notice twice in a row says nothing new.
        if matches!(item, Item::Notice(_)) && self.entries.last().is_some_and(|e| e.item == item) {
            return;
        }
        self.entries.push(Entry::new(item));
    }

    fn start(&mut self, now: Instant) {
        self.status = Status::Working;
        self.since = now;
        self.took = None;
    }

    fn stop(&mut self, status: Status, now: Instant) {
        self.took = Some(self.elapsed(now));
        self.status = status;
        let good = status == Status::Closed(LaneStatus::Done);
        for entry in &mut self.entries {
            if let Item::Tool { ok: ok @ None, .. } = &mut entry.item {
                *ok = Some(good);
                entry.cache.take();
            }
        }
    }

    fn agent(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Session { .. } => {}
            AgentEvent::Context { used, window } => self.context = Some((used, window)),
            AgentEvent::Speed { tokens_per_second } => self.speed = Some(tokens_per_second),
            AgentEvent::Model { name } => self.name = one_line(&name),
            AgentEvent::Usage { usage } => self.usage.add(usage),
            AgentEvent::Text { text } => match self.entries.last_mut() {
                Some(Entry {
                    item: Item::Text(all),
                    cache,
                }) => {
                    all.push_str(&text);
                    cache.take();
                }
                _ => self.push(Item::Text(text)),
            },
            AgentEvent::Thought { text } => match self.entries.last_mut() {
                Some(Entry {
                    item: Item::Thought(all),
                    cache,
                }) => {
                    all.push_str(&text);
                    cache.take();
                }
                _ => self.push(Item::Thought(text)),
            },
            AgentEvent::ToolStart { id, name, detail } => {
                let (name, detail) = (one_line(&name), one_line(&detail));
                let same = |e: &&mut Entry| matches!(&e.item, Item::Tool { id: i, ok: None, .. } if *i == id);
                let item = Item::Tool {
                    id: id.clone(),
                    name,
                    detail,
                    ok: None,
                };
                // Some providers repeat the start event as the input streams in.
                match self.entries.iter_mut().rev().find(same) {
                    Some(entry) => *entry = Entry::new(item),
                    None => self.push(item),
                }
            }
            AgentEvent::ToolEnd { id, ok: good } => {
                for entry in self.entries.iter_mut().rev() {
                    if let Item::Tool { id: i, ok, .. } = &mut entry.item
                        && *i == id
                    {
                        *ok = Some(good);
                        entry.cache.take();
                        break;
                    }
                }
            }
            AgentEvent::Image { path } => {
                self.push(Item::Image(one_line(&path.display().to_string())));
            }
            AgentEvent::Notice { text } => self.push(Item::Notice(text)),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Turn {
    pub since: Instant,
    pub cancelling: bool,
}

/// Measurements from the last frame that key handling needs.
#[derive(Debug, Default, Clone, Copy)]
pub struct View {
    pub height: usize,
    pub max_top: usize,
}

/// The whole interface.
#[derive(Debug)]
pub struct App {
    pub depth: Depth,
    pub project: String,
    pub branch: Option<String>,
    /// The model the user talks to and what there is to choose from.
    pub offers: Offers,
    pub picker: Option<Picker>,
    /// A sign-in the user asked for. Whoever owns the terminal takes it.
    pub login: Option<(ProviderId, Option<String>)>,
    /// A model was picked and the engine has not answered yet.
    switching: bool,
    pub skills: Vec<String>,
    /// The one the user talks to is always first.
    pub lanes: Vec<Lane>,
    pub focus: LaneId,
    pub composer: Composer,
    pub picked: usize,
    popup_closed: bool,
    pub queue: VecDeque<String>,
    pub turn: Option<Turn>,
    /// An inline error under the transcript, until the next key.
    pub flash: Option<String>,
    pub show_thoughts: bool,
    pub quit: bool,
    pub view: Cell<View>,
    quit_armed: Option<Instant>,
    started: Instant,
    boot_notices: usize,
}

impl App {
    #[must_use]
    pub fn new(boot: Boot, depth: Depth, now: Instant) -> Self {
        let name = boot.model.as_ref().map(|model| one_line(&model.name));
        let mut main = Lane::new(MAIN, name.unwrap_or_default(), now);
        for notice in &boot.notices {
            main.push(Item::Notice(notice.clone()));
        }
        let boot_notices = main.entries.len();
        Self {
            depth,
            project: one_line(&boot.project),
            branch: boot.branch.as_deref().map(one_line),
            offers: Offers::new(boot.model),
            picker: None,
            login: None,
            switching: false,
            skills: boot.skills.iter().map(|name| one_line(name)).collect(),
            lanes: vec![main],
            focus: MAIN,
            composer: Composer::default(),
            picked: 0,
            popup_closed: false,
            queue: VecDeque::new(),
            turn: None,
            flash: None,
            show_thoughts: false,
            quit: false,
            view: Cell::default(),
            quit_armed: None,
            started: now,
            boot_notices,
        }
    }

    /// What to ask the engine first. Without a model the user gets to pick one.
    pub fn start(&mut self) -> Vec<UiAction> {
        if self.offers.current.is_some() {
            return Vec::new();
        }
        self.open_picker(Kind::Model)
    }

    fn open_picker(&mut self, kind: Kind) -> Vec<UiAction> {
        self.picker = Some(Picker::new(kind));
        vec![UiAction::ListModels]
    }

    fn sign_in(&mut self, provider: ProviderId, method: Option<String>) {
        if self.turn.is_some() {
            self.flash = Some(BUSY.into());
        } else {
            self.login = Some((provider, method));
        }
    }

    /// The user is back from signing in.
    pub fn signed_in(&mut self, provider: ProviderId, result: Result<()>) -> Vec<UiAction> {
        if let Err(error) = result {
            self.focus = MAIN;
            self.follow();
            self.main_mut().push(Item::Error(format!("{error:#}")));
        }
        self.offers.forget(provider);
        if self.picker.is_none() && self.offers.current.is_none() {
            return self.open_picker(Kind::Model);
        }
        vec![UiAction::ListModels]
    }

    /// Time since start, which turns the spinner.
    #[must_use]
    pub fn clock(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.started)
    }

    /// Nothing has happened yet, so the welcome screen is still up.
    #[must_use]
    pub fn is_fresh(&self) -> bool {
        self.turn.is_none() && self.main().entries.len() == self.boot_notices
    }

    /// How long until the next frame is due, or `None` when nothing moves.
    #[must_use]
    pub fn frame_interval(&self) -> Option<Duration> {
        let ms = Duration::from_millis;
        let loading = |picker: &Picker| picker.is_loading(&self.offers);
        if self.picker.as_ref().is_some_and(loading) {
            return Some(ms(90));
        }
        if self.turn.is_some() || self.lanes.iter().any(|l| l.status == Status::Working) {
            Some(ms(90))
        } else {
            self.quit_armed.map(|_| ms(250))
        }
    }

    #[must_use]
    pub fn main(&self) -> &Lane {
        &self.lanes[0]
    }

    fn main_mut(&mut self) -> &mut Lane {
        &mut self.lanes[0]
    }

    #[must_use]
    pub fn lane(&self, id: LaneId) -> Option<&Lane> {
        self.lanes.iter().find(|lane| lane.id == id)
    }

    /// The lane in the left pane.
    #[must_use]
    pub fn focused(&self) -> &Lane {
        self.lane(self.focus).unwrap_or(self.main())
    }

    /// Lanes in the order of the list: the main one, whoever works, then the latest to finish.
    #[must_use]
    pub fn board(&self) -> Vec<&Lane> {
        let mut rest: Vec<_> = self.lanes.iter().skip(1).collect();
        rest.sort_by_key(|lane| match lane.status {
            Status::Closed(_) => (1, u32::MAX - lane.id),
            _ => (0, lane.id),
        });
        std::iter::once(self.main()).chain(rest).collect()
    }

    #[must_use]
    pub fn is_quit_armed(&self, now: Instant) -> bool {
        self.quit_armed
            .is_some_and(|at| now.saturating_duration_since(at) < QUIT_WINDOW)
    }

    /// Completions to offer right now.
    #[must_use]
    pub fn popup(&self) -> Vec<Choice> {
        if self.popup_closed {
            return Vec::new();
        }
        command::complete(self.composer.text(), &self.skills)
    }

    /// Tells the app a frame is on screen.
    pub fn presented(&mut self, now: Instant) {
        if !self.is_quit_armed(now) {
            self.quit_armed = None;
        }
    }

    /// Applies one engine event. Returns what to send back, such as the next queued prompt.
    pub fn on_event(&mut self, event: EngineEvent, now: Instant) -> Vec<UiAction> {
        match event {
            EngineEvent::TurnStarted => {
                if self.turn.is_none() {
                    self.begin(now);
                }
            }
            EngineEvent::TurnFinished { error } => return self.finish(error, now),
            EngineEvent::ModelChanged { model } => {
                let lane = self.main_mut();
                lane.name = one_line(&model.name);
                // What the last model said about itself no longer holds.
                (lane.context, lane.speed) = (None, None);
                self.offers.current = Some(model);
                self.switching = false;
            }
            EngineEvent::Models {
                provider,
                models,
                problem,
            } => {
                self.offers.answer(Offer {
                    provider,
                    models,
                    problem,
                });
                if let Some(picker) = &mut self.picker {
                    picker.settle(&self.offers);
                }
            }
            EngineEvent::LaneOpened {
                lane, name, title, ..
            } => self.open(lane, &name, &title, now),
            EngineEvent::Lane { lane, agent } => {
                if let Some(lane) = self.lanes.iter_mut().find(|l| l.id == lane) {
                    lane.agent(agent);
                }
            }
            EngineEvent::LaneClosed {
                lane,
                status,
                summary,
            } => self.close(lane, status, summary, now),
            // Agents never ask. A dropped question is a no.
            EngineEvent::Permission { .. }
            | EngineEvent::ModeChanged { .. }
            | EngineEvent::CrewChanged { .. } => {}
            EngineEvent::Notice { text } => {
                self.switching = false;
                self.main_mut().push(Item::Notice(text));
            }
        }
        Vec::new()
    }

    fn begin(&mut self, now: Instant) {
        self.turn = Some(Turn {
            since: now,
            cancelling: false,
        });
        self.main_mut().start(now);
    }

    fn finish(&mut self, error: Option<String>, now: Instant) -> Vec<UiAction> {
        let turn = self.turn.take();
        let cancelled = turn.is_some_and(|turn| turn.cancelling);
        let clean = error.is_none() && !cancelled;
        let status = match (&error, cancelled) {
            (_, true) => LaneStatus::Cancelled,
            (Some(_), false) => LaneStatus::Failed,
            (None, false) => LaneStatus::Done,
        };
        let lane = self.main_mut();
        lane.stop(Status::Closed(status), now);
        if cancelled {
            lane.push(Item::Notice("Stopped.".into()));
        }
        if let Some(error) = error {
            lane.push(Item::Error(error));
        }
        if clean && let Some(turn) = turn {
            lane.push(Item::TurnEnd(now.saturating_duration_since(turn.since)));
        }
        if clean {
            return match self.queue.pop_front() {
                Some(next) => vec![self.send(next, now)],
                None => Vec::new(),
            };
        }
        // After a stop or a failure nothing starts by itself. The queue goes back to the editor.
        if !self.queue.is_empty() {
            let mut lines: Vec<String> = self.queue.drain(..).collect();
            if !self.composer.is_empty() {
                lines.push(self.composer.take());
            }
            self.composer.set(&lines.join("\n"));
        }
        Vec::new()
    }

    fn open(&mut self, id: LaneId, name: &str, title: &str, now: Instant) {
        let (name, title) = (one_line(name), one_line(title));
        let at = match self.lanes.iter().position(|lane| lane.id == id) {
            Some(at) => at,
            None => {
                self.lanes.push(Lane::new(id, String::new(), now));
                self.lanes.len() - 1
            }
        };
        let lane = &mut self.lanes[at];
        lane.name.clone_from(&name);
        lane.title.clone_from(&title);
        lane.start(now);
        if id != MAIN {
            lane.push(Item::User(title.clone()));
            self.main_mut().push(Item::Sent { name, title });
        }
    }

    fn close(&mut self, id: LaneId, status: LaneStatus, summary: String, now: Instant) {
        let Some(lane) = self.lanes.iter_mut().find(|lane| lane.id == id) else {
            return;
        };
        lane.stop(Status::Closed(status), now);
        if id == MAIN {
            return;
        }
        let item = Item::Back {
            name: lane.name.clone(),
            status,
            took: lane.elapsed(now),
            summary,
        };
        self.main_mut().push(item);
        self.retire();
    }

    /// Lets go of the oldest finished workers, except the one being looked at.
    fn retire(&mut self) {
        let closed = |lane: &Lane| matches!(lane.status, Status::Closed(_)) && lane.id != MAIN;
        let extra = self.lanes.iter().filter(|lane| closed(lane)).count();
        if extra > MAX_CLOSED
            && let Some(at) = self
                .lanes
                .iter()
                .position(|lane| closed(lane) && lane.id != self.focus)
        {
            self.lanes.remove(at);
        }
    }

    /// Applies terminal input. `None` means nothing changed and no frame is needed.
    pub fn on_input(&mut self, event: &Event, now: Instant) -> Option<Vec<UiAction>> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => Some(self.on_key(*key, now)),
            Event::Paste(text) => {
                match &mut self.picker {
                    Some(picker) => picker.type_in(text),
                    None => self.type_in(text),
                }
                Some(Vec::new())
            }
            Event::Mouse(mouse) => {
                let delta = match mouse.kind {
                    MouseEventKind::ScrollUp => -WHEEL,
                    MouseEventKind::ScrollDown => WHEEL,
                    _ => return None,
                };
                match &mut self.picker {
                    Some(picker) => picker.step(&self.offers, delta.signum()),
                    None => self.scroll(delta),
                }
                Some(Vec::new())
            }
            Event::Resize(..) => Some(Vec::new()),
            _ => None,
        }
    }

    /// Applies one key press.
    pub fn on_key(&mut self, key: KeyEvent, now: Instant) -> Vec<UiAction> {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && key.code == KeyCode::Char('c') {
            return self.interrupt(now);
        }
        self.quit_armed = None;
        self.flash = None;
        if self.picker.is_some() {
            return self.pick(key, ctrl, alt);
        }
        match key.code {
            KeyCode::Char('j') if ctrl => self.type_in("\n"),
            KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.type_in("\n");
            }
            KeyCode::Enter => return self.enter(now),
            KeyCode::Tab if !self.popup().is_empty() => self.accept(),
            KeyCode::Tab if self.composer.is_empty() => self.next_lane(),
            KeyCode::Char('o') if ctrl => self.next_lane(),
            KeyCode::Char('t') if ctrl => self.show_thoughts = !self.show_thoughts,
            KeyCode::Esc => return self.escape(),
            KeyCode::PageUp => self.scroll(-self.page()),
            KeyCode::PageDown => self.scroll(self.page()),
            KeyCode::End if ctrl => self.follow(),
            KeyCode::End => {
                if !self.composer.end() {
                    self.follow();
                }
            }
            KeyCode::Up | KeyCode::Down if !self.popup().is_empty() => {
                let count = self.popup().len();
                let step = if key.code == KeyCode::Up {
                    count - 1
                } else {
                    1
                };
                self.picked = (self.picked + step) % count;
            }
            KeyCode::Up if self.composer.is_empty() && !self.queue.is_empty() => {
                let last = self.queue.pop_back().unwrap_or_default();
                self.composer.set(&last);
            }
            _ => self.edit(key, ctrl, alt),
        }
        Vec::new()
    }

    /// A key while a list is open.
    fn pick(&mut self, key: KeyEvent, ctrl: bool, alt: bool) -> Vec<UiAction> {
        let Some(picker) = &mut self.picker else {
            return Vec::new();
        };
        match key.code {
            KeyCode::Esc => self.picker = None,
            KeyCode::Up => picker.step(&self.offers, -1),
            KeyCode::Down | KeyCode::Tab => picker.step(&self.offers, 1),
            KeyCode::PageUp => picker.step(&self.offers, -8),
            KeyCode::PageDown => picker.step(&self.offers, 8),
            KeyCode::Backspace if ctrl || alt => picker.clear(),
            KeyCode::Backspace => picker.backspace(),
            KeyCode::Char('u' | 'w') if ctrl => picker.clear(),
            KeyCode::Char(c) if ctrl == alt => picker.type_in(c.encode_utf8(&mut [0; 4])),
            KeyCode::Enter => match picker.selection(&self.offers) {
                Some(Pick::Model(provider, id)) => {
                    self.picker = None;
                    self.switching = true;
                    return vec![UiAction::SetModel(format!("{provider}:{id}"))];
                }
                Some(Pick::Login(provider)) => {
                    // The list of models is where the user wants to go back to.
                    if picker.kind == Kind::Login {
                        self.picker = None;
                    }
                    self.sign_in(provider, None);
                }
                None => {}
            },
            _ => {}
        }
        Vec::new()
    }

    fn edit(&mut self, key: KeyEvent, ctrl: bool, alt: bool) {
        let c = &mut self.composer;
        match key.code {
            KeyCode::Up => c.up(),
            KeyCode::Down => c.down(),
            KeyCode::Left if ctrl || alt => c.word_left(),
            KeyCode::Right if ctrl || alt => c.word_right(),
            KeyCode::Left => c.left(),
            KeyCode::Right => c.right(),
            KeyCode::Home => c.home(),
            KeyCode::Backspace if ctrl || alt => c.delete_word(),
            KeyCode::Backspace => c.backspace(),
            KeyCode::Delete => c.delete(),
            KeyCode::Char('a') if ctrl => c.home(),
            KeyCode::Char('e') if ctrl => {
                c.end();
            }
            KeyCode::Char('w') if ctrl => c.delete_word(),
            KeyCode::Char('u') if ctrl => c.delete_to_start(),
            KeyCode::Char('k') if ctrl => c.delete_to_end(),
            KeyCode::Char('b') if alt => c.word_left(),
            KeyCode::Char('f') if alt => c.word_right(),
            // AltGr arrives as both modifiers on some layouts and is ordinary typing.
            KeyCode::Char(ch) if ctrl == alt => c.insert(ch.encode_utf8(&mut [0; 4])),
            _ => return,
        }
        self.edited();
    }

    fn type_in(&mut self, text: &str) {
        self.composer.insert(text);
        self.edited();
    }

    fn edited(&mut self) {
        self.picked = 0;
        self.popup_closed = false;
    }

    /// Ctrl+C: stop what runs, otherwise quit on the second press.
    fn interrupt(&mut self, now: Instant) -> Vec<UiAction> {
        if self.turn.is_some_and(|turn| !turn.cancelling) {
            return self.cancel();
        }
        if self.is_quit_armed(now) {
            self.quit = true;
            return vec![UiAction::Quit];
        }
        self.quit_armed = Some(now);
        Vec::new()
    }

    fn cancel(&mut self) -> Vec<UiAction> {
        if let Some(turn) = &mut self.turn {
            turn.cancelling = true;
        }
        vec![UiAction::Cancel]
    }

    fn escape(&mut self) -> Vec<UiAction> {
        if !self.popup().is_empty() {
            self.popup_closed = true;
        } else if self.focus != MAIN {
            self.focus = MAIN;
        } else if self.turn.is_some_and(|turn| !turn.cancelling) {
            return self.cancel();
        }
        Vec::new()
    }

    /// Enter: pick a completion, or submit.
    fn enter(&mut self, now: Instant) -> Vec<UiAction> {
        let popup = self.popup();
        if let Some(choice) = popup.get(self.picked)
            && choice.insert != self.composer.text()
        {
            let complete = choice.complete;
            self.accept();
            if !complete {
                return Vec::new();
            }
        }
        self.submit(now)
    }

    fn accept(&mut self) {
        if let Some(choice) = self.popup().get(self.picked) {
            self.composer.set(&choice.insert);
            self.edited();
            // A finished completion has nothing left to offer.
            self.popup_closed = choice.complete;
        }
    }

    fn submit(&mut self, now: Instant) -> Vec<UiAction> {
        let text = self.composer.text().trim_end().to_string();
        if text.trim().is_empty() {
            return Vec::new();
        }
        let action = if command::is_command(&text) {
            match command::parse(&text, &self.skills) {
                Ok(Command::Act(UiAction::Undo | UiAction::NewSession)) if self.turn.is_some() => {
                    self.flash = Some(BUSY.into());
                    return Vec::new();
                }
                Ok(Command::Login(_)) if self.turn.is_some() => {
                    self.flash = Some(BUSY.into());
                    return Vec::new();
                }
                Ok(command) => command,
                Err(error) => {
                    self.flash = Some(one_line(&error));
                    return Vec::new();
                }
            }
        } else {
            Command::Act(UiAction::Prompt(text.clone()))
        };
        // The text stays where it is until there is somebody to send it to.
        if matches!(action, Command::Act(UiAction::Prompt(_))) && self.offers.current.is_none() {
            if self.switching {
                self.flash = Some("One moment, the model is being set.".into());
                return Vec::new();
            }
            return self.open_picker(Kind::Model);
        }
        self.composer.take();
        self.composer.remember(&text);
        self.edited();
        self.focus = MAIN;
        self.follow();
        match action {
            Command::Pick(kind) => return self.open_picker(kind),
            Command::Login((provider, method)) => self.sign_in(provider, method),
            Command::Help => self.main_mut().push(Item::Notice(command::help())),
            Command::Act(UiAction::Prompt(text)) if self.turn.is_some() => {
                self.queue.push_back(text);
            }
            Command::Act(UiAction::Prompt(text)) => return vec![self.send(text, now)],
            Command::Act(action) => {
                match action {
                    UiAction::Quit => self.quit = true,
                    UiAction::NewSession => self.reset(now),
                    UiAction::SetModel(_) => self.switching = true,
                    _ => {}
                }
                return vec![action];
            }
        }
        Vec::new()
    }

    fn send(&mut self, text: String, now: Instant) -> UiAction {
        self.begin(now);
        self.main_mut().push(Item::User(text.clone()));
        UiAction::Prompt(text)
    }

    fn reset(&mut self, now: Instant) {
        let name = self.main().name.clone();
        self.lanes = vec![Lane::new(MAIN, name, now)];
        self.boot_notices = 0;
    }

    fn next_lane(&mut self) {
        let order: Vec<LaneId> = self.board().iter().map(|lane| lane.id).collect();
        let at = order.iter().position(|id| *id == self.focus).unwrap_or(0);
        self.focus = order[(at + 1) % order.len()];
    }

    fn page(&self) -> isize {
        (self.view.get().height as isize - 2).max(1)
    }

    fn focused_mut(&mut self) -> &mut Lane {
        let at = self.lanes.iter().position(|lane| lane.id == self.focus);
        &mut self.lanes[at.unwrap_or(0)]
    }

    fn follow(&mut self) {
        self.focused_mut().scroll = Scroll::Follow;
    }

    fn scroll(&mut self, delta: isize) {
        let view = self.view.get();
        let lane = self.focused_mut();
        let top = match lane.scroll {
            Scroll::Follow => view.max_top,
            Scroll::At(top) => top.min(view.max_top),
        };
        let top = top.saturating_add_signed(delta);
        lane.scroll = if top >= view.max_top {
            Scroll::Follow
        } else {
            Scroll::At(top)
        };
    }
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::{MouseButton, MouseEvent};

    use super::*;
    use crate::tui::testing::*;

    fn finish(error: Option<&str>) -> EngineEvent {
        EngineEvent::TurnFinished {
            error: error.map(str::to_string),
        }
    }

    fn prompt(text: &str) -> Vec<UiAction> {
        vec![UiAction::Prompt(text.into())]
    }

    #[test]
    fn a_prompt_starts_a_turn() {
        let (mut app, now) = app();
        assert!(app.is_fresh());
        assert_eq!(send(&mut app, "  fix it  ", now), prompt("  fix it"));
        assert!(app.composer.is_empty() && !app.is_fresh());
        assert_eq!(app.main().status, Status::Working);
        app.on_event(EngineEvent::TurnStarted, now + secs(1));
        assert_eq!(app.turn.unwrap().since, now);
        assert!(app.on_event(finish(None), now + secs(3)).is_empty());
        assert!(app.turn.is_none());
        let entries = &app.main().entries;
        assert_eq!(entries.last().unwrap().item, Item::TurnEnd(secs(3)));
        assert_eq!(app.main().elapsed(now + secs(99)), secs(3));
        assert!(send(&mut app, "   ", now).is_empty());
    }

    #[test]
    fn a_turn_the_engine_starts_counts_too() {
        let (mut app, now) = app();
        app.on_event(EngineEvent::TurnStarted, now);
        assert!(app.turn.is_some());
    }

    #[test]
    fn a_repeated_notice_shows_once() {
        let (_, now) = app();
        let notices = ["same", "same", "other", "same"].map(String::from).to_vec();
        let mut app = App::new(Boot { notices, ..boot() }, Depth::True, now);
        assert!(app.is_fresh());
        assert_eq!(app.main().entries.len(), 3);
        for _ in 0..2 {
            app.on_event(EngineEvent::Notice { text: "new".into() }, now);
        }
        assert_eq!(app.main().entries.len(), 4);
    }

    #[test]
    fn prompts_queue_and_go_out_one_by_one() {
        let (mut app, now) = app();
        send(&mut app, "one", now);
        for text in ["two", "three", "four"] {
            assert!(send(&mut app, text, now).is_empty());
        }
        press(&mut app, KeyCode::Up, now);
        assert_eq!(app.composer.text(), "four");
        app.composer.take();
        assert_eq!(app.queue, ["two", "three"]);
        assert_eq!(app.on_event(finish(None), now), prompt("two"));
        assert!(app.turn.is_some());
        assert_eq!(app.on_event(finish(None), now), prompt("three"));
        assert!(app.on_event(finish(None), now).is_empty());
    }

    #[test]
    fn nothing_starts_by_itself_after_a_stop_or_an_error() {
        for error in [None, Some("rate limited")] {
            let (mut app, now) = app();
            send(&mut app, "one", now);
            send(&mut app, "two", now);
            app.composer.set("draft");
            if error.is_none() {
                assert_eq!(press(&mut app, KeyCode::Esc, now), [UiAction::Cancel]);
                assert!(press(&mut app, KeyCode::Esc, now).is_empty());
            }
            assert!(app.on_event(finish(error), now).is_empty());
            assert_eq!(app.composer.text(), "two\ndraft");
            assert!(app.queue.is_empty());
            let last = &app.main().entries.last().unwrap().item;
            match error {
                None => assert_eq!(*last, Item::Notice("Stopped.".into())),
                Some(text) => assert_eq!(*last, Item::Error(text.into())),
            }
        }
    }

    #[test]
    fn ctrl_c_stops_then_quits() {
        let (mut app, now) = app();
        send(&mut app, "go", now);
        assert_eq!(ctrl(&mut app, 'c', now), [UiAction::Cancel]);
        // The engine hangs: the same key still gets you out.
        assert!(ctrl(&mut app, 'c', now).is_empty());
        assert!(app.is_quit_armed(now));
        press(&mut app, KeyCode::Char('x'), now);
        assert!(ctrl(&mut app, 'c', now).is_empty());
        assert!(ctrl(&mut app, 'c', now + secs(5)).is_empty());
        app.presented(now + secs(6));
        assert!(app.is_quit_armed(now + secs(6)));
        assert_eq!(ctrl(&mut app, 'c', now + secs(6)), [UiAction::Quit]);
        assert!(app.quit);
    }

    #[test]
    fn commands_run_or_explain() {
        let (mut app, now) = app();
        assert!(send(&mut app, "/help", now).is_empty());
        assert!(
            matches!(&app.main().entries.last().unwrap().item, Item::Notice(t) if t.contains("/undo"))
        );
        assert_eq!(send(&mut app, "/mcp", now), [UiAction::Show("mcp".into())]);
        assert!(send(&mut app, "/wat", now).is_empty());
        assert!(app.flash.as_deref().unwrap().contains("/wat"));
        assert_eq!(app.composer.text(), "/wat");
        press(&mut app, KeyCode::Backspace, now);
        assert!(app.flash.is_none());
        assert_eq!(send(&mut app, "/deploy now", now), prompt("/deploy now"));
        send(&mut app, "/deploy later", now);
        assert_eq!(app.queue, ["/deploy later"]);
        assert!(send(&mut app, "/undo", now).is_empty());
        assert!(app.flash.as_deref().unwrap().contains("still working"));
        assert_eq!(send(&mut app, "/quit", now), [UiAction::Quit]);
        assert!(app.quit);
    }

    /// Starts without a model, like the very first time.
    fn first_start() -> (App, Instant) {
        let now = Instant::now();
        let mut app = App::new(
            Boot {
                model: None,
                ..boot()
            },
            Depth::True,
            now,
        );
        assert_eq!(app.start(), [UiAction::ListModels]);
        (app, now)
    }

    #[test]
    fn the_first_start_asks_for_a_model() {
        let (mut app, now) = app();
        assert!(app.start().is_empty() && app.picker.is_none());

        let (mut app, _) = first_start();
        assert!(app.picker.is_some());
        press(&mut app, KeyCode::Esc, now);
        assert!(app.picker.is_none());
        // A prompt nobody can take stays in the editor.
        assert_eq!(send(&mut app, "fix it", now), [UiAction::ListModels]);
        assert_eq!(app.composer.text(), "fix it");
        offer(&mut app, ProviderId::Claude, now);
        assert_eq!(
            press(&mut app, KeyCode::Enter, now),
            [UiAction::SetModel("claude:claude-opus-5-6".into())]
        );
        // Nothing changes before the engine says so.
        assert_eq!(app.main().name, "");
        assert!(press(&mut app, KeyCode::Enter, now).is_empty());
        assert!(app.flash.as_deref().unwrap().contains("being set"));
        let model = model(ProviderId::Claude, "claude-opus-5-6", "Claude Opus 5.6");
        app.on_event(EngineEvent::ModelChanged { model }, now);
        assert_eq!(app.main().name, "Claude Opus 5.6");
        assert_eq!(press(&mut app, KeyCode::Enter, now), prompt("fix it"));
    }

    #[test]
    fn a_model_that_cannot_be_set_can_be_picked_again() {
        let (mut app, now) = first_start();
        press(&mut app, KeyCode::Esc, now);
        assert_eq!(
            send(&mut app, "/model nope", now),
            [UiAction::SetModel("nope".into())]
        );
        let text = "no model fits".into();
        app.on_event(EngineEvent::Notice { text }, now);
        assert_eq!(send(&mut app, "go", now), [UiAction::ListModels]);
    }

    #[test]
    fn a_list_takes_the_keys() {
        let (mut app, now) = app();
        assert_eq!(send(&mut app, "/model", now), [UiAction::ListModels]);
        for provider in [ProviderId::Codex, ProviderId::Claude] {
            offer(&mut app, provider, now);
        }
        let typed = |app: &App| app.picker.as_ref().unwrap().filter.clone();
        type_text(&mut app, "son x", now);
        press(&mut app, KeyCode::Backspace, now);
        app.on_input(&Event::Paste("a\nb\x1b[2J".into()), now);
        assert_eq!(typed(&app), "son a b");
        ctrl(&mut app, 'u', now);
        key(&mut app, KeyCode::Char('x'), KeyModifiers::ALT, now);
        assert_eq!(typed(&app), "");
        assert!(press(&mut app, KeyCode::Enter, now).len() == 1);

        send(&mut app, "/model", now);
        for (code, want) in [
            (KeyCode::Down, "claude:claude-sonnet-5-6"),
            (KeyCode::Tab, "codex:gpt-6.2-sol"),
            (KeyCode::Tab, "claude:claude-opus-5-6"),
            (KeyCode::Up, "codex:gpt-6.2-sol"),
            (KeyCode::PageUp, "claude:claude-opus-5-6"),
            (KeyCode::PageDown, "codex:gpt-6.2-sol"),
            (KeyCode::F(1), "codex:gpt-6.2-sol"),
        ] {
            press(&mut app, code, now);
            let pick = app.picker.as_ref().unwrap().selection(&app.offers);
            let Some(Pick::Model(provider, id)) = pick else {
                panic!("no model is selected")
            };
            assert_eq!(format!("{provider}:{id}"), want);
        }
        wheel(&mut app, MouseEventKind::ScrollUp, now);
        assert_eq!(
            press(&mut app, KeyCode::Enter, now),
            [UiAction::SetModel("claude:claude-sonnet-5-6".into())]
        );
        assert!(app.picker.is_none() && app.composer.is_empty());
        // Ctrl+C still gets the user out.
        send(&mut app, "/model", now);
        ctrl(&mut app, 'c', now);
        assert_eq!(ctrl(&mut app, 'c', now), [UiAction::Quit]);
    }

    #[test]
    fn signing_in_goes_through_the_owner_of_the_terminal() {
        let (mut app, now) = app();
        send(&mut app, "/login kiro device", now);
        let login = app.login.take().unwrap();
        assert_eq!(login, (ProviderId::Kiro, Some("device".into())));
        let error = Err(anyhow::anyhow!("no browser\x1b[2J"));
        assert_eq!(
            app.signed_in(ProviderId::Kiro, error),
            [UiAction::ListModels]
        );
        assert!(screen(&app, 80, 24, now).contains("✗ no browser"));
        assert!(app.picker.is_none());

        assert_eq!(send(&mut app, "/login", now), [UiAction::ListModels]);
        press(&mut app, KeyCode::Down, now);
        press(&mut app, KeyCode::Enter, now);
        assert_eq!(app.login.take(), Some((ProviderId::Antigravity, None)));
        assert!(app.picker.is_none());

        // Never under a running turn.
        send(&mut app, "go", now);
        send(&mut app, "/login kiro", now);
        assert!(app.login.is_none());
        assert!(app.flash.as_deref().unwrap().contains("still working"));
        assert_eq!(app.composer.text(), "/login kiro");
        app.composer.take();
        send(&mut app, "/login", now);
        press(&mut app, KeyCode::Enter, now);
        assert!(app.login.is_none() && app.flash.is_some());
    }

    #[test]
    fn a_signed_out_provider_signs_in_from_the_list_of_models() {
        let (mut app, now) = first_start();
        let out = EngineEvent::Models {
            provider: ProviderId::Kiro,
            models: Vec::new(),
            problem: Some("Not signed in".into()),
        };
        app.on_event(out, now);
        press(&mut app, KeyCode::Enter, now);
        assert_eq!(app.login.take(), Some((ProviderId::Kiro, None)));
        assert!(app.picker.is_some());
        assert_eq!(
            app.signed_in(ProviderId::Kiro, Ok(())),
            [UiAction::ListModels]
        );
        let text = screen(&app, 80, 24, now);
        assert!(!text.contains("Not signed in"), "{text}");
        // Without a list, signing in leads to one as long as there is no model.
        press(&mut app, KeyCode::Esc, now);
        app.signed_in(ProviderId::Kiro, Ok(()));
        assert!(app.picker.is_some());
    }

    #[test]
    fn a_new_session_forgets_everything() {
        let (mut app, now) = app();
        send(&mut app, "go", now);
        open(&mut app, 1, "Gemini 4 Neon", now);
        agent(
            &mut app,
            1,
            AgentEvent::Usage {
                usage: Usage {
                    input_tokens: 5,
                    ..Usage::default()
                },
            },
            now,
        );
        app.on_event(finish(None), now);
        assert_eq!(send(&mut app, "/new", now), [UiAction::NewSession]);
        assert!(app.is_fresh());
        assert_eq!((app.lanes.len(), app.main().usage), (1, Usage::default()));
        // Stragglers of the old session are ignored.
        agent(&mut app, 1, AgentEvent::Text { text: "x".into() }, now);
        close(&mut app, 1, LaneStatus::Done, now);
        assert!(app.is_fresh());
    }

    #[test]
    fn workers_report_into_the_main_transcript() {
        let (mut app, now) = app();
        open(&mut app, 1, "Gemini 4 Neon", now);
        open(&mut app, 0, "Claude Opus 5", now);
        assert_eq!(app.main().name, "Claude Opus 5");
        close(&mut app, 1, LaneStatus::Done, now + secs(2));
        close(&mut app, 0, LaneStatus::Done, now + secs(2));
        let items: Vec<_> = app.main().entries.iter().map(|e| &e.item).collect();
        assert!(matches!(items[1], Item::Sent { name, .. } if name == "Gemini 4 Neon"));
        assert!(matches!(items[2], Item::Back { took, .. } if *took == secs(2)));
        assert_eq!(items.len(), 3);
        // The same worker gets a second job.
        open(&mut app, 1, "Gemini 4 Neon", now + secs(9));
        assert_eq!(app.lanes.len(), 2);
        assert_eq!(app.lane(1).unwrap().elapsed(now + secs(10)), secs(1));
        assert!(matches!(
            app.main().entries.last().unwrap().item,
            Item::Sent { .. }
        ));
    }

    #[test]
    fn old_workers_retire() {
        let (mut app, now) = app();
        for id in 1..=20 {
            open(&mut app, id, "Gemini 4 Neon", now);
            agent(
                &mut app,
                id,
                AgentEvent::Usage {
                    usage: Usage {
                        output_tokens: 1,
                        ..Usage::default()
                    },
                },
                now,
            );
            if id == 1 {
                app.focus = 1;
            }
            close(&mut app, id, LaneStatus::Done, now);
        }
        assert_eq!(app.lanes.len(), MAX_CLOSED + 1);
        assert!(app.lane(1).is_some() && app.lane(2).is_none());
    }

    #[test]
    fn tab_walks_the_agents_and_esc_returns() {
        let (mut app, now) = app();
        press(&mut app, KeyCode::Tab, now);
        assert_eq!(app.focus, MAIN);
        for id in 1..=3 {
            open(&mut app, id, "Gemini 4 Neon", now);
        }
        close(&mut app, 1, LaneStatus::Done, now);
        let order: Vec<_> = app.board().iter().map(|lane| lane.id).collect();
        assert_eq!(order, [0, 2, 3, 1]);
        press(&mut app, KeyCode::Tab, now);
        assert_eq!(app.focused().id, 2);
        app.composer.set("text");
        press(&mut app, KeyCode::Tab, now);
        assert_eq!(app.focus, 2);
        ctrl(&mut app, 'o', now);
        assert_eq!(app.focus, 3);
        assert!(press(&mut app, KeyCode::Esc, now).is_empty());
        assert_eq!(app.focus, MAIN);
        app.focus = 3;
        press(&mut app, KeyCode::Enter, now);
        assert_eq!(app.focus, MAIN);
    }

    #[test]
    fn scrolling_holds_its_place_until_end() {
        let (mut app, now) = app();
        app.view.set(View {
            height: 10,
            max_top: 50,
        });
        press(&mut app, KeyCode::PageUp, now);
        assert_eq!(app.main().scroll, Scroll::At(42));
        wheel(&mut app, MouseEventKind::ScrollUp, now);
        assert_eq!(app.main().scroll, Scroll::At(39));
        agent(&mut app, 0, AgentEvent::Text { text: "x".into() }, now);
        assert_eq!(app.main().scroll, Scroll::At(39));
        press(&mut app, KeyCode::End, now);
        assert_eq!(app.main().scroll, Scroll::Follow);
        for _ in 0..9 {
            press(&mut app, KeyCode::PageUp, now);
        }
        assert_eq!(app.main().scroll, Scroll::At(0));
        app.composer.set("ab");
        press(&mut app, KeyCode::Left, now);
        press(&mut app, KeyCode::End, now);
        assert_eq!(app.main().scroll, Scroll::At(0));
        key(&mut app, KeyCode::End, KeyModifiers::CONTROL, now);
        assert_eq!(app.main().scroll, Scroll::Follow);
        press(&mut app, KeyCode::PageUp, now);
        press(&mut app, KeyCode::PageDown, now);
        assert_eq!(app.main().scroll, Scroll::Follow);
    }

    #[test]
    fn the_popup_completes() {
        let (mut app, now) = app();
        type_text(&mut app, "/", now);
        press(&mut app, KeyCode::Up, now);
        press(&mut app, KeyCode::Down, now);
        press(&mut app, KeyCode::Down, now);
        assert_eq!(app.picked, 1);
        press(&mut app, KeyCode::Tab, now);
        assert_eq!(app.composer.text(), "/model");
        assert!(app.popup().is_empty());
        app.composer.take();
        // A command that takes nothing runs on the first Enter.
        type_text(&mut app, "/us", now);
        assert_eq!(
            press(&mut app, KeyCode::Enter, now),
            [UiAction::Show("usage".into())]
        );
        type_text(&mut app, "/us", now);
        press(&mut app, KeyCode::Esc, now);
        assert!(app.popup().is_empty());
        assert!(press(&mut app, KeyCode::Enter, now).is_empty());
        assert!(app.flash.is_some());
    }

    #[test]
    fn editing_keys_reach_the_composer() {
        let (mut app, now) = app();
        let none = KeyModifiers::NONE;
        let (ctrl, alt) = (KeyModifiers::CONTROL, KeyModifiers::ALT);
        for (start, code, mods, typed) in [
            ("a b", KeyCode::Backspace, none, "a |"),
            ("a b", KeyCode::Backspace, alt, "a |"),
            ("a b", KeyCode::Char('w'), ctrl, "a |"),
            ("a b", KeyCode::Char('u'), ctrl, "|"),
            ("a b", KeyCode::Home, none, "|a b"),
            ("a b", KeyCode::Char('a'), ctrl, "|a b"),
            ("a b", KeyCode::Char('e'), ctrl, "a b|"),
            ("a b", KeyCode::Left, ctrl, "a |b"),
            ("a b", KeyCode::Char('b'), alt, "a |b"),
            ("a b", KeyCode::Right, none, "a b|"),
            ("a b", KeyCode::Right, ctrl, "a b|"),
            ("a b", KeyCode::Char('f'), alt, "a b|"),
            ("a b", KeyCode::Char('k'), ctrl, "a b|"),
            ("a b", KeyCode::Delete, none, "a b|"),
            ("a b", KeyCode::Enter, alt, "a b\n|"),
            ("a b", KeyCode::Char('j'), ctrl, "a b\n|"),
            ("a b", KeyCode::Char('@'), ctrl | alt, "a b@|"),
            ("a b", KeyCode::Char('z'), ctrl, "a b|"),
            ("a b", KeyCode::F(5), none, "a b|"),
            ("a\nb", KeyCode::Up, none, "a|\nb"),
            ("a\nb", KeyCode::Down, none, "a\nb|"),
        ] {
            app.composer.set(start);
            key(&mut app, code, mods, now);
            app.composer.insert("|");
            assert_eq!(app.composer.text(), typed, "{code:?} {mods:?}");
        }
        ctrl_t(&mut app, now);
        assert!(app.show_thoughts);
    }

    fn ctrl_t(app: &mut App, now: Instant) {
        ctrl(app, 't', now);
    }

    #[test]
    fn other_input_only_redraws_when_it_matters() {
        let (mut app, now) = app();
        let mut input = |event| app.on_input(&event, now).is_some();
        assert!(input(Event::Paste("a\nb".into())));
        assert!(input(Event::Resize(1, 1)));
        assert!(!input(Event::FocusGained));
        assert!(!input(Event::Mouse(mouse(MouseEventKind::Moved))));
        assert!(!input(Event::Mouse(mouse(MouseEventKind::Down(
            MouseButton::Left
        )))));
        let mut release = KeyEvent::from(KeyCode::Char('x'));
        release.kind = KeyEventKind::Release;
        assert!(!input(Event::Key(release)));
        assert!(input(Event::Key(KeyEvent::from(KeyCode::Char('c')))));
        assert_eq!(app.composer.text(), "a\nbc");
    }

    fn mouse(kind: MouseEventKind) -> MouseEvent {
        MouseEvent {
            kind,
            column: 0,
            row: 0,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn wheel(app: &mut App, kind: MouseEventKind, now: Instant) {
        app.on_input(&Event::Mouse(mouse(kind)), now);
    }

    #[test]
    fn streams_join_and_tools_settle() {
        let (mut app, now) = app();
        let tool = |id: &str, detail: &str| AgentEvent::ToolStart {
            id: id.into(),
            name: "Edit".into(),
            detail: detail.into(),
        };
        let end = |id: &str, ok| AgentEvent::ToolEnd { id: id.into(), ok };
        for event in [
            AgentEvent::Session {
                native_id: "s".into(),
            },
            AgentEvent::Model {
                name: "Claude Opus 5".into(),
            },
            AgentEvent::Thought { text: "h".into() },
            AgentEvent::Thought { text: "m".into() },
            AgentEvent::Text {
                text: "a\x1b".into(),
            },
            AgentEvent::Text {
                text: "[31mb".into(),
            },
            tool("1", ""),
            tool("1", "src/\x1b[1mmain.rs"),
            tool("2", "left open"),
            end("1", true),
            end("nope", true),
            AgentEvent::Image {
                path: "a.png".into(),
            },
            AgentEvent::Notice { text: "n".into() },
        ] {
            agent(&mut app, 0, event, now);
        }
        app.on_event(finish(Some("boom")), now);
        let items: Vec<_> = app.main().entries.iter().skip(1).map(|e| &e.item).collect();
        let tool = |id: &str, detail: &str, ok| Item::Tool {
            id: id.into(),
            name: "Edit".into(),
            detail: detail.into(),
            ok: Some(ok),
        };
        assert_eq!(
            items,
            [
                &Item::Thought("hm".into()),
                &Item::Text("a\x1b[31mb".into()),
                &tool("1", "src/main.rs", true),
                &tool("2", "left open", false),
                &Item::Image("a.png".into()),
                &Item::Notice("n".into()),
                &Item::Error("boom".into()),
            ]
        );
        assert_eq!(app.main().name, ("Claude Opus 5"));
    }

    #[test]
    fn motion_stops_when_nothing_happens() {
        let (mut app, now) = app();
        assert_eq!(app.frame_interval(), None);
        send(&mut app, "/model", now);
        assert!(app.frame_interval().is_some());
        for provider in ProviderId::ALL {
            offer(&mut app, provider, now);
        }
        assert_eq!(app.frame_interval(), None);
        press(&mut app, KeyCode::Esc, now);
        let later = now + secs(1);
        send(&mut app, "go", later);
        assert!(app.frame_interval().is_some());
        app.on_event(finish(None), later);
        assert_eq!(app.frame_interval(), None);
        ctrl(&mut app, 'c', later);
        assert!(app.frame_interval().is_some());
        app.presented(later + secs(3));
        assert_eq!(app.frame_interval(), None);
    }
}
