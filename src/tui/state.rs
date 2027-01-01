//! Everything the interface knows, and how events and keys change it. No terminal in here.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    rc::Rc,
    sync::mpsc::Sender,
    time::{Duration, Instant},
};

use ratatui::{
    crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseEventKind},
    layout::Rect,
    text::Line,
};

use crate::{
    config::{LEAD, Mode, ProviderId},
    event::{
        AgentEvent, Decision, EngineEvent, LaneId, LaneStatus, MANDOR, PermissionRequest, ToolKind,
        UiAction, Usage,
    },
};

use super::{
    Boot,
    command::{self, Choice, Command},
    composer::Composer,
    text::{one_line, reveal},
    theme::{Depth, Theme},
};

/// How long the opening animation runs.
pub const SPLASH: Duration = Duration::from_millis(1500);
/// Keys are ignored until a permission prompt has been on screen, untouched, for this long.
pub const GUARD: Duration = Duration::from_millis(300);
/// How long the first Ctrl+C stays armed.
const QUIT_WINDOW: Duration = Duration::from_secs(2);
/// Finished workers kept around to look back at.
const MAX_CLOSED: usize = 12;
const WHEEL: isize = 3;
/// The smallest window a permission prompt can be read in, and so answered in.
pub const MIN_ASK: (u16, u16) = (34, 9);

/// Whether a permission prompt fits a window of this size.
#[must_use]
pub const fn readable(area: Rect) -> bool {
    area.width >= MIN_ASK.0 && area.height >= MIN_ASK.1
}

/// One block of a transcript. Agent text is stored raw and cleaned when drawn, because an escape
/// sequence can arrive split over two deltas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    User(String),
    /// The job a worker was handed.
    Task(String),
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
        role: String,
        provider: ProviderId,
        model: Option<String>,
        title: String,
    },
    /// A worker came back.
    Back {
        role: String,
        provider: ProviderId,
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
    pub theme: &'static str,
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
    /// Seated, nothing to do yet.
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
    pub role: String,
    pub provider: ProviderId,
    pub model: Option<String>,
    pub title: String,
    pub status: Status,
    pub since: Instant,
    pub took: Option<Duration>,
    pub usage: Usage,
    pub entries: Vec<Entry>,
    pub scroll: Scroll,
}

impl Lane {
    fn mandor(crew: &[(String, String)], now: Instant) -> Self {
        let mut lane = Self::new(MANDOR, LEAD.into(), ProviderId::Claude, now);
        lane.reseat(crew);
        lane
    }

    fn new(id: LaneId, role: String, provider: ProviderId, now: Instant) -> Self {
        Self {
            id,
            role,
            provider,
            model: None,
            title: String::new(),
            status: Status::Idle,
            since: now,
            took: None,
            usage: Usage::default(),
            entries: Vec::new(),
            scroll: Scroll::Follow,
        }
    }

    fn reseat(&mut self, crew: &[(String, String)]) {
        if let Some((_, spec)) = crew.iter().find(|(role, _)| role == LEAD)
            && let Some((provider, model)) = parse_spec(spec)
        {
            self.provider = provider;
            self.model = model;
        }
    }

    pub fn elapsed(&self, now: Instant) -> Duration {
        self.took
            .unwrap_or_else(|| now.saturating_duration_since(self.since))
    }

    fn push(&mut self, item: Item) {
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
            AgentEvent::Model { name } => self.model = Some(one_line(&name)),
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

/// Splits `provider[:model][/effort]`.
#[must_use]
pub fn parse_spec(spec: &str) -> Option<(ProviderId, Option<String>)> {
    let rest = spec.split('/').next().unwrap_or(spec);
    let (provider, model) = match rest.split_once(':') {
        Some((provider, model)) => (provider, Some(one_line(model))),
        None => (rest, None),
    };
    Some((provider.parse().ok()?, model))
}

/// A tool waiting for the user's verdict. Dropping it denies.
#[derive(Debug)]
pub struct Ask {
    pub lane: LaneId,
    pub role: String,
    pub provider: Option<ProviderId>,
    pub title: String,
    pub detail: String,
    pub kind: ToolKind,
    reply: Sender<Decision>,
    /// Since when the user has been able to read it without touching a key.
    quiet_since: Option<Instant>,
    pub scroll: usize,
}

impl Ask {
    /// Whether keys count yet.
    #[must_use]
    pub fn ready(&self, now: Instant) -> bool {
        self.quiet_since
            .is_some_and(|at| now.saturating_duration_since(at) >= GUARD)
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
    pub modal_max: usize,
}

/// The whole interface.
#[derive(Debug)]
pub struct App {
    pub theme: Theme,
    pub depth: Depth,
    pub mode: Mode,
    pub project: String,
    pub crew: Vec<(String, String)>,
    pub skills: Vec<String>,
    /// The mandor is always first.
    pub lanes: Vec<Lane>,
    pub focus: LaneId,
    pub composer: Composer,
    pub picked: usize,
    popup_closed: bool,
    pub queue: VecDeque<String>,
    pub turn: Option<Turn>,
    pub asks: VecDeque<Ask>,
    /// An inline error under the transcript, until the next key.
    pub flash: Option<String>,
    pub show_thoughts: bool,
    pub quit: bool,
    pub view: Cell<View>,
    quit_armed: Option<Instant>,
    started: Instant,
    splash_skipped: bool,
    boot_notices: usize,
    /// Usage of workers that left the board.
    retired: Usage,
}

impl App {
    #[must_use]
    pub fn new(boot: Boot, depth: Depth, now: Instant) -> Self {
        let mut mandor = Lane::mandor(&boot.crew, now);
        for notice in &boot.notices {
            mandor.push(Item::Notice(notice.clone()));
        }
        Self {
            theme: Theme::named(&boot.theme),
            depth,
            mode: boot.mode,
            project: one_line(&boot.project),
            crew: boot.crew,
            skills: boot.skills.iter().map(|name| one_line(name)).collect(),
            lanes: vec![mandor],
            focus: MANDOR,
            composer: Composer::default(),
            picked: 0,
            popup_closed: false,
            queue: VecDeque::new(),
            turn: None,
            asks: VecDeque::new(),
            flash: None,
            show_thoughts: false,
            quit: false,
            view: Cell::default(),
            quit_armed: None,
            started: now,
            splash_skipped: false,
            boot_notices: boot.notices.len(),
            retired: Usage::default(),
        }
    }

    /// Time since start, the clock every animation runs on.
    #[must_use]
    pub fn clock(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.started)
    }

    /// Progress of the opening animation, `None` once it is over.
    #[must_use]
    pub fn splash(&self, now: Instant) -> Option<f32> {
        let at = self.clock(now);
        (!self.splash_skipped && at < SPLASH).then(|| at.as_secs_f32() / SPLASH.as_secs_f32())
    }

    /// Nothing has happened yet, so the welcome screen is still up.
    #[must_use]
    pub fn is_fresh(&self) -> bool {
        self.turn.is_none() && self.mandor().entries.len() == self.boot_notices
    }

    /// How long until the next frame is due, or `None` when nothing moves.
    #[must_use]
    pub fn frame_interval(&self, now: Instant) -> Option<Duration> {
        let ms = Duration::from_millis;
        if self.splash(now).is_some() {
            Some(ms(33))
        } else if let Some(ask) = self.asks.front() {
            Some(ms(if ask.ready(now) { 250 } else { 50 }))
        } else if self.turn.is_some() || self.lanes.iter().any(|l| l.status == Status::Working) {
            Some(ms(90))
        } else {
            self.quit_armed.map(|_| ms(250))
        }
    }

    #[must_use]
    pub fn mandor(&self) -> &Lane {
        &self.lanes[0]
    }

    fn mandor_mut(&mut self) -> &mut Lane {
        &mut self.lanes[0]
    }

    #[must_use]
    pub fn lane(&self, id: LaneId) -> Option<&Lane> {
        self.lanes.iter().find(|lane| lane.id == id)
    }

    /// The lane in the left pane.
    #[must_use]
    pub fn focused(&self) -> &Lane {
        self.lane(self.focus).unwrap_or(self.mandor())
    }

    /// Lanes in board order: the mandor, whoever works, then the latest to finish.
    #[must_use]
    pub fn board(&self) -> Vec<&Lane> {
        let mut rest: Vec<_> = self.lanes.iter().skip(1).collect();
        rest.sort_by_key(|lane| match lane.status {
            Status::Closed(_) => (1, u32::MAX - lane.id),
            _ => (0, lane.id),
        });
        std::iter::once(self.mandor()).chain(rest).collect()
    }

    /// Crew members without a lane on the board.
    #[must_use]
    pub fn bench(&self) -> Vec<&(String, String)> {
        self.crew
            .iter()
            .filter(|(role, _)| role != LEAD && !self.lanes.iter().any(|lane| lane.role == *role))
            .collect()
    }

    /// Tokens and cost over every lane of this session.
    #[must_use]
    pub fn usage(&self) -> Usage {
        let mut total = self.retired;
        for lane in &self.lanes {
            total.add(lane.usage);
        }
        total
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
        command::complete(self.composer.text(), &self.skills, &self.crew)
    }

    /// Tells the app a frame is on screen. A permission prompt only starts accepting keys after
    /// it was really shown, and stops when the window got too small to read it.
    pub fn presented(&mut self, area: Rect, now: Instant) {
        if let Some(ask) = self.asks.front_mut() {
            if readable(area) {
                ask.quiet_since.get_or_insert(now);
            } else {
                ask.quiet_since = None;
            }
        }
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
            EngineEvent::LaneOpened {
                lane,
                role,
                provider,
                model,
                title,
            } => self.open(lane, &role, provider, model.as_deref(), &title, now),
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
            EngineEvent::Permission {
                lane,
                request,
                reply,
            } => self.ask(lane, &request, reply),
            EngineEvent::ModeChanged { mode } => self.mode = mode,
            EngineEvent::CrewChanged { crew } => {
                self.mandor_mut().reseat(&crew);
                self.crew = crew;
            }
            EngineEvent::Notice { text } => self.mandor_mut().push(Item::Notice(text)),
        }
        Vec::new()
    }

    fn begin(&mut self, now: Instant) {
        self.turn = Some(Turn {
            since: now,
            cancelling: false,
        });
        self.mandor_mut().start(now);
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
        let lane = self.mandor_mut();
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
        let working: Vec<LaneId> = self
            .lanes
            .iter()
            .filter(|lane| lane.status == Status::Working)
            .map(|lane| lane.id)
            .collect();
        self.asks.retain(|ask| working.contains(&ask.lane));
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

    fn open(
        &mut self,
        id: LaneId,
        role: &str,
        provider: ProviderId,
        model: Option<&str>,
        title: &str,
        now: Instant,
    ) {
        let (role, title, model) = (one_line(role), one_line(title), model.map(one_line));
        if id != MANDOR {
            self.mandor_mut().push(Item::Sent {
                role: role.clone(),
                provider,
                model: model.clone(),
                title: title.clone(),
            });
        }
        let at = match self.lanes.iter().position(|lane| lane.id == id) {
            Some(at) => at,
            None => {
                self.lanes.push(Lane::new(id, role, provider, now));
                self.lanes.len() - 1
            }
        };
        let lane = &mut self.lanes[at];
        lane.provider = provider;
        lane.model = model.or(lane.model.take());
        lane.title.clone_from(&title);
        lane.start(now);
        if id != MANDOR {
            lane.push(Item::Task(title));
        }
    }

    fn close(&mut self, id: LaneId, status: LaneStatus, summary: String, now: Instant) {
        self.asks.retain(|ask| ask.lane != id);
        let Some(lane) = self.lanes.iter_mut().find(|lane| lane.id == id) else {
            return;
        };
        lane.stop(Status::Closed(status), now);
        if id == MANDOR {
            return;
        }
        let item = Item::Back {
            role: lane.role.clone(),
            provider: lane.provider,
            status,
            took: lane.elapsed(now),
            summary,
        };
        self.mandor_mut().push(item);
        self.retire();
    }

    /// Lets go of the oldest finished workers, except the one being looked at.
    fn retire(&mut self) {
        let closed = |lane: &Lane| matches!(lane.status, Status::Closed(_)) && lane.id != MANDOR;
        let extra = self.lanes.iter().filter(|lane| closed(lane)).count();
        if extra > MAX_CLOSED
            && let Some(at) = self
                .lanes
                .iter()
                .position(|lane| closed(lane) && lane.id != self.focus)
        {
            self.retired.add(self.lanes.remove(at).usage);
        }
    }

    fn ask(&mut self, lane: LaneId, request: &PermissionRequest, reply: Sender<Decision>) {
        let from = self.lane(lane);
        self.asks.push_back(Ask {
            lane,
            role: from.map_or_else(|| format!("lane {lane}"), |lane| lane.role.clone()),
            provider: from.map(|lane| lane.provider),
            title: reveal(&request.title),
            detail: reveal(&request.detail),
            kind: request.kind,
            reply,
            quiet_since: None,
            scroll: 0,
        });
    }

    /// Applies terminal input. `None` means nothing changed and no frame is needed.
    pub fn on_input(&mut self, event: &Event, now: Instant) -> Option<Vec<UiAction>> {
        match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => Some(self.on_key(*key, now)),
            Event::Paste(text) => {
                if self.asks.is_empty() {
                    self.composer.insert(text);
                    self.edited();
                }
                Some(Vec::new())
            }
            Event::Mouse(mouse) => {
                let delta = match mouse.kind {
                    MouseEventKind::ScrollUp => -WHEEL,
                    MouseEventKind::ScrollDown => WHEEL,
                    _ => return None,
                };
                self.scroll(delta);
                Some(Vec::new())
            }
            Event::Resize(..) => Some(Vec::new()),
            _ => None,
        }
    }

    /// Applies one key press.
    pub fn on_key(&mut self, key: KeyEvent, now: Instant) -> Vec<UiAction> {
        self.splash_skipped = true;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if ctrl && key.code == KeyCode::Char('c') {
            return self.interrupt(now);
        }
        self.quit_armed = None;
        if !self.asks.is_empty() {
            self.answer(key, now);
            return Vec::new();
        }
        self.flash = None;
        match key.code {
            KeyCode::Char('j') if ctrl => self.type_in("\n"),
            KeyCode::Enter if alt || key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.type_in("\n");
            }
            KeyCode::Enter => return self.enter(now),
            KeyCode::BackTab => return vec![UiAction::SetMode(self.mode.cycle())],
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
        let stoppable = self.turn.is_some_and(|turn| !turn.cancelling);
        if stoppable || !self.asks.is_empty() {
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
        while let Some(ask) = self.asks.pop_front() {
            let _ = ask.reply.send(Decision::Deny);
        }
        if let Some(turn) = &mut self.turn {
            turn.cancelling = true;
        }
        vec![UiAction::Cancel]
    }

    fn escape(&mut self) -> Vec<UiAction> {
        if !self.popup().is_empty() {
            self.popup_closed = true;
        } else if self.focus != MANDOR {
            self.focus = MANDOR;
        } else if self.turn.is_some_and(|turn| !turn.cancelling) {
            return self.cancel();
        }
        Vec::new()
    }

    /// A key while a permission prompt is up. Only three keys decide, and only once the prompt has
    /// been readable for a moment. Anything typed before that restarts the wait.
    fn answer(&mut self, key: KeyEvent, now: Instant) {
        let max = self.view.get().modal_max;
        let Some(ask) = self.asks.front_mut() else {
            return;
        };
        if !ask.ready(now) {
            if ask.quiet_since.is_some() {
                ask.quiet_since = Some(now);
            }
            return;
        }
        let plain = key.modifiers.difference(KeyModifiers::SHIFT).is_empty();
        let top = ask.scroll.min(max);
        let decision = match key.code {
            KeyCode::Esc => Decision::Deny,
            KeyCode::Char('y' | 'Y') if plain => Decision::Once,
            KeyCode::Char('a' | 'A') if plain => Decision::Session,
            KeyCode::Char('n' | 'N') if plain => Decision::Deny,
            other => {
                ask.scroll = match other {
                    KeyCode::Up => top.saturating_sub(1),
                    KeyCode::Down => (top + 1).min(max),
                    KeyCode::PageUp => top.saturating_sub(8),
                    KeyCode::PageDown => (top + 8).min(max),
                    _ => top,
                };
                return;
            }
        };
        if let Some(ask) = self.asks.pop_front() {
            let _ = ask.reply.send(decision);
        }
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
                    self.flash =
                        Some("The crew is still working. Press Esc to stop it first.".into());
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
        self.composer.take();
        self.composer.remember(&text);
        self.edited();
        self.focus = MANDOR;
        self.follow();
        match action {
            Command::Help => self.mandor_mut().push(Item::Notice(command::help())),
            Command::Theme(name) => self.theme = Theme::named(&name),
            Command::Act(UiAction::Prompt(text)) if self.turn.is_some() => {
                self.queue.push_back(text);
            }
            Command::Act(UiAction::Prompt(text)) => return vec![self.send(text, now)],
            Command::Act(action) => {
                match action {
                    UiAction::Quit => self.quit = true,
                    UiAction::NewSession => self.reset(now),
                    _ => {}
                }
                return vec![action];
            }
        }
        Vec::new()
    }

    fn send(&mut self, text: String, now: Instant) -> UiAction {
        self.begin(now);
        self.mandor_mut().push(Item::User(text.clone()));
        UiAction::Prompt(text)
    }

    fn reset(&mut self, now: Instant) {
        self.lanes = vec![Lane::mandor(&self.crew, now)];
        self.retired = Usage::default();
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
        if let Some(ask) = self.asks.front_mut() {
            ask.scroll = ask.scroll.saturating_add_signed(delta).min(view.modal_max);
            return;
        }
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
    use std::sync::mpsc::{Receiver, channel};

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

    fn request(app: &mut App, lane: LaneId, now: Instant) -> Receiver<Decision> {
        let (reply, answer) = channel();
        let request = PermissionRequest {
            title: "Bash".into(),
            detail: "ls\x1b[2K".into(),
            kind: ToolKind::Execute,
        };
        app.on_event(
            EngineEvent::Permission {
                lane,
                request,
                reply,
            },
            now,
        );
        answer
    }

    const SCREEN: Rect = Rect::new(0, 0, 80, 24);

    #[test]
    fn a_prompt_starts_a_turn() {
        let (mut app, now) = app();
        assert!(app.is_fresh());
        assert_eq!(send(&mut app, "  gas pol  ", now), prompt("  gas pol"));
        assert!(app.composer.is_empty() && !app.is_fresh());
        assert_eq!(app.mandor().status, Status::Working);
        app.on_event(EngineEvent::TurnStarted, now + secs(1));
        assert_eq!(app.turn.unwrap().since, now);
        assert!(app.on_event(finish(None), now + secs(3)).is_empty());
        assert!(app.turn.is_none());
        let entries = &app.mandor().entries;
        assert_eq!(entries.last().unwrap().item, Item::TurnEnd(secs(3)));
        assert_eq!(app.mandor().elapsed(now + secs(99)), secs(3));
        assert!(send(&mut app, "   ", now).is_empty());
    }

    #[test]
    fn a_turn_the_engine_starts_counts_too() {
        let (mut app, now) = app();
        app.on_event(EngineEvent::TurnStarted, now);
        assert!(app.turn.is_some());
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
            let last = &app.mandor().entries.last().unwrap().item;
            match error {
                None => assert_eq!(*last, Item::Notice("Stopped.".into())),
                Some(text) => assert_eq!(*last, Item::Error(text.into())),
            }
        }
    }

    #[test]
    fn early_keys_cannot_answer_a_permission() {
        let (mut app, now) = app();
        open(&mut app, 1, "tukang", now);
        let answer = request(&mut app, 1, now);
        // Not on screen yet, no matter how long it took.
        press(&mut app, KeyCode::Char('y'), now + secs(5));
        app.presented(SCREEN, now + secs(5));
        let shown = now + secs(5);
        press(&mut app, KeyCode::Char('y'), shown + ms(100));
        // Typing restarts the wait.
        press(&mut app, KeyCode::Char('a'), shown + ms(350));
        press(&mut app, KeyCode::Esc, shown + ms(600));
        assert!(answer.try_recv().is_err());
        // These never decide.
        for code in [KeyCode::Enter, KeyCode::Char(' '), KeyCode::Tab] {
            press(&mut app, code, shown + secs(1));
        }
        key(
            &mut app,
            KeyCode::Char('y'),
            KeyModifiers::CONTROL,
            shown + secs(1),
        );
        assert!(answer.try_recv().is_err());
        press(&mut app, KeyCode::Char('y'), shown + secs(1));
        assert_eq!(answer.try_recv(), Ok(Decision::Once));
        assert!(app.composer.is_empty());
    }

    #[test]
    fn permissions_queue_and_each_has_its_own_wait() {
        let (mut app, now) = app();
        open(&mut app, 1, "tukang", now);
        let answers = [1, 9, 0, 0].map(|lane| request(&mut app, lane, now));
        assert_eq!(app.asks[0].role, "tukang");
        assert_eq!(app.asks[1].role, "lane 9");
        assert_eq!(app.asks[0].detail, "ls<U+001B>[2K");
        let mut at = now;
        for (code, want) in [
            (KeyCode::Char('a'), Decision::Session),
            (KeyCode::Char('n'), Decision::Deny),
            (KeyCode::Esc, Decision::Deny),
            (KeyCode::Char('Y'), Decision::Once),
        ] {
            app.presented(SCREEN, at);
            let left = app.asks.len();
            press(&mut app, code, at + secs(1));
            // A double press does not reach the next one.
            press(&mut app, code, at + secs(1));
            assert_eq!(app.asks.len(), left - 1);
            assert_eq!(answers[4 - left].try_recv(), Ok(want));
            at += secs(1);
        }
    }

    #[test]
    fn an_unreadable_prompt_cannot_be_answered() {
        let (mut app, now) = app();
        let answer = request(&mut app, 0, now);
        app.presented(SCREEN, now);
        app.presented(Rect::new(0, 0, 20, 5), now + secs(1));
        press(&mut app, KeyCode::Char('y'), now + secs(2));
        assert!(answer.try_recv().is_err());
        assert_eq!(ctrl(&mut app, 'c', now + secs(2)), [UiAction::Cancel]);
        assert_eq!(answer.try_recv(), Ok(Decision::Deny));
    }

    #[test]
    fn prompts_of_a_finished_lane_disappear() {
        let (mut app, now) = app();
        send(&mut app, "go", now);
        open(&mut app, 1, "tukang", now);
        open(&mut app, 2, "pengawas", now);
        let answers = [0, 1, 2].map(|lane| request(&mut app, lane, now));
        close(&mut app, 1, LaneStatus::Failed, now);
        app.on_event(finish(None), now);
        assert_eq!(app.asks.len(), 1);
        assert_eq!(app.asks[0].lane, 2);
        assert!(answers[0].recv().is_err() && answers[1].recv().is_err());
    }

    #[test]
    fn long_permissions_scroll() {
        let (mut app, now) = app();
        let _answer = request(&mut app, 0, now);
        app.presented(SCREEN, now);
        app.view.set(View {
            modal_max: 10,
            ..View::default()
        });
        let later = now + secs(1);
        for (code, want) in [
            (KeyCode::PageDown, 8),
            (KeyCode::Down, 9),
            (KeyCode::PageDown, 10),
            (KeyCode::Up, 9),
            (KeyCode::PageUp, 1),
        ] {
            press(&mut app, code, later);
            assert_eq!(app.asks[0].scroll, want);
        }
        wheel(&mut app, MouseEventKind::ScrollDown, later);
        assert_eq!(app.asks[0].scroll, 4);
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
        app.presented(SCREEN, now + secs(6));
        assert!(app.is_quit_armed(now + secs(6)));
        assert_eq!(ctrl(&mut app, 'c', now + secs(6)), [UiAction::Quit]);
        assert!(app.quit);
    }

    #[test]
    fn modes_change_only_when_the_engine_says_so() {
        let (mut app, now) = app();
        assert_eq!(
            press(&mut app, KeyCode::BackTab, now),
            [UiAction::SetMode(Mode::Edits)]
        );
        assert_eq!(app.mode, Mode::Ask);
        app.on_event(EngineEvent::ModeChanged { mode: Mode::Yolo }, now);
        assert_eq!(app.mode, Mode::Yolo);
    }

    #[test]
    fn commands_run_or_explain() {
        let (mut app, now) = app();
        assert!(send(&mut app, "/help", now).is_empty());
        assert!(
            matches!(&app.mandor().entries.last().unwrap().item, Item::Notice(t) if t.contains("/undo"))
        );
        send(&mut app, "/theme kopi", now);
        assert_eq!(app.theme.name, "kopi");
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

    #[test]
    fn a_new_session_forgets_everything() {
        let (mut app, now) = app();
        send(&mut app, "go", now);
        open(&mut app, 1, "tukang", now);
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
        assert_eq!(app.usage().input_tokens, 5);
        assert_eq!(send(&mut app, "/new", now), [UiAction::NewSession]);
        assert!(app.is_fresh());
        assert_eq!((app.lanes.len(), app.usage().input_tokens), (1, 0));
        // Stragglers of the old session are ignored.
        agent(&mut app, 1, AgentEvent::Text { text: "x".into() }, now);
        close(&mut app, 1, LaneStatus::Done, now);
        assert!(app.is_fresh());
    }

    #[test]
    fn lanes_report_into_the_mandor_transcript() {
        let (mut app, now) = app();
        open(&mut app, 1, "tukang", now);
        open(&mut app, 0, "mandor", now);
        assert_eq!(app.mandor().model.as_deref(), Some("m1"));
        close(&mut app, 1, LaneStatus::Done, now + secs(2));
        close(&mut app, 0, LaneStatus::Done, now + secs(2));
        let items: Vec<_> = app.mandor().entries.iter().map(|e| &e.item).collect();
        assert!(matches!(items[1], Item::Sent { role, .. } if role == "tukang"));
        assert!(matches!(items[2], Item::Back { took, .. } if *took == secs(2)));
        assert_eq!(items.len(), 3);
        assert_eq!(app.bench().len(), 1);
        // The same worker gets a second job.
        open(&mut app, 1, "tukang", now + secs(9));
        assert_eq!(app.lanes.len(), 2);
        assert_eq!(app.lane(1).unwrap().elapsed(now + secs(10)), secs(1));
        assert!(matches!(
            app.mandor().entries.last().unwrap().item,
            Item::Sent { .. }
        ));
    }

    #[test]
    fn old_workers_retire_but_their_tokens_stay() {
        let (mut app, now) = app();
        for id in 1..=20 {
            open(&mut app, id, "tukang", now);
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
        assert_eq!(app.usage().output_tokens, 20);
    }

    #[test]
    fn tab_walks_the_crew_and_esc_returns() {
        let (mut app, now) = app();
        press(&mut app, KeyCode::Tab, now);
        assert_eq!(app.focus, MANDOR);
        for id in 1..=3 {
            open(&mut app, id, "tukang", now);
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
        assert_eq!(app.focus, MANDOR);
        app.focus = 3;
        press(&mut app, KeyCode::Enter, now);
        assert_eq!(app.focus, MANDOR);
    }

    #[test]
    fn scrolling_holds_its_place_until_end() {
        let (mut app, now) = app();
        app.view.set(View {
            height: 10,
            max_top: 50,
            modal_max: 0,
        });
        press(&mut app, KeyCode::PageUp, now);
        assert_eq!(app.mandor().scroll, Scroll::At(42));
        wheel(&mut app, MouseEventKind::ScrollUp, now);
        assert_eq!(app.mandor().scroll, Scroll::At(39));
        agent(&mut app, 0, AgentEvent::Text { text: "x".into() }, now);
        assert_eq!(app.mandor().scroll, Scroll::At(39));
        press(&mut app, KeyCode::End, now);
        assert_eq!(app.mandor().scroll, Scroll::Follow);
        for _ in 0..9 {
            press(&mut app, KeyCode::PageUp, now);
        }
        assert_eq!(app.mandor().scroll, Scroll::At(0));
        app.composer.set("ab");
        press(&mut app, KeyCode::Left, now);
        press(&mut app, KeyCode::End, now);
        assert_eq!(app.mandor().scroll, Scroll::At(0));
        key(&mut app, KeyCode::End, KeyModifiers::CONTROL, now);
        assert_eq!(app.mandor().scroll, Scroll::Follow);
        press(&mut app, KeyCode::PageUp, now);
        press(&mut app, KeyCode::PageDown, now);
        assert_eq!(app.mandor().scroll, Scroll::Follow);
    }

    #[test]
    fn the_popup_completes() {
        let (mut app, now) = app();
        type_text(&mut app, "/", now);
        press(&mut app, KeyCode::Up, now);
        press(&mut app, KeyCode::Down, now);
        press(&mut app, KeyCode::Down, now);
        assert_eq!(app.picked, 1);
        // `/mode` needs a value, so Enter only fills it in.
        assert!(press(&mut app, KeyCode::Enter, now).is_empty());
        assert_eq!(app.composer.text(), "/mode ");
        press(&mut app, KeyCode::Tab, now);
        assert_eq!(app.composer.text(), "/mode plan");
        assert!(app.popup().is_empty());
        assert_eq!(
            press(&mut app, KeyCode::Enter, now),
            [UiAction::SetMode(Mode::Plan)]
        );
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
        let _answer = request(&mut app, 0, now);
        app.on_input(&Event::Paste("y".into()), now);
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
                name: "opus 5".into(),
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
        let items: Vec<_> = app
            .mandor()
            .entries
            .iter()
            .skip(1)
            .map(|e| &e.item)
            .collect();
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
        assert_eq!(app.mandor().model.as_deref(), Some("opus 5"));
    }

    #[test]
    fn the_crew_can_be_reseated() {
        let (mut app, now) = app();
        let crew = vec![
            ("mandor".into(), "kiro:auto/high".into()),
            ("odd".into(), "llama".into()),
        ];
        app.on_event(EngineEvent::CrewChanged { crew }, now);
        assert_eq!(app.mandor().provider, ProviderId::Kiro);
        assert_eq!(app.mandor().model.as_deref(), Some("auto"));
        assert_eq!(app.bench().len(), 1);
        app.on_event(EngineEvent::CrewChanged { crew: vec![] }, now);
        assert_eq!(app.mandor().provider, ProviderId::Kiro);
    }

    #[test]
    fn motion_stops_when_nothing_happens() {
        let (mut app, now) = app();
        assert!(app.frame_interval(now).is_some());
        let later = now + SPLASH;
        assert_eq!(app.splash(later), None);
        assert_eq!(app.frame_interval(later), None);
        send(&mut app, "go", later);
        assert!(app.frame_interval(later).is_some());
        let _answer = request(&mut app, 0, later);
        assert_eq!(app.frame_interval(later), Some(ms(50)));
        app.presented(SCREEN, later);
        assert_eq!(app.frame_interval(later + secs(1)), Some(ms(250)));
        app.on_event(finish(None), later);
        assert_eq!(app.frame_interval(later), None);
        ctrl(&mut app, 'c', later);
        assert!(app.frame_interval(later).is_some());
        app.presented(SCREEN, later + secs(3));
        assert_eq!(app.frame_interval(later + secs(3)), None);
    }

    #[test]
    fn any_key_skips_the_splash() {
        let (mut app, now) = app();
        assert!(app.splash(now).is_some());
        press(&mut app, KeyCode::Char('g'), now);
        assert!(app.splash(now).is_none());
        assert_eq!(app.composer.text(), "g");
    }
}
