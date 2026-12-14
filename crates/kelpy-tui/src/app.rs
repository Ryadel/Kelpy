//! The terminal UI's state and what it does with keys and with what the runtime sends: pure, so that it is tested
//! without a terminal or a runtime. What needs the runtime goes out as an [`Effect`]; its result comes back as an
//! [`Update`].

use std::collections::{HashMap, HashSet};

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use kelpy_core::agent::{Access, Approval};
use serde_json::json;

use crate::Banner;
use crate::history::{self, Recall};
use crate::model::{
    Action, ActionState, AlwaysApproved, ChatEvent, Connection, ContextUse, Conversation, Message,
    Minion, MinionAccess, MinionPairing, ProviderInfo, ProviderState, QueuedMessage, Role,
    RuntimeEvent, Session, Status, provider_state,
};
use crate::setup::{self, Call, Lack, Reply, Setup};
use crate::ui::WIDE;

/// What the terminal UI asks of the runtime.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    LoadProvider,
    /// Reads whether the next message is suggested.
    LoadSuggestions,
    /// Turns suggesting the next message on or off, for every interface.
    SetSuggestions(bool),
    LoadConnections,
    /// Reads whether Minion mode is on, and how to connect.
    LoadMinion,
    /// Turns Minion mode on or off, for every interface.
    SetMinion(bool),
    /// Gives the minion's access `id` a new token: its clients are dropped.
    RenewMinionAccess(String),
    /// Removes the minion's access `id`: its clients are dropped.
    RemoveMinionAccess(String),
    /// Whether each new client of the minion's access `id` is asked about.
    SetMinionAccessConfirm {
        id: String,
        confirm: bool,
    },
    /// Whether each new client of the minion is asked about, whatever its access.
    SetMinionConfirm(bool),
    /// Whether each new client of the minion gets Full trust as it comes in.
    SetMinionTrustNew(bool),
    /// Makes a new pairing code, in place of the one before: a client exchanges it once for a temporary access.
    NewMinionPairing,
    /// Voids the pairing code waiting.
    CancelMinionPairing,
    /// Gives the minion's client of the open connection `connection` Full trust, or takes it back: while it has it,
    /// its calls run without asking, the floor included.
    SetMinionTrust {
        connection: u64,
        trusted: bool,
    },
    /// Drops the minion's client `id`: its call under way stops, and it cannot connect again until Minion mode
    /// starts again or its access's token is renewed.
    DisconnectClient(u64),
    /// Changes what Minion mode's new clients start with.
    SetMinionModes {
        access: Access,
        approval: Approval,
    },
    /// Reads the actions of the minion's clients' conversations `sessions`, for the console's activity; `read`
    /// numbers the read (only the last one begun is taken).
    LoadActivity {
        read: u64,
        sessions: Vec<i64>,
    },
    DecideConnection {
        id: u64,
        allow: bool,
    },
    /// Reads the conversations, as listed at the [`App::listing`] given.
    LoadSessions(u64),
    /// Reads a conversation, and follows its answer if one is being written. `read` numbers the read (only the
    /// last one begun is taken); `since` is the [`App::changes`] when it began: what changed after wins over what
    /// it reads.
    Open {
        id: i64,
        read: u64,
        since: u64,
    },
    /// Follows the answer being written in a conversation, unless it is followed already.
    Follow(i64),
    /// Sends a message; without a conversation, creates one with these modes first.
    Send {
        session: Option<i64>,
        content: String,
        modes: serde_json::Value,
    },
    Decide {
        session: i64,
        action: i64,
        approve: bool,
        /// With an approval: the action's kind of risk is approved for every later command of the conversation.
        always: bool,
    },
    Cancel(i64),
    /// Opens a link in this computer's browser.
    OpenLink(String),
    Change {
        session: i64,
        change: serde_json::Value,
    },
    /// A request of the setup window `setup`, for its step `ticket`.
    Setup {
        setup: u64,
        ticket: u64,
        call: Call,
    },
    /// Ends the terminal UI.
    Exit(Exit),
}

/// Why the terminal UI ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The user quit.
    Quit,
    /// Kelpy is stopping.
    Stopped,
}

/// What comes back from the runtime.
#[derive(Debug, Clone)]
pub enum Update {
    Provider(ProviderInfo),
    /// The runtime's answer to a request of the setup window `setup`, for its step `ticket`.
    Setup {
        setup: u64,
        ticket: u64,
        reply: Reply,
    },
    /// Whether the next message is suggested after each answer.
    Suggestions(bool),
    /// The remote connections waiting for a decision.
    Connections(Vec<Connection>),
    /// Minion mode, if on.
    Minion(Option<Minion>),
    /// What Minion mode's new clients start with.
    MinionModes {
        access: Access,
        approval: Approval,
    },
    /// The remote connections allowed and open: the minion's clients among them.
    Clients(Vec<Connection>),
    /// The actions of the minion's clients' conversations, for the read `read`.
    Activity {
        read: u64,
        actions: Vec<Action>,
    },
    /// The conversations with an action waiting for approval, as listed.
    Waiting(Vec<i64>),
    Sessions {
        listing: u64,
        sessions: Vec<Session>,
    },
    Conversation {
        id: i64,
        read: u64,
        since: u64,
        conversation: Conversation,
    },
    /// A conversation this interface created for its first message.
    Created(Session),
    /// Kelpy refused a message, `problem` saying why: no answer is being written for it.
    NotSent {
        session: i64,
        content: String,
        problem: String,
    },
    Session(Session),
    Chat {
        session: i64,
        event: ChatEvent,
    },
    Runtime(RuntimeEvent),
    Failed(String),
}

/// Where the keys go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// The list of the conversations, opened over the screen.
    Conversations,
    Message,
}

/// Where the console's keys go: the clients, what new clients start with, or the accesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleFocus {
    Clients,
    NewClients,
    Accesses,
}

/// The most calls the console keeps in its activity, besides those waiting for approval, kept whatever their age.
const ACTIVITY: usize = 200;

pub struct App {
    pub banner: Banner,
    pub provider: ProviderState,
    /// What the runtime said of the provider last, for the setup window.
    provider_info: Option<ProviderInfo>,
    /// What the provider lacked when last read: the setup opens by itself when that changes to something lacking.
    lacked: Option<Lack>,
    /// The setup window, open: Ctrl+P opens it and closes it.
    pub setup: Option<Setup>,
    /// Raised by each setup window opened: answers for one closed are dropped.
    setups: u64,
    /// Remote connections waiting for a decision: Ctrl+Y and Ctrl+N decide the first.
    pub connections: Vec<Connection>,
    pub sessions: Vec<Session>,
    /// The open conversation; none is a new one, created with its first message.
    pub selected: Option<i64>,
    /// The highlighted line of the list of conversations: 0 is *New conversation*, then the conversations.
    pub cursor: usize,
    pub messages: Vec<Message>,
    /// Whether the open conversation's messages are being read: until then, none shows.
    pub loading: bool,
    /// What the open conversation's latest answer took of the model's context window, once known.
    pub context: Option<ContextUse>,
    /// Conversations with an answer being written.
    pub answering: HashSet<i64>,
    /// The messages waiting for the answer of each conversation, oldest first: Enter adds one while it is written.
    pub queued: HashMap<i64, Vec<QueuedMessage>>,
    /// The messages that showed in Kelpy's lists of those waiting: Kelpy numbers them in order, and the reply to
    /// sending one comes after its own list, so a reply about one listed is older than the lists.
    listed: HashSet<u64>,
    /// Messages given back unsent in a conversation not open: they go in the box when it opens.
    given_back: HashMap<i64, Vec<String>>,
    /// Conversations this interface created for a message, among `answering` only on its word until Kelpy says
    /// whether an answer began: a refusal of that message takes back this mark, and no other.
    presumed: HashSet<i64>,
    /// The modes of a new conversation, until its first message.
    pub draft: Modes,
    pub input: String,
    /// Where Up and Down are in the open conversation's messages sent.
    recall: Recall,
    pub focus: Focus,
    pub notice: Option<String>,
    /// Whether Kelpy suggests the next message after each answer: F5 turns it on or off, for every interface.
    pub suggestions: bool,
    /// The latest suggestion of each conversation: the answer it follows and its text. Shown while that answer is the
    /// conversation's last message and the box is empty; typing over it drops it. One per conversation, so that a
    /// suggestion for another conversation never replaces the open one's.
    suggestions_by: HashMap<i64, (i64, String)>,
    /// How many lines the conversation is scrolled up from its end.
    pub scroll: usize,
    /// Quitting asks first: it stops Kelpy while an answer is being written.
    pub confirming_quit: bool,
    /// Whether quitting stops Kelpy: this interface started it.
    pub stops_runtime: bool,
    /// Whether the terminal is wide enough for the side panel beside the conversation.
    pub wide: bool,
    /// The side panel hidden with Ctrl+B, where it fits.
    pub panel_hidden: bool,
    /// The side panel opened with Ctrl+B over the conversation, where it does not fit.
    pub overlay: bool,
    /// Drawn inline, in the terminal's own history, with only a footer: no side panel.
    pub inline: bool,
    /// Whether Ctrl+O opens the Web UI in this computer's browser: not over SSH, where it would open on the server.
    pub opens_links: bool,
    /// Whether the conversations were read once: the start banner lists them.
    pub loaded: bool,
    /// Raised by each conversation added or deleted: a list read before is out of date, and read again.
    listing: u64,
    /// Raised by each change to the open conversation that its answer's stream or Kelpy's events bring.
    changes: u64,
    /// Raised by each read of a conversation begun: only the answer to the last one is taken, so a read from an
    /// earlier opening of the same conversation (A, then B, then A again) cannot replace a newer one.
    reads: u64,
    /// For each message of the open conversation, the change that last set it.
    touched: HashMap<i64, u64>,
    /// The change that last set whether an answer is written in the open conversation.
    running_set: u64,
    /// The change that last set the messages waiting in the open conversation.
    queue_set: u64,
    /// The list of what the open conversation always approves, opened over the screen with F6: its highlighted
    /// line while open.
    pub always_list: Option<usize>,
    /// Minion mode, if on.
    pub minion: Option<Minion>,
    /// The conversations with an action waiting for approval: the key line points to one not open.
    pub waiting_approval: Vec<i64>,
    /// Whether Minion mode was read once: until then, the setup does not open by itself.
    minion_read: bool,
    /// The setup would have opened by itself before Minion mode was read: it opens once read, if Minion mode is off.
    setup_deferred: bool,
    /// Minion mode's window, opened over the screen with F7 while it is off: Enter turns it on.
    pub minion_window: bool,
    /// Kelpy's own conversations shown while Minion mode is on, in place of its console: F7 goes from one to the
    /// other.
    pub console_hidden: bool,
    /// What new clients start with, as last read: shown, and changed, while Minion mode is off too.
    pub minion_modes: (Access, Approval),
    /// The minion's clients connected now.
    pub clients: Vec<Connection>,
    /// The calls of the minion's clients, newest first.
    pub activity: Vec<Action>,
    /// Raised by each read of the activity begun: only the last one is taken.
    activity_reads: u64,
    pub console_focus: ConsoleFocus,
    /// The client highlighted in the console.
    pub client_cursor: usize,
    /// The access highlighted in the console.
    pub access_cursor: usize,
    /// A new token for an access, or its removal, asked once: the same key again does it, any other forgets it.
    pub armed: Option<Effect>,
    /// In a narrow console, how to connect shows in place of the activity.
    pub connection_details: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Modes {
    pub explanations: bool,
    pub access: Access,
    pub approval: Approval,
}

impl Default for Modes {
    fn default() -> Self {
        Self {
            explanations: false,
            access: Access::ReadOnly,
            approval: Approval::Ask,
        }
    }
}

impl App {
    pub fn new(banner: Banner, stops_runtime: bool) -> Self {
        Self {
            banner,
            provider: ProviderState::default(),
            provider_info: None,
            lacked: None,
            setup: None,
            setups: 0,
            connections: Vec::new(),
            sessions: Vec::new(),
            selected: None,
            cursor: 0,
            messages: Vec::new(),
            loading: false,
            context: None,
            answering: HashSet::new(),
            queued: HashMap::new(),
            listed: HashSet::new(),
            given_back: HashMap::new(),
            presumed: HashSet::new(),
            draft: Modes::default(),
            input: String::new(),
            recall: Recall::default(),
            focus: Focus::Message,
            notice: None,
            suggestions: false,
            suggestions_by: HashMap::new(),
            scroll: 0,
            confirming_quit: false,
            stops_runtime,
            wide: true,
            panel_hidden: false,
            overlay: false,
            inline: false,
            opens_links: false,
            loaded: false,
            listing: 0,
            changes: 0,
            reads: 0,
            touched: HashMap::new(),
            running_set: 0,
            queue_set: 0,
            always_list: None,
            minion: None,
            waiting_approval: Vec::new(),
            minion_read: false,
            setup_deferred: false,
            minion_window: false,
            console_hidden: false,
            minion_modes: (Access::ReadOnly, Approval::Ask),
            clients: Vec::new(),
            activity: Vec::new(),
            activity_reads: 0,
            console_focus: ConsoleFocus::Clients,
            client_cursor: 0,
            access_cursor: 0,
            armed: None,
            connection_details: false,
        }
    }

    /// What starts the terminal UI.
    pub fn start(&self) -> Vec<Effect> {
        vec![
            Effect::LoadProvider,
            Effect::LoadSessions(self.listing),
            Effect::LoadConnections,
            Effect::LoadSuggestions,
            Effect::LoadMinion,
        ]
    }

    /// The suggested next message, while it shows: in the empty box of its conversation, after its answer.
    pub fn suggested(&self) -> Option<&str> {
        let (after, text) = self.suggestions_by.get(&self.selected?)?;
        let current = self.input.is_empty()
            && !self.running()
            && self.messages.last().is_some_and(|last| last.id == *after);
        current.then_some(text.as_str())
    }

    /// Typing over the open conversation's suggestion drops it.
    fn drop_suggestion(&mut self) {
        if let Some(id) = self.selected {
            self.suggestions_by.remove(&id);
        }
    }

    /// Reads conversation `id` from now on.
    fn read(&mut self, id: i64) -> Effect {
        self.reads += 1;
        self.loading = true;
        Effect::Open {
            id,
            read: self.reads,
            since: self.changes,
        }
    }

    /// Makes `id` the open conversation, nothing of it changed yet.
    fn open(&mut self, id: Option<i64>) {
        self.selected = id;
        for content in id
            .and_then(|id| self.given_back.remove(&id))
            .unwrap_or_default()
        {
            self.give_back(&content);
        }
        self.always_list = None;
        self.messages.clear();
        self.loading = false;
        self.recall.reset();
        self.context = None;
        self.touched.clear();
        self.running_set = 0;
        self.queue_set = 0;
    }

    /// Puts a message not sent back in the box, after what is written there.
    fn give_back(&mut self, content: &str) {
        if !self.input.trim().is_empty() {
            self.input.push_str("\n\n");
        }
        self.input.push_str(content);
    }

    /// Records what Kelpy says: whether an answer is being written in conversation `id`.
    fn set_answering(&mut self, id: i64, answering: bool) {
        self.presumed.remove(&id);
        if answering {
            self.answering.insert(id);
        } else {
            self.answering.remove(&id);
        }
    }

    /// Counts a change to the open conversation, and returns it.
    fn change(&mut self) -> u64 {
        self.changes += 1;
        self.changes
    }

    /// The open conversation's modes, or those of the new one.
    pub fn modes(&self) -> Modes {
        self.selected
            .and_then(|id| self.session(id))
            .map_or(self.draft, |session| Modes {
                explanations: session.explanations,
                access: session.access,
                approval: session.approval,
            })
    }

    pub fn session(&self, id: i64) -> Option<&Session> {
        self.sessions.iter().find(|session| session.id == id)
    }

    /// Whether the start screen shows: no conversation open yet.
    pub fn starting(&self) -> bool {
        self.selected.is_none() && self.messages.is_empty()
    }

    /// The terminal is now `columns` wide: the side panel goes beside the conversation or over it.
    pub fn resize(&mut self, columns: u16) {
        self.wide = columns >= WIDE;
        if self.wide {
            self.overlay = false;
        }
    }

    /// A conversation other than the open one with an action waiting for approval, listed.
    pub fn waiting_elsewhere(&self) -> Option<&Session> {
        self.waiting_approval
            .iter()
            .filter(|&&id| Some(id) != self.selected)
            .find_map(|&id| self.session(id))
    }

    /// Whether an answer is being written in the open conversation.
    pub fn running(&self) -> bool {
        self.selected.is_some_and(|id| self.answering.contains(&id))
    }

    /// The first action of the open conversation that waits for a decision.
    pub fn waiting(&self) -> Option<&Action> {
        self.messages
            .iter()
            .flat_map(|message| &message.actions)
            .find(|action| action.state == ActionState::Waiting)
    }

    /// The kinds of risk the open conversation approves for every command ("Always approve"), oldest first.
    pub fn always_approved(&self) -> &[AlwaysApproved] {
        self.selected
            .and_then(|id| self.session(id))
            .map_or(&[], |session| &session.always_approved)
    }

    /// Whether `action` can be approved with "Always approve": it waits only because of a command's kind of risk,
    /// which the conversation would then run without asking. That happens in Auto with System access Full only.
    pub fn offers_always(&self, action: &Action) -> bool {
        let modes = self.modes();
        action.state == ActionState::Waiting
            && action.risk_kind.is_some()
            && modes.access == Access::Full
            && modes.approval == Approval::Auto
    }

    /// Whether the action waiting first can be approved with "Always approve", now: a connection waiting is
    /// decided first.
    pub fn waiting_offers_always(&self) -> bool {
        self.connections.is_empty()
            && self
                .waiting()
                .is_some_and(|action| self.offers_always(action))
    }

    /// Whether Minion mode's console shows, in place of the conversations.
    pub fn console(&self) -> bool {
        self.minion.is_some() && !self.console_hidden
    }

    /// What new clients start with: as Minion mode says while on, else as last read.
    pub fn starting_modes(&self) -> (Access, Approval) {
        self.minion
            .as_ref()
            .map_or(self.minion_modes, |minion| (minion.access, minion.approval))
    }

    /// The conversation of the minion's client `client`, once it has called: by its id, however it is renamed.
    pub fn client_session(&self, client: &Connection) -> Option<&Session> {
        self.session(client.session_id?)
    }

    /// The client a minion's conversation is of, as `claude-code/2.1 at 192.0.2.7`.
    pub fn client_of(&self, session: i64) -> Option<&str> {
        self.session(session)?.minion.as_deref()
    }

    /// The first call of the minion's clients that waits for approval.
    pub fn console_waiting(&self) -> Option<&Action> {
        self.activity
            .iter()
            .rev()
            .find(|action| action.state == ActionState::Waiting)
    }

    /// Reads the activity again, while Minion mode is on.
    fn load_activity(&mut self) -> Vec<Effect> {
        if self.minion.is_none() {
            return Vec::new();
        }
        let sessions = self
            .sessions
            .iter()
            .filter(|session| session.minion.is_some())
            .map(|session| session.id)
            .collect();
        self.activity_reads += 1;
        vec![Effect::LoadActivity {
            read: self.activity_reads,
            sessions,
        }]
    }

    /// Whether `session` is a minion's client's conversation, while Minion mode is on.
    fn minion_session(&self, session: i64) -> bool {
        self.minion.is_some() && self.client_of(session).is_some()
    }

    pub fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        if key.kind == KeyEventKind::Release {
            return Vec::new();
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        // The terminal may pass its copy shortcut through to us.
        if control && matches!(key.code, KeyCode::Char('c' | 'C')) {
            return Vec::new();
        }
        if self.confirming_quit {
            self.confirming_quit = false;
            return match key.code {
                KeyCode::Char('y' | 'Y') => vec![Effect::Exit(Exit::Quit)],
                _ => Vec::new(),
            };
        }
        self.notice = None;
        if control && matches!(key.code, KeyCode::Char('q' | 'Q')) {
            if self.stops_runtime && !self.answering.is_empty() {
                self.confirming_quit = true;
                return Vec::new();
            }
            return vec![Effect::Exit(Exit::Quit)];
        }
        if self.setup.is_some() {
            return self.setup_key(key);
        }
        if self.always_list.is_some() {
            return self.always_key(key);
        }
        if self.minion_window {
            return self.minion_key(key);
        }
        if self.console() {
            return self.console_key(key);
        }
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Char('p') if control => self.open_setup(),
            KeyCode::Char('y') if control => self.decide(true),
            KeyCode::Char('n') if control => self.decide(false),
            // Never typed in the message: Alt+Y is only ever "Always approve".
            KeyCode::Char('y' | 'Y') if alt && !control => self.always_approve(),
            KeyCode::F(6) => {
                if !self.always_approved().is_empty() {
                    self.always_list = Some(0);
                    self.focus = Focus::Message;
                    self.overlay = false;
                }
                Vec::new()
            }
            KeyCode::Char('o') if control && self.opens_links => {
                vec![Effect::OpenLink(self.banner.web_ui.clone())]
            }
            KeyCode::Char('r') if control => {
                self.focus = Focus::Conversations;
                self.overlay = false;
                Vec::new()
            }
            KeyCode::Char('b') if control => {
                if self.inline {
                    // No panel: its state is in the status line.
                } else if self.wide {
                    self.panel_hidden = !self.panel_hidden;
                } else {
                    self.overlay = !self.overlay;
                }
                Vec::new()
            }
            KeyCode::Esc if self.overlay => {
                self.overlay = false;
                Vec::new()
            }
            KeyCode::F(2) => self.change_modes(|modes| {
                modes.access = match modes.access {
                    Access::None => Access::ReadOnly,
                    Access::ReadOnly => Access::Full,
                    Access::Full => Access::None,
                }
            }),
            KeyCode::BackTab | KeyCode::F(3) => self.change_modes(|modes| {
                modes.approval = match modes.approval {
                    Approval::Ask => Approval::Plan,
                    Approval::Plan => Approval::Auto,
                    Approval::Auto => Approval::Ask,
                }
            }),
            KeyCode::F(4) => self.change_modes(|modes| modes.explanations = !modes.explanations),
            KeyCode::F(5) => vec![Effect::SetSuggestions(!self.suggestions)],
            // On, back to its console; off, its window.
            KeyCode::F(7) => {
                if self.minion.is_some() {
                    self.console_hidden = false;
                } else {
                    self.minion_window = true;
                }
                self.focus = Focus::Message;
                self.overlay = false;
                Vec::new()
            }
            KeyCode::PageUp => {
                self.scroll += 10;
                Vec::new()
            }
            KeyCode::PageDown => {
                self.scroll = self.scroll.saturating_sub(10);
                Vec::new()
            }
            _ => match self.focus {
                Focus::Conversations => self.list_key(key.code),
                Focus::Message => self.message_key(key),
            },
        }
    }

    /// The keys while the setup window is open: a connection waiting is still decided, Ctrl+O opens the address the
    /// setup shows, Ctrl+P closes it; the others are the setup's.
    fn setup_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('y') if control && !self.connections.is_empty() => self.decide(true),
            KeyCode::Char('n') if control && !self.connections.is_empty() => self.decide(false),
            KeyCode::Char('p') if control => self.setup_calls(vec![Call::Close]),
            KeyCode::Char('o') if control => {
                let link = self.setup.as_ref().and_then(Setup::link);
                match link.filter(|_| self.opens_links) {
                    Some(link) => vec![Effect::OpenLink(link.to_owned())],
                    None => Vec::new(),
                }
            }
            _ => {
                let calls = self.setup.as_mut().map(|open| open.key(key));
                self.setup_calls(calls.unwrap_or_default())
            }
        }
    }

    /// The keys while the list of what the conversation always approves is open: Enter revokes the line
    /// highlighted, which asks Kelpy; the list follows the conversation as Kelpy sends it back.
    fn always_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let count = self.always_approved().len();
        let Some(cursor) = self.always_list.filter(|_| count > 0) else {
            self.always_list = None;
            return Vec::new();
        };
        let cursor = cursor.min(count - 1);
        match key.code {
            KeyCode::Up => self.always_list = Some(cursor.saturating_sub(1)),
            KeyCode::Down => self.always_list = Some((cursor + 1).min(count - 1)),
            KeyCode::Esc | KeyCode::F(6) => self.always_list = None,
            KeyCode::Enter => {
                if let Some(session) = self.selected {
                    let risk = self.always_approved()[cursor].risk.clone();
                    return vec![Effect::Change {
                        session,
                        change: json!({ "revoke_always": risk }),
                    }];
                }
            }
            _ => self.always_list = Some(cursor),
        }
        Vec::new()
    }

    /// The keys while Minion mode's window is open: Enter turns it on or off, `a` and `p` change what new clients
    /// start with, Esc or F7 closes the window; a client asking to connect is still allowed or refused.
    fn minion_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('y') if control => self.decide(true),
            KeyCode::Char('n') if control => self.decide(false),
            KeyCode::Enter => vec![Effect::SetMinion(self.minion.is_none())],
            KeyCode::Char('a') if !control => self.set_starting(other_access, |approval| approval),
            KeyCode::Char('p') if !control => self.set_starting(|access| access, other_approval),
            KeyCode::Esc | KeyCode::F(7) => {
                self.minion_window = false;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// The keys of Minion mode's console: Tab goes from the clients to what new clients start with, then to the
    /// accesses (Shift+Tab back); Up and Down choose a client, or an access; `a` and `p` change the System access and
    /// Approval mode of the client chosen (its conversation) or of new clients; `d` disconnects the client chosen;
    /// `u` gives the client chosen Full trust, pressed twice as its calls then run without asking, and takes it back
    /// in one press; `n` gives the access chosen a new token, `x` removes it, each pressed twice as its clients are
    /// dropped; `f` turns its asking about each new client on or off, and, from what new clients start with, the
    /// minion's; from the accesses, `o` makes a new pairing code and `O` voids the one waiting; `t` turns Minion mode
    /// off, `c` how to connect in a narrow console, F7 Kelpy's own conversations; Ctrl+Y and Ctrl+N decide a client
    /// asking, then a call waiting.
    fn console_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let accesses = self.console_focus == ConsoleFocus::Accesses;
        let armed = self.armed.take();
        match key.code {
            KeyCode::Char('y') if control => self.decide(true),
            KeyCode::Char('n') if control => self.decide(false),
            KeyCode::Tab => {
                self.console_focus = match self.console_focus {
                    ConsoleFocus::Clients => ConsoleFocus::NewClients,
                    ConsoleFocus::NewClients => ConsoleFocus::Accesses,
                    ConsoleFocus::Accesses => ConsoleFocus::Clients,
                };
                Vec::new()
            }
            KeyCode::BackTab => {
                self.console_focus = match self.console_focus {
                    ConsoleFocus::Clients => ConsoleFocus::Accesses,
                    ConsoleFocus::NewClients => ConsoleFocus::Clients,
                    ConsoleFocus::Accesses => ConsoleFocus::NewClients,
                };
                Vec::new()
            }
            KeyCode::Up if accesses => {
                self.access_cursor = self.access_cursor.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Down if accesses => {
                self.access_cursor =
                    (self.access_cursor + 1).min(self.access_count().saturating_sub(1));
                Vec::new()
            }
            KeyCode::Up => {
                self.client_cursor = self.client_cursor.saturating_sub(1);
                Vec::new()
            }
            KeyCode::Down => {
                self.client_cursor =
                    (self.client_cursor + 1).min(self.clients.len().saturating_sub(1));
                Vec::new()
            }
            KeyCode::Char('a') if !control => self.console_modes(other_access, |approval| approval),
            KeyCode::Char('p') if !control => self.console_modes(|access| access, other_approval),
            KeyCode::Char('n') if !control && accesses => {
                let renew = self
                    .chosen_access()
                    .map(|access| Effect::RenewMinionAccess(access.id.clone()));
                self.twice(renew, armed)
            }
            KeyCode::Char('x') if !control && accesses => {
                let remove = self
                    .chosen_access()
                    .map(|access| Effect::RemoveMinionAccess(access.id.clone()));
                self.twice(remove, armed)
            }
            KeyCode::Char('f') if !control && accesses => self
                .chosen_access()
                .map(|access| Effect::SetMinionAccessConfirm {
                    id: access.id.clone(),
                    confirm: !access.confirm,
                })
                .into_iter()
                .collect(),
            KeyCode::Char('o') if !control && accesses => vec![Effect::NewMinionPairing],
            KeyCode::Char('O') if !control && accesses && self.pairing().is_some() => {
                vec![Effect::CancelMinionPairing]
            }
            KeyCode::Char('f') if !control && self.console_focus == ConsoleFocus::NewClients => {
                self.minion
                    .as_ref()
                    .map(|minion| Effect::SetMinionConfirm(!minion.confirm))
                    .into_iter()
                    .collect()
            }
            KeyCode::Char('u') if !control && self.console_focus == ConsoleFocus::NewClients => {
                let Some(minion) = self.minion.as_ref() else {
                    return Vec::new();
                };
                let trust = Effect::SetMinionTrustNew(!minion.trust_new);
                // Taken back at once; given only at the second press, as every new client's calls then run without
                // asking.
                if minion.trust_new {
                    vec![trust]
                } else {
                    self.twice(Some(trust), armed)
                }
            }
            KeyCode::Char('t') if !control => vec![Effect::SetMinion(false)],
            KeyCode::Char('d') if !control && self.console_focus == ConsoleFocus::Clients => self
                .clients
                .get(self.client_cursor)
                .map(|client| Effect::DisconnectClient(client.id))
                .into_iter()
                .collect(),
            KeyCode::Char('u') if !control && self.console_focus == ConsoleFocus::Clients => {
                let Some(client) = self.chosen_client() else {
                    return Vec::new();
                };
                let trust = Effect::SetMinionTrust {
                    connection: client.id,
                    trusted: !client.trusted,
                };
                // Taken back at once; given only at the second press, as every call then runs without asking.
                if client.trusted {
                    vec![trust]
                } else {
                    self.twice(Some(trust), armed)
                }
            }
            KeyCode::Char('c') if !control => {
                self.connection_details = !self.connection_details;
                Vec::new()
            }
            KeyCode::F(7) => {
                self.console_hidden = true;
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// Changes the System access and Approval mode of the client chosen, in its conversation, or of new clients.
    fn console_modes(
        &mut self,
        access: impl FnOnce(Access) -> Access,
        approval: impl FnOnce(Approval) -> Approval,
    ) -> Vec<Effect> {
        match self.console_focus {
            ConsoleFocus::NewClients => return self.set_starting(access, approval),
            ConsoleFocus::Accesses => return Vec::new(),
            ConsoleFocus::Clients => {}
        }
        let Some(session) = self
            .clients
            .get(self.client_cursor)
            .and_then(|client| self.client_session(client))
        else {
            // Its conversation is made at its first call.
            return Vec::new();
        };
        vec![Effect::Change {
            session: session.id,
            change: json!({
                "access": access(session.access),
                "approval": approval(session.approval),
            }),
        }]
    }

    /// `effect` the second time in a row, as `armed` the first time left it; the first time, only remembered.
    fn twice(&mut self, effect: Option<Effect>, armed: Option<Effect>) -> Vec<Effect> {
        let Some(effect) = effect else {
            return Vec::new();
        };
        if armed.as_ref() == Some(&effect) {
            return vec![effect];
        }
        self.armed = Some(effect);
        Vec::new()
    }

    /// The minion's accesses, as last read.
    fn access_count(&self) -> usize {
        self.minion
            .as_ref()
            .map_or(0, |minion| minion.accesses.len())
    }

    /// The access highlighted in the console, if Minion mode is on with one.
    pub fn chosen_access(&self) -> Option<&MinionAccess> {
        self.minion.as_ref()?.accesses.get(self.access_cursor)
    }

    /// The pairing code waiting, while it can still be exchanged.
    pub fn pairing(&self) -> Option<&MinionPairing> {
        self.minion
            .as_ref()?
            .pairing
            .as_ref()
            .filter(|pairing| pairing.expires_at > kelpy_common::unix_now())
    }

    /// The client highlighted in the console, if one is connected.
    pub fn chosen_client(&self) -> Option<&Connection> {
        self.clients.get(self.client_cursor)
    }

    /// Changes what new clients start with.
    fn set_starting(
        &self,
        access: impl FnOnce(Access) -> Access,
        approval: impl FnOnce(Approval) -> Approval,
    ) -> Vec<Effect> {
        let (current_access, current_approval) = self.starting_modes();
        vec![Effect::SetMinionModes {
            access: access(current_access),
            approval: approval(current_approval),
        }]
    }

    /// Closes the list of what the conversation always approves once it has nothing left, and keeps its
    /// highlighted line within it.
    fn fit_always_list(&mut self) {
        let count = self.always_approved().len();
        self.always_list = match self.always_list {
            Some(_) if count == 0 => None,
            Some(cursor) => Some(cursor.min(count - 1)),
            None => None,
        };
    }

    /// Opens the setup window from its first question, reading the choices first if they were not read yet.
    fn open_setup(&mut self) -> Vec<Effect> {
        let loading = self.provider_info.is_none();
        let mut effects = self.show_setup(Setup::new(self.provider_info.clone()), Vec::new());
        if loading {
            effects.push(Effect::LoadProvider);
        }
        effects
    }

    fn show_setup(&mut self, setup: Setup, calls: Vec<Call>) -> Vec<Effect> {
        self.setups += 1;
        self.setup = Some(setup);
        self.focus = Focus::Message;
        self.overlay = false;
        self.setup_calls(calls)
    }

    /// The setup's requests, for the runtime; closing the window closes it here, and stops what it followed.
    fn setup_calls(&mut self, calls: Vec<Call>) -> Vec<Effect> {
        let Some(open) = &self.setup else {
            return Vec::new();
        };
        let (setup, ticket) = (self.setups, open.ticket);
        let mut effects = Vec::new();
        for call in calls {
            let call = if call == Call::Close {
                self.setup = None;
                Call::Stop
            } else {
                call
            };
            effects.push(Effect::Setup {
                setup,
                ticket,
                call,
            });
        }
        effects
    }

    /// The runtime's view of the provider: the setup opens by itself when the provider newly lacks something.
    fn provider_read(&mut self, info: ProviderInfo) -> Vec<Effect> {
        self.provider = provider_state(&info);
        let lack = setup::lack(&info);
        let mut effects = Vec::new();
        if let Some(open) = &mut self.setup {
            open.loaded(info.clone());
        } else if let Some(missing) = lack.filter(|_| lack != self.lacked) {
            if !self.minion_read {
                // A minion needs no AI: whether Minion mode is on is known first.
                self.setup_deferred = true;
            } else if self.minion.is_none() {
                let (opened, calls) = Setup::lacking(info.clone(), missing);
                effects = self.show_setup(opened, calls);
            }
        }
        self.lacked = lack;
        self.provider_info = Some(info);
        effects
    }

    /// Text pasted in the terminal goes to the message, or to the setup window's field while it is open.
    pub fn paste(&mut self, text: &str) {
        if let Some(open) = &mut self.setup {
            open.paste(text);
            return;
        }
        self.focus = Focus::Message;
        self.drop_suggestion();
        self.input.push_str(&text.replace("\r\n", "\n"));
    }

    fn list_key(&mut self, code: KeyCode) -> Vec<Effect> {
        match code {
            KeyCode::Up => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Down => self.cursor = (self.cursor + 1).min(self.sessions.len()),
            KeyCode::Enter => {
                self.focus = Focus::Message;
                return self.select(
                    self.cursor
                        .checked_sub(1)
                        .map(|index| self.sessions[index].id),
                );
            }
            KeyCode::Char('n') => {
                self.cursor = 0;
                self.focus = Focus::Message;
                return self.select(None);
            }
            KeyCode::Esc => self.focus = Focus::Message,
            _ => {}
        }
        Vec::new()
    }

    fn message_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if !matches!(key.code, KeyCode::Up | KeyCode::Down) {
            self.recall.reset();
        }
        match key.code {
            // The messages sent in this conversation, as a shell's history.
            KeyCode::Up => {
                let sent = history::sent(&self.messages);
                if let Some(text) = self.recall.back(&sent, &self.input) {
                    self.input = text;
                }
            }
            KeyCode::Down => {
                let sent = history::sent(&self.messages);
                if let Some(text) = self.recall.forward(&sent) {
                    self.input = text;
                }
            }
            KeyCode::Char('u') if control => self.input.clear(),
            // On the start screen, a number opens that recent conversation.
            KeyCode::Char(digit @ '1'..='3')
                if self.starting()
                    && self.input.is_empty()
                    && self.sessions.len() >= digit as usize - '0' as usize =>
            {
                let index = digit as usize - '1' as usize;
                self.cursor = index + 1;
                return self.select(Some(self.sessions[index].id));
            }
            KeyCode::Tab if self.suggested().is_some() => {
                if let Some((_, text)) =
                    self.selected.and_then(|id| self.suggestions_by.remove(&id))
                {
                    self.input = text;
                }
            }
            KeyCode::Char(char) if !control => {
                self.drop_suggestion();
                self.input.push(char);
            }
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::SHIFT | KeyModifiers::ALT) =>
            {
                self.input.push('\n');
            }
            KeyCode::Backspace => {
                self.input.pop();
            }
            // Kelpy would refuse it: say why now, the message kept, rather than open a conversation for nothing.
            KeyCode::Enter if !self.input.trim().is_empty() && self.provider.problem.is_some() => {
                self.notice = self.provider.refusal();
            }
            KeyCode::Enter if !self.input.trim().is_empty() => {
                let content = std::mem::take(&mut self.input);
                self.scroll = 0;
                let modes = self.draft;
                return vec![Effect::Send {
                    session: self.selected,
                    content,
                    modes: json!({
                        "explanations": modes.explanations,
                        "access": modes.access,
                        "approval": modes.approval,
                    }),
                }];
            }
            KeyCode::Esc => {
                if let Some(id) = self.selected.filter(|_| self.running()) {
                    return vec![Effect::Cancel(id)];
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn select(&mut self, id: Option<i64>) -> Vec<Effect> {
        if id == self.selected && id.is_some() {
            return Vec::new();
        }
        self.open(id);
        self.scroll = 0;
        id.map(|id| self.read(id)).into_iter().collect()
    }

    fn decide(&mut self, approve: bool) -> Vec<Effect> {
        // A connection waiting is decided first: whoever connects is waiting at their terminal.
        if let Some(connection) = self.connections.first() {
            return vec![Effect::DecideConnection {
                id: connection.id,
                allow: approve,
            }];
        }
        if self.console() {
            return self
                .console_waiting()
                .map(|action| Effect::Decide {
                    session: action.session_id,
                    action: action.id,
                    approve,
                    always: false,
                })
                .into_iter()
                .collect();
        }
        match (self.selected, self.waiting()) {
            (Some(session), Some(action)) => vec![Effect::Decide {
                session,
                action: action.id,
                approve,
                always: false,
            }],
            _ => Vec::new(),
        }
    }

    /// Approves the action waiting first and its kind of risk for every later command of the conversation, where
    /// "Always approve" is offered; nothing otherwise.
    fn always_approve(&mut self) -> Vec<Effect> {
        if !self.waiting_offers_always() {
            return Vec::new();
        }
        match (self.selected, self.waiting()) {
            (Some(session), Some(action)) => vec![Effect::Decide {
                session,
                action: action.id,
                approve: true,
                always: true,
            }],
            _ => Vec::new(),
        }
    }

    fn change_modes(&mut self, change: impl FnOnce(&mut Modes)) -> Vec<Effect> {
        let mut modes = self.modes();
        change(&mut modes);
        match self.selected {
            None => {
                self.draft = modes;
                Vec::new()
            }
            Some(session) => vec![Effect::Change {
                session,
                change: json!({
                    "explanations": modes.explanations,
                    "access": modes.access,
                    "approval": modes.approval,
                }),
            }],
        }
    }

    pub fn apply(&mut self, update: Update) -> Vec<Effect> {
        match update {
            Update::Provider(info) => return self.provider_read(info),
            Update::Setup {
                setup,
                ticket,
                reply,
            } => {
                let current = setup == self.setups;
                let open = self
                    .setup
                    .as_mut()
                    .filter(|open| current && open.ticket == ticket);
                if let Some(open) = open {
                    let calls = open.reply(reply);
                    return self.setup_calls(calls);
                }
            }
            Update::Suggestions(enabled) => self.suggestions = enabled,
            Update::Connections(connections) => self.connections = connections,
            Update::Minion(minion) => {
                let was_on = self.minion.is_some();
                self.minion = minion;
                self.minion_read = true;
                self.access_cursor = self
                    .access_cursor
                    .min(self.access_count().saturating_sub(1));
                if self.minion.is_none() {
                    self.console_hidden = false;
                    self.activity.clear();
                } else if !was_on {
                    // Turned on: its console takes the screen.
                    self.minion_window = false;
                    self.console_hidden = false;
                    self.console_focus = ConsoleFocus::Clients;
                }
                // The setup put off until now opens, unless Kelpy serves as a minion, which needs no AI.
                if std::mem::take(&mut self.setup_deferred)
                    && self.minion.is_none()
                    && self.setup.is_none()
                    && let (Some(info), Some(missing)) = (self.provider_info.clone(), self.lacked)
                {
                    let (opened, calls) = Setup::lacking(info, missing);
                    return self.show_setup(opened, calls);
                }
                return self.load_activity();
            }
            Update::MinionModes { access, approval } => self.minion_modes = (access, approval),
            Update::Clients(open) => {
                self.clients = open
                    .into_iter()
                    .filter(|connection| connection.kind == "minion")
                    .collect();
                self.client_cursor = self.client_cursor.min(self.clients.len().saturating_sub(1));
            }
            Update::Activity { read, mut actions } => {
                if read == self.activity_reads {
                    actions.sort_by_key(|action| std::cmp::Reverse((action.created_at, action.id)));
                    let older = actions.split_off(ACTIVITY.min(actions.len()));
                    actions.extend(
                        older
                            .into_iter()
                            .filter(|action| action.state == ActionState::Waiting),
                    );
                    self.activity = actions;
                }
            }
            Update::Waiting(sessions) => self.waiting_approval = sessions,
            Update::Sessions { listing, sessions } => {
                // A conversation added or deleted since the read began: the list read is out of date.
                if listing != self.listing {
                    return vec![Effect::LoadSessions(self.listing)];
                }
                // Each as already listed when that copy is newer: an event may have crossed this answer.
                let merged = sessions
                    .into_iter()
                    .map(|session| match self.session(session.id) {
                        Some(known) if !session.supersedes(known) => known.clone(),
                        _ => session,
                    })
                    .collect();
                self.sessions = merged;
                self.loaded = true;
                self.sort();
                self.fit_always_list();
                return self.load_activity();
            }
            Update::Conversation {
                id,
                read,
                since,
                conversation,
            } => {
                if read != self.reads {
                    return Vec::new();
                }
                return self.merge(id, since, conversation);
            }
            Update::Created(session) => {
                self.listing += 1;
                self.open(Some(session.id));
                // Until Kelpy says whether an answer began, or refuses the message.
                if self.answering.insert(session.id) {
                    self.presumed.insert(session.id);
                }
                self.running_set = self.change();
                self.upsert(session);
                self.cursor = 1;
            }
            Update::NotSent {
                session,
                content,
                problem,
            } => {
                self.notice = Some(format!("Not sent: {problem}."));
                // Only this interface's mark is taken back: an answer another one began since stays.
                if self.presumed.remove(&session) {
                    self.answering.remove(&session);
                }
                if self.selected == Some(session) {
                    if self.input.is_empty() {
                        self.input = content;
                    }
                    // And the conversation read again, for what Kelpy says of it.
                    return vec![self.read(session)];
                }
            }
            Update::Session(session) => self.upsert(session),
            Update::Chat { session, event } => self.chat(session, event),
            Update::Runtime(event) => return self.runtime(event),
            Update::Failed(problem) => self.notice = Some(problem),
        }
        Vec::new()
    }

    /// Puts what a read of conversation `id` found together with what changed since the read began, at change
    /// `since`: the messages and the answer's state changed after it stay as they are.
    fn merge(&mut self, id: i64, since: u64, conversation: Conversation) -> Vec<Effect> {
        if self.selected != Some(id) {
            return Vec::new();
        }
        self.loading = false;
        if self.running_set <= since {
            // An answer that ended meanwhile brought a newer one.
            self.context = conversation.context.or(self.context);
            self.set_answering(id, conversation.running);
        }
        if self.queue_set <= since {
            self.queued.insert(id, conversation.queued);
        }
        let newer = |message: &Message| self.touched.get(&message.id).is_some_and(|&at| at > since);
        let mut local: HashMap<i64, Message> = std::mem::take(&mut self.messages)
            .into_iter()
            .filter(|message| newer(message))
            .map(|message| (message.id, message))
            .collect();
        let mut messages: Vec<Message> = conversation
            .messages
            .into_iter()
            .map(|read| local.remove(&read.id).unwrap_or(read))
            .collect();
        // Messages the stream brought after the read began.
        messages.extend(local.into_values());
        messages.sort_by_key(|message| message.id);
        self.messages = messages;
        if self.answering.contains(&id) {
            vec![Effect::Follow(id)]
        } else {
            Vec::new()
        }
    }

    fn chat(&mut self, session: i64, event: ChatEvent) {
        // Kelpy's reply to a message sent while an answer is written: the message's event may have come first.
        if let ChatEvent::Queued { message } = event {
            let queue = self.queued.entry(session).or_default();
            if !self.listed.contains(&message.id)
                && !queue.iter().any(|known| known.id == message.id)
            {
                queue.push(message);
            }
            return;
        }
        if self.selected == Some(session)
            && matches!(event, ChatEvent::Started { .. } | ChatEvent::Done { .. })
        {
            self.running_set = self.change();
        }
        if matches!(event, ChatEvent::Started { .. }) {
            self.set_answering(session, true);
        }
        if let ChatEvent::Done {
            error: Some(error), ..
        } = &event
            && self.selected == Some(session)
        {
            self.notice = Some(error.clone());
        }
        if let ChatEvent::Done { context, .. } = &event {
            self.set_answering(session, false);
            if self.selected == Some(session) && context.is_some() {
                self.context = *context;
            }
        }
        if self.selected != Some(session) {
            return;
        }
        let change = self.change();
        match event {
            ChatEvent::User { message }
            | ChatEvent::Started { message }
            | ChatEvent::Done { message, .. } => {
                self.touched.insert(message.id, change);
                match self
                    .messages
                    .iter_mut()
                    .find(|known| known.id == message.id)
                {
                    Some(known) => *known = message,
                    None => self.messages.push(message),
                }
            }
            ChatEvent::Delta { text } => {
                if let Some(answer) = self
                    .messages
                    .last_mut()
                    .filter(|last| last.role == Role::Assistant)
                {
                    answer.content.push_str(&text);
                    self.touched.insert(answer.id, change);
                }
            }
            ChatEvent::Queued { .. } => {}
            ChatEvent::Action { action } => {
                if let Some(answer) = self
                    .messages
                    .last_mut()
                    .filter(|last| last.role == Role::Assistant)
                {
                    self.touched.insert(answer.id, change);
                    match answer
                        .actions
                        .iter_mut()
                        .find(|known| known.id == action.id)
                    {
                        Some(known) => *known = *action,
                        None => answer.actions.push(*action),
                    }
                }
            }
        }
    }

    fn runtime(&mut self, event: RuntimeEvent) -> Vec<Effect> {
        match event {
            RuntimeEvent::SessionCreated { session } => {
                self.listing += 1;
                let minion = session.minion.is_some();
                self.upsert(session);
                if minion {
                    return self.load_activity();
                }
            }
            RuntimeEvent::SessionChanged { session } => self.upsert(session),
            RuntimeEvent::SessionDeleted { id } => {
                self.suggestions_by.remove(&id);
                self.queued.remove(&id);
                self.listing += 1;
                self.sessions.retain(|session| session.id != id);
                self.cursor = self.cursor.min(self.sessions.len());
                if self.selected == Some(id) {
                    self.open(None);
                }
            }
            RuntimeEvent::AnswerStarted { session_id } => {
                self.set_answering(session_id, true);
                let mut effects = Vec::new();
                if self.selected == Some(session_id) {
                    self.running_set = self.change();
                    effects.push(Effect::Follow(session_id));
                }
                if self.minion_session(session_id) {
                    effects.extend(self.load_activity());
                }
                return effects;
            }
            RuntimeEvent::AnswerEnded {
                session_id,
                context,
            } => {
                self.set_answering(session_id, false);
                if self.selected == Some(session_id) {
                    self.running_set = self.change();
                    self.context = context.or(self.context);
                }
                if self.minion_session(session_id) {
                    return self.load_activity();
                }
            }
            RuntimeEvent::QueueChanged {
                session_id,
                queued,
                returned,
            } => {
                self.listed
                    .extend(queued.iter().chain(&returned).map(|message| message.id));
                self.queued.insert(session_id, queued);
                if self.selected == Some(session_id) {
                    self.queue_set = self.change();
                    // Not sent: back in the box, after what is written there.
                    for message in returned {
                        self.give_back(&message.content);
                    }
                } else {
                    self.given_back
                        .entry(session_id)
                        .or_default()
                        .extend(returned.into_iter().map(|message| message.content));
                }
            }
            RuntimeEvent::Suggestion {
                session_id,
                after,
                text,
            } => {
                self.suggestions_by.insert(session_id, (after, text));
            }
            RuntimeEvent::SuggestionsChanged { enabled } => {
                self.suggestions = enabled;
                if !enabled {
                    self.suggestions_by.clear();
                }
            }
            RuntimeEvent::ProviderChanged => return vec![Effect::LoadProvider],
            RuntimeEvent::ConnectionsChanged => return vec![Effect::LoadConnections],
            RuntimeEvent::MinionChanged => return vec![Effect::LoadMinion],
            RuntimeEvent::ApprovalsWaiting { sessions } => {
                self.waiting_approval = sessions;
                return self.load_activity();
            }
            RuntimeEvent::Resync => {
                let read = self.selected.map(|id| self.read(id));
                return [
                    Effect::LoadProvider,
                    Effect::LoadSessions(self.listing),
                    Effect::LoadConnections,
                    Effect::LoadSuggestions,
                    Effect::LoadMinion,
                ]
                .into_iter()
                .chain(read)
                .collect();
            }
            RuntimeEvent::Stopping => return vec![Effect::Exit(Exit::Stopped)],
            RuntimeEvent::Other => {}
        }
        Vec::new()
    }

    /// Lists `session`, unless the copy listed is newer.
    fn upsert(&mut self, session: Session) {
        match self
            .sessions
            .iter_mut()
            .find(|known| known.id == session.id)
        {
            Some(known) if session.supersedes(known) => *known = session,
            Some(_) => return,
            None => self.sessions.push(session),
        }
        self.sort();
        self.fit_always_list();
    }

    /// Most recent first, as in the Web UI, keeping the cursor on the open conversation.
    fn sort(&mut self) {
        self.sessions.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.id.cmp(&a.id))
        });
        if let Some(index) = self
            .selected
            .and_then(|id| self.sessions.iter().position(|session| session.id == id))
        {
            self.cursor = index + 1;
        }
        self.cursor = self.cursor.min(self.sessions.len());
    }
}

/// The other System access a minion's client may have: Read-only or Full.
fn other_access(access: Access) -> Access {
    match access {
        Access::Full => Access::ReadOnly,
        _ => Access::Full,
    }
}

/// The other Approval mode a minion's client may have: Ask or Auto, since a minion serves no plans.
fn other_approval(approval: Approval) -> Approval {
    match approval {
        Approval::Ask => Approval::Auto,
        _ => Approval::Ask,
    }
}

/// A message's state, when it is not simply complete, with why it ended short when Kelpy kept it.
pub fn status_note(message: &Message) -> Option<String> {
    let state = match message.status {
        Status::Complete | Status::Streaming => return None,
        Status::Interrupted => "interrupted",
        Status::Failed => "failed",
        Status::Refused => "refused by the service",
    };
    Some(match message.ending.as_deref() {
        Some(why) if !why.is_empty() => format!("{state}: {why}"),
        _ => state.to_owned(),
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn a_message_that_ended_short_says_why_when_kelpy_kept_it() {
        let mut failed = message(1, Role::Assistant, "");
        failed.status = Status::Failed;
        assert_eq!(status_note(&failed).as_deref(), Some("failed"));
        failed.ending = Some("the provider answered 500".into());
        assert_eq!(
            status_note(&failed).as_deref(),
            Some("failed: the provider answered 500")
        );
        failed.status = Status::Complete;
        assert_eq!(status_note(&failed), None);
    }

    fn control(char: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(char), KeyModifiers::CONTROL)
    }

    pub(crate) fn session(id: i64, updated_at: i64) -> Session {
        serde_json::from_value(json!({
            "id": id, "title": format!("Conversation {id}"), "explanations": false, "access": "read_only",
            "approval": "ask", "created_at": 1, "updated_at": updated_at, "revision": 0,
        }))
        .unwrap()
    }

    pub(crate) fn message(id: i64, role: Role, content: &str) -> Message {
        serde_json::from_value(json!({
            "id": id, "session_id": 1, "role": role, "content": content, "status": "complete", "model": null,
            "created_at": 1, "actions": [],
        }))
        .unwrap()
    }

    /// An action waiting for a decision, as the runtime sends it, with `extra` fields.
    pub(crate) fn waiting(id: i64, extra: serde_json::Value) -> Action {
        let mut action = json!({
            "id": id, "session_id": 1, "message_id": null, "step": 0, "position": 0, "tool": "run_command",
            "reason": "To see", "summary": "Run a command in /", "command": "uptime", "state": "waiting",
            "exit_code": null, "output": "", "error": null, "created_at": 1, "duration_ms": null,
            "started_at": null, "change": null, "phase": null, "plan": null, "plan_step": null,
        });
        action
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(action).unwrap()
    }

    #[test]
    fn the_suggested_message_shows_in_the_empty_box_and_tab_takes_it() {
        let mut app = App::new(Banner::default(), true);
        app.apply(Update::Sessions {
            listing: 0,
            sessions: vec![session(1, 1)],
        });
        let [Effect::Open { id: 1, read, since }] = app.select(Some(1))[..] else {
            panic!()
        };
        app.apply(Update::Conversation {
            id: 1,
            read,
            since,
            conversation: Conversation {
                messages: vec![
                    message(10, Role::User, "502?"),
                    message(11, Role::Assistant, "Fixed."),
                ],
                running: false,
                queued: Vec::new(),
                context: None,
            },
        });
        // For another answer, or another conversation: not shown.
        for (session_id, after) in [(1, 10), (2, 11)] {
            app.apply(Update::Runtime(RuntimeEvent::Suggestion {
                session_id,
                after,
                text: "Why?".into(),
            }));
            assert_eq!(app.suggested(), None);
        }
        app.apply(Update::Runtime(RuntimeEvent::Suggestion {
            session_id: 1,
            after: 11,
            text: "Check the logs".into(),
        }));
        assert_eq!(app.suggested(), Some("Check the logs"));
        // Another conversation's suggestion does not replace this one's.
        app.apply(Update::Runtime(RuntimeEvent::Suggestion {
            session_id: 2,
            after: 30,
            text: "Elsewhere".into(),
        }));
        assert_eq!(app.suggested(), Some("Check the logs"));
        assert!(app.key(key(KeyCode::Tab)).is_empty());
        assert_eq!(
            (app.input.as_str(), app.suggested()),
            ("Check the logs", None)
        );

        // Typing over it drops it, even once the box is empty again.
        app.input.clear();
        app.apply(Update::Runtime(RuntimeEvent::Suggestion {
            session_id: 1,
            after: 11,
            text: "Check the logs".into(),
        }));
        app.key(key(KeyCode::Char('x')));
        app.key(key(KeyCode::Backspace));
        assert_eq!(app.suggested(), None);

        // F5 asks to turn them off; turned off, the suggestion goes.
        assert_eq!(app.key(key(KeyCode::F(5))), [Effect::SetSuggestions(true)]);
        app.apply(Update::Runtime(RuntimeEvent::Suggestion {
            session_id: 1,
            after: 11,
            text: "Again".into(),
        }));
        app.apply(Update::Runtime(RuntimeEvent::SuggestionsChanged {
            enabled: false,
        }));
        assert_eq!(app.suggested(), None);
    }

    #[test]
    fn the_setup_opens_by_itself_once_for_what_is_lacking_and_takes_the_keys() {
        let mut app = App::new(Banner::default(), true);
        let none = crate::setup::tests::info(json!(null), None);
        // Not before Minion mode is known to be off: a minion needs no AI.
        assert!(app.apply(Update::Provider(none.clone())).is_empty());
        assert!(app.setup.is_none());
        assert!(app.apply(Update::Minion(None)).is_empty());
        assert!(app.setup.is_some());
        // Typing goes to the setup, never to the message: a key pasted stays out of the message box.
        app.key(key(KeyCode::Down));
        app.key(key(KeyCode::Enter));
        app.key(key(KeyCode::Enter));
        app.paste("sk-secret");
        app.key(key(KeyCode::Char('x')));
        assert_eq!(app.input, "");
        // Closed, it does not open again while the same thing is lacking.
        assert!(matches!(
            app.key(control('p'))[..],
            [Effect::Setup {
                call: Call::Stop,
                ..
            }]
        ));
        assert!(app.setup.is_none());
        app.apply(Update::Provider(none));
        assert!(app.setup.is_none());

        // The ChatGPT sign-in ends later: it opens again, at the sign-in.
        let chatgpt = crate::setup::tests::info(
            json!({"kind": "chatgpt", "service": "chatgpt", "model": "gpt-5.5"}),
            Some("sign_in"),
        );
        let effects = app.apply(Update::Provider(chatgpt));
        let [
            Effect::Setup {
                setup,
                ticket,
                call: Call::ChatGptStatus,
            },
        ] = effects[..]
        else {
            panic!("{effects:?}")
        };
        // An answer for another window, or another step, is dropped.
        let status = |signed_in| {
            Reply::ChatGpt(
                serde_json::from_value(
                    json!({"signed_in": signed_in, "registered": null, "kept": false}),
                )
                .unwrap(),
            )
        };
        for (setup, ticket) in [(setup - 1, ticket), (setup, ticket + 1)] {
            app.apply(Update::Setup {
                setup,
                ticket,
                reply: status(json!(null)),
            });
        }
        assert_eq!(
            app.setup.as_ref().unwrap().view(false).title,
            "ChatGPT plan"
        );
        app.apply(Update::Setup {
            setup,
            ticket,
            reply: status(json!(null)),
        });
        assert_eq!(
            app.setup.as_ref().unwrap().view(false).title,
            "ChatGPT plan · Sign in"
        );
        // Ctrl+O opens the code's address only where this computer has a browser.
        assert!(app.key(control('o')).is_empty());
    }

    #[test]
    fn ctrl_p_opens_the_setup_reading_the_choices_first() {
        let mut app = App::new(Banner::default(), true);
        let effects = app.key(control('p'));
        assert_eq!(effects, [Effect::LoadProvider]);
        assert_eq!(
            app.setup.as_ref().unwrap().view(false).title,
            "Connect to AI"
        );
        let configured = crate::setup::tests::info(
            json!({"kind": "ollama", "service": "ollama", "model": "qwen3.5:9b"}),
            None,
        );
        app.apply(Update::Provider(configured));
        let view = app.setup.as_ref().unwrap().view(false);
        assert_eq!(view.title, "How does Kelpy connect to AI?");
        assert!(format!("{view:?}").contains("In use: qwen3.5:9b (Ollama)."));
        assert!(app.key(control('c')).is_empty());
        assert!(app.setup.is_some());
        assert_eq!(app.key(control('q')), [Effect::Exit(Exit::Quit)]);
    }

    #[test]
    fn f7_opens_minion_mode_where_enter_turns_it_on_and_off_and_a_client_is_still_let_in() {
        let mut app = App::new(Banner::default(), true);
        assert!(app.start().contains(&Effect::LoadMinion));
        assert!(app.key(key(KeyCode::F(7))).is_empty());
        assert!(app.minion_window);
        assert_eq!(app.key(key(KeyCode::Enter)), [Effect::SetMinion(true)]);
        app.apply(Update::Minion(Some(Minion {
            port: 7439,
            local: false,
            accesses: vec![MinionAccess {
                id: "a1".into(),
                name: "Default".into(),
                token: "t".into(),
                created_at: 0,
                confirm: true,
                temporary: false,
            }],
            confirm: false,
            address: String::new(),
            fingerprint: "AB".into(),
            ca_pem: Some("pem".into()),
            urls: vec!["https://server:7439/mcp".into()],
            since: 0,
            idle_close: Some(3600),
            allowed: Vec::new(),
            access: Default::default(),
            approval: Default::default(),
            pairing: None,
            trust_new: false,
        })));
        // On, its console takes the screen.
        assert!(!app.minion_window && app.console());
        assert_eq!(app.key(key(KeyCode::Char('t'))), [Effect::SetMinion(false)]);
        // A client asking meanwhile is decided from the window too; typing goes nowhere.
        app.apply(Update::Connections(vec![Connection {
            id: 3,
            kind: "minion".into(),
            address: "10.0.0.5".into(),
            user: "claude-code/2.1".into(),
            key: String::new(),
            session_id: None,
            trusted: false,
            programs: Vec::new(),
            by_hand: false,
        }]));
        assert_eq!(
            app.key(control('y')),
            [Effect::DecideConnection { id: 3, allow: true }]
        );
        assert!(app.key(key(KeyCode::Char('x'))).is_empty());
        assert!(app.input.is_empty());
        assert!(app.key(key(KeyCode::Esc)).is_empty());
        assert!(!app.minion_window);
        assert_eq!(
            app.apply(Update::Runtime(RuntimeEvent::MinionChanged)),
            [Effect::LoadMinion]
        );
    }

    #[test]
    fn the_minion_console_changes_modes_decides_calls_and_reads_its_activity() {
        let mut app = crate::ui::tests::serving();
        assert!(app.console());
        // `a` and `p` change the client's conversation, from its row.
        assert_eq!(
            app.key(key(KeyCode::Char('a'))),
            [Effect::Change {
                session: 9,
                change: json!({ "access": "read_only", "approval": "auto" }),
            }]
        );
        assert_eq!(
            app.key(key(KeyCode::Char('p'))),
            [Effect::Change {
                session: 9,
                change: json!({ "access": "full", "approval": "ask" }),
            }]
        );
        // Tab: what new clients start with.
        app.key(key(KeyCode::Tab));
        assert_eq!(
            app.key(key(KeyCode::Char('a'))),
            [Effect::SetMinionModes {
                access: Access::Full,
                approval: Approval::Ask,
            }]
        );
        // The call waiting is decided here; a client asking is decided first.
        assert_eq!(
            app.key(control('y')),
            [Effect::Decide {
                session: 9,
                action: 21,
                approve: true,
                always: false,
            }]
        );
        app.connections = vec![Connection {
            id: 4,
            kind: "minion".into(),
            address: "10.0.0.4".into(),
            user: "codex/0.98.0".into(),
            key: String::new(),
            session_id: None,
            trusted: false,
            programs: Vec::new(),
            by_hand: false,
        }];
        assert_eq!(
            app.key(control('n')),
            [Effect::DecideConnection {
                id: 4,
                allow: false
            }]
        );
        // `d` disconnects the client chosen.
        assert_eq!(
            app.key(key(KeyCode::Char('d'))),
            Vec::<Effect>::new(),
            "not from new clients"
        );
        app.key(key(KeyCode::BackTab));
        assert_eq!(app.console_focus, ConsoleFocus::Clients);
        assert_eq!(
            app.key(key(KeyCode::Char('d'))),
            [Effect::DisconnectClient(1)]
        );
        // Typing goes nowhere; the accesses' keys only work on them; `t` turns Minion mode off.
        for typed in ['x', 'n', 'f'] {
            assert!(app.key(key(KeyCode::Char(typed))).is_empty(), "{typed}");
        }
        assert!(app.input.is_empty());
        assert_eq!(app.key(key(KeyCode::Char('t'))), [Effect::SetMinion(false)]);
        // F7: Kelpy's own conversations, and back.
        app.key(key(KeyCode::F(7)));
        assert!(!app.console() && app.minion.is_some());
        app.key(key(KeyCode::F(7)));
        assert!(app.console());

        // The activity is read again when a client's call waits or ends; an older read is dropped.
        let [Effect::LoadActivity { read, sessions }] =
            &app.apply(Update::Runtime(RuntimeEvent::ApprovalsWaiting {
                sessions: vec![9],
            }))[..]
        else {
            panic!("the activity is read again");
        };
        assert_eq!(sessions, &[9]);
        let read = *read;
        assert!(matches!(
            &app.apply(Update::Runtime(RuntimeEvent::AnswerEnded {
                session_id: 9,
                context: None,
            }))[..],
            [Effect::LoadActivity { .. }]
        ));
        app.apply(Update::Activity {
            read,
            actions: Vec::new(),
        });
        assert_eq!(app.activity.len(), 2, "an older read is dropped");
        app.apply(Update::Activity {
            read: read + 1,
            actions: vec![
                waiting(30, json!({ "session_id": 9, "created_at": 5 })),
                waiting(31, json!({ "session_id": 9, "created_at": 9 })),
            ],
        });
        assert_eq!(
            app.activity
                .iter()
                .map(|action| action.id)
                .collect::<Vec<_>>(),
            [31, 30],
            "newest first"
        );
        // A call waiting stays, however many calls came after it.
        let mut many: Vec<Action> = (0..250)
            .map(|id| {
                waiting(
                    100 + id,
                    json!({ "session_id": 9, "state": "done", "created_at": 1000 + id }),
                )
            })
            .collect();
        many.push(waiting(40, json!({ "session_id": 9, "created_at": 1 })));
        app.apply(Update::Activity {
            read: read + 1,
            actions: many,
        });
        assert_eq!(app.activity.len(), ACTIVITY + 1);
        assert_eq!(app.console_waiting().map(|action| action.id), Some(40));
        // A conversation not of a client changes nothing.
        assert!(
            app.apply(Update::Runtime(RuntimeEvent::AnswerEnded {
                session_id: 1,
                context: None,
            }))
            .is_empty()
        );

        // Turned off: the activity goes, and F7 opens the window that turns it on, with what new clients start with.
        app.apply(Update::Minion(None));
        assert!(!app.console() && app.activity.is_empty());
        app.apply(Update::MinionModes {
            access: Access::Full,
            approval: Approval::Auto,
        });
        app.key(key(KeyCode::F(7)));
        assert!(app.minion_window);
        assert_eq!(
            app.key(key(KeyCode::Char('p'))),
            [Effect::SetMinionModes {
                access: Access::Full,
                approval: Approval::Ask,
            }]
        );
    }

    #[test]
    fn a_first_message_creates_a_conversation_with_the_chosen_modes() {
        let mut app = App::new(Banner::default(), true);
        assert_eq!(
            app.start()[..2],
            [Effect::LoadProvider, Effect::LoadSessions(0)]
        );
        app.key(key(KeyCode::F(2)));
        assert_eq!(app.modes().access, Access::Full);
        for char in "uptime?".chars() {
            app.key(key(KeyCode::Char(char)));
        }
        let effects = app.key(key(KeyCode::Enter));
        assert_eq!(
            effects,
            [Effect::Send {
                session: None,
                content: "uptime?".into(),
                modes: json!({ "explanations": false, "access": "full", "approval": "ask" }),
            }]
        );
        assert!(app.input.is_empty());
        app.apply(Update::Created(session(7, 1)));
        assert_eq!(app.selected, Some(7));
        assert!(app.running());
    }

    #[test]
    fn up_and_down_bring_back_the_messages_sent_in_the_open_conversation() {
        let mut app = App::new(Banner::default(), true);
        app.selected = Some(1);
        app.messages = vec![
            message(1, Role::User, "uptime?"),
            message(2, Role::Assistant, "Up 3 days."),
            message(3, Role::User, "df -h?"),
        ];
        for char in "draft".chars() {
            app.key(key(KeyCode::Char(char)));
        }
        app.key(key(KeyCode::Up));
        assert_eq!(app.input, "df -h?");
        app.key(key(KeyCode::Up));
        assert_eq!(app.input, "uptime?");
        app.key(key(KeyCode::Down));
        app.key(key(KeyCode::Down));
        assert_eq!(app.input, "draft");
        // Another conversation has its own.
        app.key(key(KeyCode::Up));
        app.apply(Update::Created(session(7, 1)));
        assert!(app.key(key(KeyCode::Down)).is_empty());
        assert_eq!(app.input, "df -h?");
    }

    #[test]
    fn the_minion_console_renews_removes_and_confirms_the_access_chosen() {
        let mut app = crate::ui::tests::serving();
        // Tab: the clients, what new clients start with, the accesses, and back; Shift+Tab the other way.
        assert_eq!(app.console_focus, ConsoleFocus::Clients);
        app.key(key(KeyCode::Tab));
        assert_eq!(app.console_focus, ConsoleFocus::NewClients);
        // From what new clients start with, `f` asks about every new client, or not.
        assert_eq!(
            app.key(key(KeyCode::Char('f'))),
            [Effect::SetMinionConfirm(true)]
        );
        app.minion.as_mut().unwrap().confirm = true;
        assert_eq!(
            app.key(key(KeyCode::Char('f'))),
            [Effect::SetMinionConfirm(false)]
        );
        // `u` twice gives every new client Full trust; once takes it back.
        assert!(app.key(key(KeyCode::Char('u'))).is_empty());
        assert_eq!(
            app.key(key(KeyCode::Char('u'))),
            [Effect::SetMinionTrustNew(true)]
        );
        app.minion.as_mut().unwrap().trust_new = true;
        assert_eq!(
            app.key(key(KeyCode::Char('u'))),
            [Effect::SetMinionTrustNew(false)]
        );
        app.key(key(KeyCode::Tab));
        assert_eq!(app.console_focus, ConsoleFocus::Accesses);
        app.key(key(KeyCode::Tab));
        assert_eq!(app.console_focus, ConsoleFocus::Clients);
        app.key(key(KeyCode::BackTab));
        assert_eq!(app.console_focus, ConsoleFocus::Accesses);

        // The first access is chosen; `n`, `x` and `f` act on it, `n` and `x` pressed twice in a row.
        assert!(app.key(key(KeyCode::Char('n'))).is_empty());
        assert_eq!(app.armed, Some(Effect::RenewMinionAccess("a1".into())));
        assert_eq!(
            app.key(key(KeyCode::Char('n'))),
            [Effect::RenewMinionAccess("a1".into())]
        );
        assert_eq!(app.armed, None);
        // Another key in between forgets the first press.
        assert!(app.key(key(KeyCode::Char('x'))).is_empty());
        app.key(key(KeyCode::Down));
        app.key(key(KeyCode::Up));
        assert!(app.key(key(KeyCode::Char('n'))).is_empty());
        app.key(key(KeyCode::Char('z')));
        assert_eq!(app.armed, None);
        assert_eq!(
            app.key(key(KeyCode::Char('f'))),
            [Effect::SetMinionAccessConfirm {
                id: "a1".into(),
                confirm: false,
            }]
        );
        // Down chooses the next one, not a client; it stops at the last.
        app.key(key(KeyCode::Down));
        app.key(key(KeyCode::Down));
        assert_eq!(app.access_cursor, 1);
        assert_eq!(app.client_cursor, 0);
        assert_eq!(
            app.key(key(KeyCode::Char('f'))),
            [Effect::SetMinionAccessConfirm {
                id: "b2".into(),
                confirm: true,
            }]
        );
        assert!(app.key(key(KeyCode::Char('x'))).is_empty());
        assert_eq!(
            app.key(key(KeyCode::Char('x'))),
            [Effect::RemoveMinionAccess("b2".into())]
        );
        // `a`, `p` and `d` are not the accesses' keys.
        for typed in ['a', 'p', 'd'] {
            assert!(app.key(key(KeyCode::Char(typed))).is_empty(), "{typed}");
        }
        // Read back with one access fewer: the one chosen stays within them.
        let mut minion = app.minion.clone().unwrap();
        minion.accesses.truncate(1);
        app.apply(Update::Minion(Some(minion)));
        assert_eq!(app.access_cursor, 0);
        // With none left, nothing to act on.
        let mut minion = app.minion.clone().unwrap();
        minion.accesses.clear();
        app.apply(Update::Minion(Some(minion)));
        for typed in ['n', 'x', 'f'] {
            assert!(app.key(key(KeyCode::Char(typed))).is_empty(), "{typed}");
        }

        // Minion mode's window has no `n` any more.
        app.minion_window = true;
        assert!(app.key(key(KeyCode::Char('n'))).is_empty());
    }

    #[test]
    fn the_minion_console_makes_and_voids_pairing_codes_from_the_accesses() {
        let mut app = crate::ui::tests::serving();
        // Not from the clients.
        assert!(app.key(key(KeyCode::Char('o'))).is_empty());
        app.key(key(KeyCode::BackTab));
        assert_eq!(app.console_focus, ConsoleFocus::Accesses);
        // `o` makes one in a single press, each time in place of the one before.
        assert_eq!(app.key(key(KeyCode::Char('o'))), [Effect::NewMinionPairing]);
        assert_eq!(app.armed, None);
        let shift = |char| KeyEvent::new(KeyCode::Char(char), KeyModifiers::SHIFT);
        // `O` voids the one shown, only if one is.
        assert!(app.key(shift('O')).is_empty());
        let mut minion = app.minion.clone().unwrap();
        minion.pairing = Some(MinionPairing {
            code: "ABCD-EFGH".into(),
            expires_at: kelpy_common::unix_now() + 600,
        });
        app.apply(Update::Minion(Some(minion)));
        assert_eq!(app.key(shift('O')), [Effect::CancelMinionPairing]);
        assert_eq!(app.key(key(KeyCode::Char('o'))), [Effect::NewMinionPairing]);
        // Past its time it is not shown, and there is nothing to void.
        app.minion
            .as_mut()
            .unwrap()
            .pairing
            .as_mut()
            .unwrap()
            .expires_at = kelpy_common::unix_now() - 1;
        assert_eq!(app.pairing(), None);
        assert!(app.key(shift('O')).is_empty());
    }

    #[test]
    fn full_trust_for_a_minion_client_takes_two_presses_and_one_to_take_back() {
        let mut app = crate::ui::tests::serving();
        assert_eq!(app.console_focus, ConsoleFocus::Clients);
        let trust = |trusted| Effect::SetMinionTrust {
            connection: 1,
            trusted,
        };
        // Given at the second press in a row.
        assert!(app.key(key(KeyCode::Char('u'))).is_empty());
        assert_eq!(app.armed, Some(trust(true)));
        assert_eq!(app.key(key(KeyCode::Char('u'))), [trust(true)]);
        assert_eq!(app.armed, None);
        // Any other key in between forgets the first press.
        for other in [KeyCode::Char('z'), KeyCode::Down, KeyCode::Tab] {
            assert!(app.key(key(KeyCode::Char('u'))).is_empty());
            app.key(key(other));
            assert_eq!(app.armed, None, "{other:?}");
            if other == KeyCode::Tab {
                app.key(key(KeyCode::BackTab));
            }
            assert!(app.key(key(KeyCode::Char('u'))).is_empty());
            app.armed = None;
        }
        // Taken back in one press.
        app.clients[0].trusted = true;
        assert_eq!(app.key(key(KeyCode::Char('u'))), [trust(false)]);
        assert_eq!(app.armed, None);
        // Not from the accesses, nor without a client.
        app.key(key(KeyCode::BackTab));
        assert!(app.key(key(KeyCode::Char('u'))).is_empty());
        app.key(key(KeyCode::Tab));
        app.clients.clear();
        assert!(app.key(key(KeyCode::Char('u'))).is_empty());
        assert_eq!(app.armed, None);
    }

    #[test]
    fn a_minion_without_ai_opens_no_setup_by_itself_and_points_to_an_approval_waiting_elsewhere() {
        let mut app = App::new(Banner::default(), true);
        let none = crate::setup::tests::info(json!(null), None);
        app.apply(Update::Provider(none));
        app.apply(Update::Minion(Some(Minion {
            port: 7439,
            local: false,
            accesses: vec![MinionAccess {
                id: "a1".into(),
                name: "Default".into(),
                token: "t".into(),
                created_at: 0,
                confirm: true,
                temporary: false,
            }],
            confirm: false,
            address: String::new(),
            fingerprint: "AB".into(),
            ca_pem: None,
            urls: Vec::new(),
            since: 0,
            idle_close: None,
            allowed: Vec::new(),
            access: Default::default(),
            approval: Default::default(),
            pairing: None,
            trust_new: false,
        })));
        assert!(app.setup.is_none());
        assert!(app.provider.problem.is_some());

        // A client's call waits in a conversation not open: pointed to, and marked in the list.
        app.apply(Update::Sessions {
            listing: 0,
            sessions: vec![session(4, 1)],
        });
        app.apply(Update::Runtime(RuntimeEvent::ApprovalsWaiting {
            sessions: vec![4],
        }));
        assert_eq!(app.waiting_elsewhere().map(|session| session.id), Some(4));
        app.apply(Update::Runtime(RuntimeEvent::ApprovalsWaiting {
            sessions: Vec::new(),
        }));
        assert!(app.waiting_elsewhere().is_none());
        // Read with the list too.
        app.apply(Update::Waiting(vec![4]));
        assert!(app.waiting_elsewhere().is_some());
    }

    #[test]
    fn a_message_kelpy_would_refuse_is_kept_and_why_is_said() {
        let mut app = App::new(Banner::default(), true);
        app.apply(Update::Minion(None));
        app.apply(Update::Provider(
            serde_json::from_value(json!({"configured": null})).unwrap(),
        ));
        // Opened by itself, and closed.
        assert!(app.setup.is_some());
        app.key(key(KeyCode::Esc));
        assert!(app.setup.is_none());
        for char in "uptime?".chars() {
            app.key(key(KeyCode::Char(char)));
        }
        assert!(app.key(key(KeyCode::Enter)).is_empty());
        assert_eq!(app.input, "uptime?");
        assert_eq!(app.selected, None);
        assert_eq!(
            app.notice.as_deref(),
            Some("No AI provider configured yet: press Ctrl+P to set one up.")
        );
    }

    #[test]
    fn a_message_refused_leaves_no_answer_to_wait_for() {
        let mut app = App::new(Banner::default(), true);
        for char in "uptime?".chars() {
            app.key(key(KeyCode::Char(char)));
        }
        app.key(key(KeyCode::Enter));
        app.apply(Update::Created(session(7, 1)));
        assert!(app.running());
        let effects = app.apply(Update::NotSent {
            session: 7,
            content: "uptime?".into(),
            problem: "no AI provider is configured yet".into(),
        });
        assert!(!app.running());
        // Read again, for what Kelpy says of it.
        assert!(matches!(effects[..], [Effect::Open { id: 7, .. }]));
        assert_eq!(app.input, "uptime?");
        assert_eq!(
            app.notice.as_deref(),
            Some("Not sent: no AI provider is configured yet.")
        );
        // Sent again, not held back by an answer that never began.
        assert!(matches!(
            app.key(key(KeyCode::Enter))[..],
            [Effect::Send {
                session: Some(7),
                ..
            }]
        ));
    }

    #[test]
    fn a_message_refused_leaves_the_answer_another_interface_began() {
        let mut app = App::new(Banner::default(), true);
        app.apply(Update::Sessions {
            listing: 0,
            sessions: vec![session(3, 5)],
        });
        app.key(control('r'));
        app.key(key(KeyCode::Down));
        let [Effect::Open { read, since, .. }] = app.key(key(KeyCode::Enter))[..] else {
            panic!("not opened");
        };
        let idle = Conversation {
            messages: Vec::new(),
            running: false,
            queued: Vec::new(),
            context: None,
        };
        app.apply(Update::Conversation {
            id: 3,
            read,
            since,
            conversation: idle,
        });
        for char in "uptime?".chars() {
            app.key(key(KeyCode::Char(char)));
        }
        assert!(matches!(
            app.key(key(KeyCode::Enter))[..],
            [Effect::Send {
                session: Some(3),
                ..
            }]
        ));

        // Another interface began an answer meanwhile, and this message is refused for it.
        app.apply(Update::Runtime(RuntimeEvent::AnswerStarted {
            session_id: 3,
        }));
        let effects = app.apply(Update::NotSent {
            session: 3,
            content: "uptime?".into(),
            problem: "an answer is being written".into(),
        });
        assert!(app.running());
        assert_eq!(app.input, "uptime?");
        // Read again: what Kelpy says of it is taken.
        let [Effect::Open { id: 3, read, since }] = effects[..] else {
            panic!("not read again: {effects:?}");
        };
        let effects = app.apply(Update::Conversation {
            id: 3,
            read,
            since,
            conversation: Conversation {
                messages: Vec::new(),
                running: true,
                queued: Vec::new(),
                context: None,
            },
        });
        assert!(app.running());
        assert_eq!(effects, [Effect::Follow(3)]);
    }

    #[test]
    fn an_answer_streams_into_the_open_conversation_and_its_action_is_decided() {
        let mut app = App::new(Banner::default(), true);
        app.apply(Update::Sessions {
            listing: 0,
            sessions: vec![session(1, 5), session(2, 9)],
        });
        assert_eq!(app.sessions[0].id, 2);
        app.key(control('r'));
        app.key(key(KeyCode::Down));
        assert_eq!(
            app.key(key(KeyCode::Enter)),
            [Effect::Open {
                id: 2,
                read: 1,
                since: 0
            }]
        );
        assert_eq!(app.focus, Focus::Message);

        app.apply(Update::Chat {
            session: 2,
            event: ChatEvent::User {
                message: message(10, Role::User, "Disk?"),
            },
        });
        app.apply(Update::Chat {
            session: 2,
            event: ChatEvent::Started {
                message: message(11, Role::Assistant, ""),
            },
        });
        app.apply(Update::Chat {
            session: 2,
            event: ChatEvent::Delta {
                text: "Look".into(),
            },
        });
        app.apply(Update::Chat {
            session: 2,
            event: ChatEvent::Action {
                action: Box::new(waiting(3, json!({}))),
            },
        });
        assert_eq!(app.messages[1].content, "Look");
        assert!(app.running());
        // A message sent meanwhile waits for the answer's next step; the action is decided with a key.
        app.key(key(KeyCode::Char('x')));
        assert!(matches!(&app.key(key(KeyCode::Enter))[..],
            [Effect::Send { session: Some(2), content, .. }] if content == "x"));
        let queued = QueuedMessage {
            id: 5,
            content: "x".into(),
        };
        app.apply(Update::Chat {
            session: 2,
            event: ChatEvent::Queued {
                message: queued.clone(),
            },
        });
        app.apply(Update::Runtime(RuntimeEvent::QueueChanged {
            session_id: 2,
            queued: vec![queued.clone()],
            returned: Vec::new(),
        }));
        assert_eq!(app.queued[&2], std::slice::from_ref(&queued));
        assert_eq!(
            app.key(control('y')),
            [Effect::Decide {
                session: 2,
                action: 3,
                approve: true,
                always: false,
            }]
        );
        // Stopped, the answer gives it back, into the box after what is written there.
        app.key(key(KeyCode::Char('y')));
        app.apply(Update::Runtime(RuntimeEvent::QueueChanged {
            session_id: 2,
            queued: Vec::new(),
            returned: vec![queued.clone()],
        }));
        assert!(app.queued[&2].is_empty());
        assert_eq!(app.input, "y\n\nx");
        app.input.clear();
        // Kelpy's reply to sending it, late, does not bring it back.
        app.apply(Update::Chat {
            session: 2,
            event: ChatEvent::Queued {
                message: queued.clone(),
            },
        });
        assert!(app.queued[&2].is_empty());
        // Given back in a conversation not open: in the box once it opens.
        app.apply(Update::Runtime(RuntimeEvent::QueueChanged {
            session_id: 1,
            queued: Vec::new(),
            returned: vec![QueuedMessage {
                id: 6,
                content: "elsewhere".into(),
            }],
        }));
        assert!(app.input.is_empty());
        assert_eq!(
            app.key(control('y')),
            [Effect::Decide {
                session: 2,
                action: 3,
                approve: true,
                always: false,
            }]
        );
        assert_eq!(app.key(key(KeyCode::Esc)), [Effect::Cancel(2)]);
        // Another conversation's answer does not show here.
        app.apply(Update::Chat {
            session: 1,
            event: ChatEvent::Delta {
                text: "elsewhere".into(),
            },
        });
        assert_eq!(app.messages[1].content, "Look");
        app.open(Some(1));
        assert_eq!(app.input, "elsewhere");
    }

    #[test]
    fn alt_y_always_approves_a_kind_of_risk_only_where_it_is_offered_and_f6_revokes_it() {
        let mut app = App::new(Banner::default(), true);
        let mut open = session(2, 1);
        open.access = Access::Full;
        open.approval = Approval::Auto;
        app.apply(Update::Sessions {
            listing: 0,
            sessions: vec![open.clone()],
        });
        app.select(Some(2));
        let alt_y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::ALT);
        let answer = |action: Action| Conversation {
            messages: vec![{
                let mut answer = message(1, Role::Assistant, "Look");
                answer.actions = vec![action];
                answer
            }],
            running: true,
            queued: Vec::new(),
            context: None,
        };
        let read = |app: &mut App, action: Action| {
            let reads = app.reads;
            app.apply(Update::Conversation {
                id: 2,
                read: reads,
                since: 0,
                conversation: answer(action),
            });
        };

        // Waiting without a kind of risk: nothing, and no letter typed.
        read(&mut app, waiting(3, json!({})));
        assert!(!app.waiting_offers_always());
        assert!(app.key(alt_y).is_empty());
        assert!(app.input.is_empty());

        // Waiting for a deletion, in Auto with Full: approved, and its kind with it.
        read(&mut app, waiting(4, json!({ "risk_kind": "deletes" })));
        assert!(app.waiting_offers_always());
        assert_eq!(
            app.key(alt_y),
            [Effect::Decide {
                session: 2,
                action: 4,
                approve: true,
                always: true,
            }]
        );

        // In Ask, every action asks anyway: not offered.
        let mut asking = open.clone();
        asking.approval = Approval::Ask;
        asking.revision = 1;
        app.apply(Update::Session(asking));
        assert!(!app.waiting_offers_always());
        assert!(app.key(alt_y).is_empty());

        // F6 opens nothing while the conversation always approves nothing.
        assert!(app.key(key(KeyCode::F(6))).is_empty());
        assert_eq!(app.always_list, None);

        // With two kinds approved, F6 lists them and Enter revokes the one highlighted.
        let mut approved = open.clone();
        approved.revision = 2;
        approved.always_approved = serde_json::from_value(json!([
            { "risk": "deletes", "label": "Deleting files or folders", "approved_at": 1, "ran": 2 },
            { "risk": "secret_file", "label": "Naming files that may hold secrets", "approved_at": 2, "ran": 0 },
        ]))
        .unwrap();
        app.apply(Update::Session(approved.clone()));
        app.key(key(KeyCode::F(6)));
        assert_eq!(app.always_list, Some(0));
        app.key(key(KeyCode::Down));
        app.key(key(KeyCode::Down));
        assert_eq!(app.always_list, Some(1));
        assert_eq!(
            app.key(key(KeyCode::Enter)),
            [Effect::Change {
                session: 2,
                change: json!({ "revoke_always": "secret_file" }),
            }]
        );
        // Keys go to the list while it is open: nothing is typed.
        app.key(key(KeyCode::Char('x')));
        assert!(app.input.is_empty());

        // Kelpy sends the conversation back with one left: the highlight stays within it; with none, it closes.
        let mut one = approved.clone();
        one.revision = 3;
        one.always_approved.truncate(1);
        app.apply(Update::Session(one.clone()));
        assert_eq!(app.always_list, Some(0));
        let mut none = one;
        none.revision = 4;
        none.always_approved.clear();
        app.apply(Update::Session(none));
        assert_eq!(app.always_list, None);

        // Esc closes it.
        app.apply(Update::Session({
            let mut again = approved;
            again.revision = 5;
            again
        }));
        app.key(key(KeyCode::F(6)));
        app.key(key(KeyCode::Esc));
        assert_eq!(app.always_list, None);
    }

    #[test]
    fn quitting_asks_only_while_an_answer_would_be_cut_short() {
        let mut app = App::new(Banner::default(), true);
        assert!(app.key(control('c')).is_empty());
        assert_eq!(app.key(control('q')), [Effect::Exit(Exit::Quit)]);
        app.apply(Update::Runtime(RuntimeEvent::AnswerStarted {
            session_id: 4,
        }));
        assert!(app.key(control('c')).is_empty());
        assert!(!app.confirming_quit);
        assert!(app.key(control('q')).is_empty());
        assert!(app.confirming_quit);
        assert!(app.key(control('c')).is_empty());
        assert!(app.confirming_quit);
        assert!(app.key(key(KeyCode::Char('n'))).is_empty());
        app.key(control('q'));
        assert_eq!(app.key(key(KeyCode::Char('y'))), [Effect::Exit(Exit::Quit)]);

        // A terminal UI attached later quits without asking: Kelpy goes on.
        let mut attached = App::new(Banner::default(), false);
        attached.apply(Update::Runtime(RuntimeEvent::AnswerStarted {
            session_id: 4,
        }));
        assert!(attached.key(control('c')).is_empty());
        assert_eq!(attached.key(control('q')), [Effect::Exit(Exit::Quit)]);
        assert_eq!(
            attached.apply(Update::Runtime(RuntimeEvent::Stopping)),
            [Effect::Exit(Exit::Stopped)]
        );
    }

    #[test]
    fn an_answer_started_elsewhere_in_the_open_conversation_is_followed() {
        let mut app = App::new(Banner::default(), false);
        app.apply(Update::Sessions {
            listing: 0,
            sessions: vec![session(5, 1)],
        });
        app.key(control('r'));
        app.key(key(KeyCode::Down));
        app.key(key(KeyCode::Enter));
        assert_eq!(
            app.apply(Update::Runtime(RuntimeEvent::AnswerStarted {
                session_id: 5
            })),
            [Effect::Follow(5)]
        );
        assert!(
            app.apply(Update::Runtime(RuntimeEvent::AnswerStarted {
                session_id: 6
            }))
            .is_empty()
        );
        // Changing a mode of an open conversation goes to Kelpy.
        assert!(matches!(
            &app.key(key(KeyCode::F(3)))[..],
            [Effect::Change { session: 5, .. }]
        ));
    }

    #[test]
    fn a_connection_waiting_is_decided_before_an_action() {
        let mut app = App::new(Banner::default(), true);
        assert_eq!(
            app.apply(Update::Runtime(RuntimeEvent::ConnectionsChanged)),
            [Effect::LoadConnections]
        );
        app.apply(Update::Connections(vec![Connection {
            kind: "ssh".into(),
            id: 3,
            address: "203.0.113.5:51234".into(),
            user: "root".into(),
            key: "ssh-ed25519 SHA256:abc".into(),
            session_id: None,
            trusted: false,
            programs: Vec::new(),
            by_hand: false,
        }]));
        assert_eq!(
            app.key(control('n')),
            [Effect::DecideConnection {
                id: 3,
                allow: false
            }]
        );
        app.apply(Update::Connections(Vec::new()));
        assert!(app.key(control('y')).is_empty());
    }

    #[test]
    fn an_older_copy_of_a_conversation_never_replaces_a_newer_one() {
        let mut app = App::new(Banner::default(), false);
        let mut full = session(5, 1);
        full.access = Access::Full;
        full.revision = 2;
        app.apply(Update::Runtime(RuntimeEvent::SessionChanged {
            session: full.clone(),
        }));
        // The answer to an earlier change arrives after the event of a later one.
        let mut earlier = session(5, 1);
        earlier.revision = 1;
        app.apply(Update::Session(earlier.clone()));
        app.apply(Update::Sessions {
            listing: 0,
            sessions: vec![earlier],
        });
        assert_eq!(app.session(5), Some(&full));
        // A newer copy replaces it.
        full.revision = 3;
        full.access = Access::None;
        app.apply(Update::Session(full.clone()));
        assert_eq!(app.session(5).unwrap().access, Access::None);
    }

    #[test]
    fn a_list_read_before_a_conversation_was_added_or_deleted_is_read_again() {
        let mut app = App::new(Banner::default(), false);
        let [_, read, ..] = &app.start()[..] else {
            panic!()
        };
        assert_eq!(read, &Effect::LoadSessions(0));
        // Created while the list was read: the list read lacks it.
        app.apply(Update::Runtime(RuntimeEvent::SessionCreated {
            session: session(9, 5),
        }));
        assert_eq!(
            app.apply(Update::Sessions {
                listing: 0,
                sessions: vec![session(1, 1)],
            }),
            [Effect::LoadSessions(1)]
        );
        assert_eq!(app.session(9).map(|known| known.id), Some(9));
        assert!(app.session(1).is_none());

        // Deleted while the list was read: it does not come back.
        app.apply(Update::Sessions {
            listing: 1,
            sessions: vec![session(1, 1), session(9, 5)],
        });
        app.apply(Update::Runtime(RuntimeEvent::SessionDeleted { id: 1 }));
        app.apply(Update::Sessions {
            listing: 1,
            sessions: vec![session(1, 1), session(9, 5)],
        });
        assert!(app.session(1).is_none());
    }

    #[test]
    fn a_conversation_read_before_its_answer_streamed_keeps_what_the_stream_brought() {
        let mut app = App::new(Banner::default(), false);
        app.apply(Update::Sessions {
            listing: 0,
            sessions: vec![session(2, 1)],
        });
        app.key(control('r'));
        app.key(key(KeyCode::Down));
        let [Effect::Open { id: 2, read, since }] = app.key(key(KeyCode::Enter))[..] else {
            panic!()
        };
        // The answer starts and streams while the read is on its way.
        app.apply(Update::Runtime(RuntimeEvent::AnswerStarted {
            session_id: 2,
        }));
        app.apply(Update::Chat {
            session: 2,
            event: ChatEvent::Started {
                message: message(11, Role::Assistant, ""),
            },
        });
        app.apply(Update::Chat {
            session: 2,
            event: ChatEvent::Delta {
                text: "Look".into(),
            },
        });
        // The read, from before: no answer yet, nothing running.
        let effects = app.apply(Update::Conversation {
            id: 2,
            read,
            since,
            conversation: Conversation {
                messages: vec![message(10, Role::User, "Disk?")],
                running: false,
                queued: Vec::new(),
                context: None,
            },
        });
        assert_eq!(effects, [Effect::Follow(2)]);
        assert!(app.running());
        let shown: Vec<(i64, &str)> = app
            .messages
            .iter()
            .map(|message| (message.id, message.content.as_str()))
            .collect();
        assert_eq!(shown, [(10, "Disk?"), (11, "Look")]);

        // A read from after the answer ended is taken as it is.
        let ended = ContextUse {
            used: 900,
            window: 4096,
        };
        app.apply(Update::Runtime(RuntimeEvent::AnswerEnded {
            session_id: 2,
            context: Some(ended),
        }));
        assert_eq!(app.context, Some(ended));
        let since = app.changes;
        app.apply(Update::Conversation {
            id: 2,
            read,
            since,
            conversation: Conversation {
                messages: vec![
                    message(10, Role::User, "Disk?"),
                    message(11, Role::Assistant, "Look at /var."),
                ],
                running: false,
                queued: Vec::new(),
                context: None,
            },
        });
        assert!(!app.running());
        assert_eq!(app.messages[1].content, "Look at /var.");
    }

    #[test]
    fn a_read_from_an_earlier_opening_of_the_conversation_is_left_out() {
        let mut app = App::new(Banner::default(), false);
        app.apply(Update::Sessions {
            listing: 0,
            sessions: vec![session(2, 9), session(3, 5)],
        });
        app.key(control('r'));
        app.key(key(KeyCode::Down));
        let [
            Effect::Open {
                id: 2,
                read: first,
                since: first_since,
            },
        ] = app.key(key(KeyCode::Enter))[..]
        else {
            panic!()
        };
        // Conversation 3, then 2 again, before the first read of 2 answers.
        app.key(control('r'));
        app.key(key(KeyCode::Down));
        app.key(key(KeyCode::Enter));
        app.key(control('r'));
        app.key(key(KeyCode::Up));
        let [Effect::Open { id: 2, read, since }] = app.key(key(KeyCode::Enter))[..] else {
            panic!()
        };
        assert_ne!(read, first);
        let conversation = |content: &str| Conversation {
            messages: vec![
                message(10, Role::User, "Disk?"),
                message(11, Role::Assistant, content),
            ],
            running: false,
            queued: Vec::new(),
            context: None,
        };
        app.apply(Update::Conversation {
            id: 2,
            read,
            since,
            conversation: conversation("Look at /var."),
        });
        // The first read answers last: it is out of date.
        assert!(
            app.apply(Update::Conversation {
                id: 2,
                read: first,
                since: first_since,
                conversation: conversation("Loo"),
            })
            .is_empty()
        );
        assert_eq!(app.messages[1].content, "Look at /var.");
    }

    #[test]
    fn ctrl_o_opens_the_web_ui_only_where_this_computer_has_a_browser() {
        let banner = Banner {
            web_ui: "http://127.0.0.1:4321/#code=K7QM-4ZP2".into(),
            ..Banner::default()
        };
        let mut app = App::new(banner, false);
        // Over SSH it would open on the server: the key does nothing, and types nothing.
        assert!(app.key(control('o')).is_empty());
        assert_eq!(app.input, "");
        app.opens_links = true;
        assert!(matches!(
            &app.key(control('o'))[..],
            [Effect::OpenLink(url)] if url == "http://127.0.0.1:4321/#code=K7QM-4ZP2"
        ));
    }

    #[test]
    fn the_keys_of_the_screens_open_the_panel_the_list_and_a_recent_conversation() {
        let mut app = App::new(Banner::default(), false);
        app.apply(Update::Sessions {
            listing: 0,
            sessions: vec![session(2, 9), session(3, 5)],
        });
        // Ctrl+B hides the panel where it fits beside the conversation, and opens it over it where it does not.
        app.key(control('b'));
        assert!(app.panel_hidden && !app.overlay);
        app.resize(100);
        app.key(control('b'));
        assert!(app.overlay);
        assert!(app.key(key(KeyCode::Esc)).is_empty());
        assert!(!app.overlay);
        // Shift+Tab changes the approval.
        app.key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert_eq!(app.modes().approval, Approval::Plan);
        // On the start screen a number opens that recent conversation; one with none is typed.
        assert!(app.key(key(KeyCode::Char('3'))).is_empty());
        assert_eq!(app.input, "3");
        app.input.clear();
        assert!(matches!(
            app.key(key(KeyCode::Char('2')))[..],
            [Effect::Open { id: 3, .. }]
        ));
        // Alt+Enter starts a new line; Enter sends.
        app.key(key(KeyCode::Char('a')));
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        app.key(key(KeyCode::Char('b')));
        assert_eq!(app.input, "a\nb");
        // Ctrl+R lists the conversations; Esc goes back.
        app.key(control('r'));
        assert_eq!(app.focus, Focus::Conversations);
        app.key(key(KeyCode::Esc));
        assert_eq!(app.focus, Focus::Message);
    }
}
