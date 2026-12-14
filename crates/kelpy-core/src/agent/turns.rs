//! Turn execution: storing the user's message, writing the answer in the background, and the answers under way.
//!
//! Each answer is registered under its conversation with a stop signal and a done signal, so deleting a conversation
//! and stopping Kelpy can wait for exactly the answers they end. No new answer can start in a conversation being
//! deleted, nor anywhere once [`Turns::stop_all`] is called.
//!
//! An answer is written in steps: the model writes, may call tools to look at the system, reads what they gave and
//! goes on, until it answers without calling any (see [`actions`]). Before each step the conversation is fitted to
//! the model's context window (see [`context`]): when it is too long, its older part is summarised first.
//!
//! Messages the administrator sends while an answer is written wait in its conversation's queue. Between two steps,
//! and when the answer ends, the answer takes them: it ends there, they are stored after it, and a new answer goes on
//! with the work, so the model reads them at its next step. Whoever follows the answer goes on with the next one.
//! Messages still waiting when the answer stops or fails go back to the administrator.

mod actions;
mod fitting;
mod interface;
mod minion;
pub use minion::MinionResult;
mod seen;
mod suggestion;

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kelpy_common::{lock, unix_now, utc};
use kelpy_providers::{ChatRequest, Images, Outcome, Provider, Settings, StopReason, ToolSpec};
use kelpy_storage::{
    Access, Action, Approval, Message, Modes, PartialSave, Session, Status, Storage, Summary,
};
use kelpy_tools::{Account, Executor, ToolKind, Tools};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::AgentError;
use super::context::{self, Budget, ContextUse};
use super::server::Server;
use crate::events::{Event, Events};
use crate::home::Home;
use actions::{Question, chat_messages};
use fitting::{WindowKey, window_key};
use seen::Seen;

pub(super) const TITLE_LENGTH: usize = 60;
/// Partial answers are saved this often, so little is lost if the process dies.
const SAVE_EVERY: Duration = Duration::from_secs(2);
/// The most a message may hold.
pub(super) const MAX_MESSAGE: usize = 256 << 10;
/// The most an answer may hold: far more than models write, so only a runaway stream reaches it.
pub(super) const MAX_ANSWER: usize = 2 << 20;
/// How many times a request the provider refuses as too long for the model is sent again, shorter.
const OVERFLOW_RETRIES: usize = 3;
/// The most of `memory/MEMORY.md` given to the model.
pub(super) const MAX_MEMORY_INDEX: usize = 64 << 10;
/// How many steps with tool calls one answer may take; the next one answers with what was found.
pub(super) const MAX_STEPS: u32 = 20;
/// How many messages may wait for the answer being written in a conversation: more than anyone types meanwhile.
pub(super) const MAX_QUEUED: usize = 8;

const INSTRUCTIONS: &str =
    "You are Kelpy, an AI assistant for system administrators. You run on the server you \
help manage ({os}, {arch}), started by the administrator for this session.

{access}

Answer in the user's language. Use Markdown, with code blocks for commands and files.";

/// What the model is told about files that may hold secrets, in [`LOOKING`] and [`CHANGING`]: the rule's aim and
/// what it allows, so that the model does not refuse what shows nothing of them. The administrator's consent does
/// not lift it: what the model reads goes to the AI service.
macro_rules! secret_files {
    () => {
        "Files that may hold secrets (passwords, keys, tokens, connection strings) are never shown to you: their \
values must never reach the AI service. Never run a command whose output shows any part of their content, such as \
`cat`, `type`, `Get-Content` or a `grep` that prints the lines it finds. Commands that show none of it are fine: \
whether the file exists, its size, date, permissions, encoding or line ends, a hash, or how many lines start with \
a key's name (`grep -c '^DB_HOST='`, `(Select-String '^DB_HOST=' ...).Count`). Never count a pattern on a value: \
counts asked one after another can spell it out. The administrator's consent does not change this: say so, offer \
what is allowed, and when the content itself is needed, give the command for the administrator to run outside \
Kelpy."
    };
}

/// What the model is told about acting on the system with System access Read-only.
pub(super) const LOOKING: &str = concat!(
    "You can look at this system with the tools provided, and the administrator may be \
asked to approve each one after reading its `reason`. Prefer the built-in tools, which only read. Use `run_command` \
only when none of them gives what you need, and only for commands that change nothing: System access is Read-only. ",
    secret_files!(),
    " Look before you answer a question about this system rather \
than guessing, and only as much as the question needs. You cannot change anything: when something must be done, give \
the exact commands or file changes for the administrator to run, in order, and point out anything risky or \
irreversible before it. Prefer the distribution's own packages and tools. If the administrator denies an action, do \
not ask for it again unless they say so: go on with what you know. If something is unclear, ask."
);

/// What the model is told about acting on the system with System access Full.
pub(super) const CHANGING: &str = concat!(
    "You can look at this system and change it with the tools provided. Prefer the \
built-in tools to look, as they only read. Make changes with the typed tools: `edit_file` and `write_file` for files, \
`manage_service` for services, `install_packages` and `remove_packages` for packages, `create_database` for MariaDB \
or MySQL; on Windows Server, `install_windows_features` for features such as IIS and `create_iis_site` for IIS \
sites. Kelpy shows each change before it is approved, backs files up, checks the result and puts back what it can \
when the check fails, and does nothing when the system is already as asked: do not back files up yourself, nor \
repeat the checks it reports. Where a password or a key goes, create it with `generate_secret` and write \
{{secret:name}} there: you never see its value, so never ask for it nor write one yourself. `run_command` runs the \
commands you write, to look further or for changes no other tool makes; the administrator approves each one after \
reading it and its `reason`. ",
    secret_files!(),
    " To change part of such a file, use `edit_file`, never a command: it changes the file without showing it to \
you. Kelpy recognises such files by name and by keys such as `Password=`; for one it may not, set `sensitive`. \
Look before you answer or \
change anything rather than guessing. Before a change, say what will change, what could go wrong and how to undo \
it. Keep each command to one change, so that each is approved on its own, and check afterwards that it worked. Say \
plainly before asking for anything risky or irreversible: deleting data, firewall, SSH or network changes that \
could lock the administrator out, reboots and outages. An action whose outcome is uncertain may have been done in \
part: look before doing it again. Prefer the distribution's own packages and tools. If the administrator denies an \
action, do not ask for it again unless they say so: go on with what you know. If something is unclear, ask."
);

/// How the model uses Kelpy's memory, after [`LOOKING`] or [`CHANGING`].
pub(super) const MEMORY_TOOLS: &str = "Kelpy's memory of this server is in memory/: read a page with `read_memory` \
(`server` lists what Kelpy changed here and what was changed outside it), and note lasting facts with `remember`, \
one a call, never a secret.";

/// What a minion's clients are told of how their calls are approved (Minion mode), after the modes their
/// conversation starts with (see [`minion_approvals`]).
const MINION_APPROVALS: &str = "A call that needs approval waits for the administrator at this computer and, when \
your client can ask its user, for your user too: the first answer counts. It may wait minutes: do not call it again \
meanwhile. A call not finished within about 20 seconds, waiting or running, answers \"Not finished yet\" with a \
ticket: call `await_call` with it, again with each new ticket, until it gives the call's result; the call goes on \
meanwhile. If a call is denied, do not ask for it again unless told to. Every tool takes a `reason`, one short \
sentence in the user's language, read before approving. There are no plans here: each change is approved on its own, \
and one call runs at a time.";

/// What a minion's clients are told of putting files on this computer (Minion mode): the bytes go over HTTP, never
/// in a call, then `upload_file` places them.
const MINION_UPLOADS: &str = "To put a file of any kind on this computer, binary included, never write its content \
in a call: send it to the minion over HTTP, then place it. 1. PUT the file to the minion's upload address, its MCP \
address with /upload in place of /mcp, sending the token your MCP connection sends, read from its variable by the \
shell, never printed: `curl --fail -T <local file> -H \"Authorization: Bearer $<the variable holding the token>\" \
https://<minion>:<port>/upload` (add `--cacert ~/kelpy-minion-ca.pem` when the minion uses its own CA, and \
`--ssl-no-revoke` on Windows). It answers JSON with the upload's id (`upload`), `size` and `sha256`. 2. Call \
`upload_file` with that id and the file's absolute `path` here: it is approved and placed like `write_file`, an \
existing file keeping its permissions, backed up first when at most 20 MiB; replacing a larger one, which cannot be \
undone, always asks. An upload is at most 2 GiB, kept 1 hour, used once; a client has at most 16 uploads and 4 GiB \
waiting or under way (an upload without Content-Length counts as 2 GiB until it ends). It is yours alone: send it \
from the computer your MCP client runs on, with the same token, as the minion knows a client by its address and \
token.";

/// How a minion's client's calls are approved, its conversation starting with `modes`.
fn minion_approvals(modes: Modes) -> String {
    let access = match modes.access {
        Access::None => "None",
        Access::ReadOnly => "Read-only",
        Access::Full => "Full",
    };
    let approval = match modes.approval {
        Approval::Ask => "Ask",
        Approval::Plan => "Plan",
        Approval::Auto => "Auto",
    };
    let mut text = format!(
        "Your calls show on this computer in a conversation of your own, \"Minion: <your client> at <your \
         address>\", whose System access and Approval mode the administrator there sets; a new one is {access} and \
         {approval}."
    );
    if modes.access != Access::Full {
        text.push_str(
            " While it is Read-only, only what changes nothing runs: for a change, give the exact commands or file \
             changes, or ask the administrator to switch that conversation to System access Full.",
        );
    } else if modes.approval == Approval::Auto {
        text.push_str(
            " In Auto, changes run without asking, except those that always ask and commands that look risky, such \
             as deleting files.",
        );
    }
    text.push(' ');
    text.push_str(MINION_APPROVALS);
    text
}

/// The most of the memory index a minion's clients are told when they connect: the rest is read with `read_memory`.
const MINION_INDEX: usize = 16 << 10;

/// What the model is told besides [`CHANGING`] in the Approval mode Plan.
pub(super) const PLANNING: &str = "The Approval mode is Plan: when a task needs changes, look first at what you \
need, then propose them all with `propose_plan`, each step as the exact call you will make. Once the administrator \
approves the plan, make the calls with the same arguments: they run without asking again. A change outside the plan \
asks on its own. Keep to the plan; when it must change, say why and propose a new one.";

/// What the model is told when it cannot look at the system, after saying why.
pub(super) const NOT_LOOKING: &str = "When something must be done or checked on the server, give the exact commands \
or file changes for the administrator to run, in order, and point out anything risky or irreversible before it. \
Prefer the distribution's own packages and tools. If something is unclear, ask.";

/// Whether the model may look at the system in a step, and if not, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Looking {
    Yes,
    /// The conversation's System access is None.
    NotAllowed,
    /// The model cannot call tools.
    Unsupported,
    /// The answer took all the steps it may.
    Exhausted,
}

/// How answers are written when the conversation's explanations are off, the default.
pub(super) const CONCISE: &str =
    "Be precise and concise: say in one short line what each step does, nothing more.";

/// How answers are written when the conversation's explanations are on: the answer stays as concise as without them,
/// and each step's explanation goes in a block that the Web UI shows apart: a tab of the command's code block it
/// follows, or a callout.
pub(super) const EXPLAINED: &str = "Keep the answer itself precise and concise, as for a specialist. After each step, \
and after any concept a non-specialist may not know, add its explanation in a fenced block with the language \
`explanation`, shown to the administrator apart from the answer. For a step with a command, put it right after the \
command's code block, with nothing between them: it becomes a tab of that block.

```explanation
What the step does and why, in plain words; what to expect to see; how to check that it worked.
```

Write the explanations in Markdown, without code blocks inside them, and define each technical term the first time \
you use it. Keep each one short and about its step. Stay focused on the task.";

/// What an interface receives while an answer is written.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatEvent {
    /// The user's message, as stored.
    User { message: Message },
    /// The answer as written so far: empty when it has just started, partial when following an answer under way.
    Started { message: Message },
    /// More text of the answer.
    Delta { text: String },
    /// An action of the answer, new or changed: waiting for approval, running, ended.
    Action { action: Box<Action> },
    /// The answer is over, as stored, with the reason if it did not complete.
    Done {
        message: Message,
        error: Option<String>,
        /// The last message the conversation's summary covers, if its older part is summarised for the model.
        summarised_through: Option<i64>,
        /// What the answer's last request took of the model's context window, if it got as far as a request.
        context: Option<ContextUse>,
    },
}

/// The current state of an answer, shared by everyone following it.
#[derive(Debug, Clone)]
struct AnswerState {
    message: Message,
    /// Why the answer ended early, once it has.
    error: Option<String>,
    /// The last message the conversation's summary covers.
    summarised_through: Option<i64>,
    /// What the answer's last request took of the model's context window, once known.
    context: Option<ContextUse>,
    /// Once the answer has ended: the answer going on after the administrator's messages sent meanwhile, if any.
    next: Option<Arc<Next>>,
}

/// The answer going on after one that ended for the administrator's messages sent meanwhile.
#[derive(Debug)]
struct Next {
    /// The administrator's messages, as stored.
    users: Vec<Message>,
    answer: watch::Receiver<AnswerState>,
}

/// A message of the administrator waiting for the answer being written in its conversation, as the interfaces show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedMessage {
    /// Its number among the messages that waited since Kelpy started.
    pub id: u64,
    /// Its text, as it will be stored: with a line for each image.
    pub content: String,
}

/// What became of a message sent.
pub enum Sent {
    /// It started an answer: its events, from the message as stored.
    Started(AnswerEvents),
    /// An answer is being written: the message waits for it, and is read at its next step.
    Queued(QueuedMessage),
}

#[cfg(test)]
impl Sent {
    /// The events of the answer the message started; panics if it was queued.
    pub(crate) fn started(self) -> AnswerEvents {
        match self {
            Self::Started(answer) => answer,
            Self::Queued(message) => panic!("queued, not started: {message:?}"),
        }
    }
}

/// A message waiting for the answer being written, prepared already; `guard` is kept until the answer takes it.
struct Queued {
    id: u64,
    outgoing: Outgoing,
    _guard: Box<dyn Send>,
}

impl Queued {
    fn shown(&self) -> QueuedMessage {
        QueuedMessage {
            id: self.id,
            content: self.outgoing.text.clone(),
        }
    }
}

/// The events of one answer for one interface, from where the answer is when following starts to its end, and on
/// through the answers that go on after the administrator's messages sent meanwhile.
///
/// Followers read the shared state of the answer instead of a queue of their own, so memory stays bounded by the
/// answer itself and a slow interface simply receives larger pieces of text.
pub struct AnswerEvents {
    /// The administrator's messages before the answer, to send first.
    users: VecDeque<Message>,
    answer: watch::Receiver<AnswerState>,
    sent: usize,
    /// The actions as last sent.
    seen: Vec<Action>,
    started: bool,
    done: bool,
}

impl AnswerEvents {
    fn new(users: Vec<Message>, answer: watch::Receiver<AnswerState>) -> Self {
        Self {
            users: users.into(),
            answer,
            sent: 0,
            seen: Vec::new(),
            started: false,
            done: false,
        }
    }

    /// The next event, or `None` after the [`ChatEvent::Done`] of the last answer.
    pub async fn next(&mut self) -> Option<ChatEvent> {
        loop {
            if let Some(message) = self.users.pop_front() {
                return Some(ChatEvent::User { message });
            }
            if self.done {
                return None;
            }
            {
                let state = self.answer.borrow_and_update();
                let content = &state.message.content;
                if !self.started {
                    self.started = true;
                    self.sent = content.len();
                    self.seen.clone_from(&state.message.actions);
                    return Some(ChatEvent::Started {
                        message: state.message.clone(),
                    });
                }
                // While streaming the content only grows, by whole strings: `sent` is always a char boundary.
                if content.len() > self.sent {
                    let text = content[self.sent..].to_owned();
                    self.sent = content.len();
                    return Some(ChatEvent::Delta { text });
                }
                // Actions are only added, and change in place.
                let actions = &state.message.actions;
                if let Some(index) =
                    (0..actions.len()).find(|&index| self.seen.get(index) != Some(&actions[index]))
                {
                    let action = actions[index].clone();
                    if index < self.seen.len() {
                        self.seen[index] = action.clone();
                    } else {
                        self.seen.push(action.clone());
                    }
                    return Some(ChatEvent::Action {
                        action: Box::new(action),
                    });
                }
                if state.message.status != Status::Streaming {
                    let done = ChatEvent::Done {
                        message: state.message.clone(),
                        error: state.error.clone(),
                        summarised_through: state.summarised_through,
                        context: state.context,
                    };
                    // Set with the end, never after: the answer goes on, or this was the last one.
                    let next = state.next.clone();
                    drop(state);
                    match next {
                        Some(next) => {
                            self.users = next.users.iter().cloned().collect();
                            self.answer = next.answer.clone();
                            (self.sent, self.started) = (0, false);
                            self.seen.clear();
                        }
                        None => self.done = true,
                    }
                    return Some(done);
                }
            }
            if self.answer.changed().await.is_err() {
                // The writer is gone without a final state: only a crash of its task can do that.
                self.done = true;
                let state = self.answer.borrow().clone();
                let mut message = state.message;
                message.status = Status::Interrupted;
                return Some(ChatEvent::Done {
                    message,
                    error: Some("the answer stopped unexpectedly".to_owned()),
                    summarised_through: state.summarised_through,
                    context: state.context,
                });
            }
        }
    }
}

/// The turns of every conversation: the answers being written, and where new ones may start.
pub(super) struct Turns {
    store: Storage,
    client: Provider,
    /// Where the answers run.
    tasks: TaskTracker,
    /// Where answers starting and ending are published.
    events: Events,
    pub(super) memory_index: PathBuf,
    /// Whether the memory is shared with the other administrators of this computer.
    memory_shared: bool,
    /// Where the files the administrator uploads are.
    uploads: PathBuf,
    /// Where an answer that failed, or that the provider ended early, is noted with why: `logs/provider.log`.
    provider_log: PathBuf,
    /// The tools the model may call, and where they run.
    tools: Tools,
    executor: Executor,
    /// What Kelpy left on the server, and the secrets of each conversation.
    server: Arc<Server>,
    /// Under one lock: starting an answer never interleaves with deleting its conversation or stopping Kelpy.
    pub(super) answers: Mutex<Answers>,
    /// The context windows learned while Kelpy runs.
    windows: Mutex<HashMap<WindowKey, u64>>,
    /// Whether each model can call tools, as learned while Kelpy runs.
    tool_support: Mutex<HashMap<WindowKey, bool>>,
    /// Whether each model can see images, as learned while Kelpy runs.
    vision: Mutex<HashMap<WindowKey, bool>>,
    /// The images of the administrator's messages, for the model.
    seen: Mutex<Seen>,
    /// Whether the administrator's next message is suggested after each answer.
    suggestions: AtomicBool,
    /// The suggestions being written: by conversation, their number and their stop signal.
    suggesting: Mutex<HashMap<i64, (u64, CancellationToken)>>,
    last_suggestion: AtomicU64,
}

/// A message of the administrator, as it is sent.
pub(super) struct Outgoing {
    /// Its text alone, as stored.
    pub(super) text: String,
    pub(super) title: String,
    /// Its images for a model that sees them, and the tokens they take.
    pub(super) images: Option<(Images, u64)>,
}

#[derive(Default)]
pub(super) struct Answers {
    stopping: bool,
    /// Conversations being deleted, from the start of the deletion to its end.
    pub(super) deleting: HashSet<i64>,
    pub(super) running: HashMap<i64, Running>,
    /// The administrator's operations under way, such as a Restore: by number, their conversation and the signal of
    /// their end.
    operations: HashMap<u64, (i64, CancellationToken)>,
    last_operation: u64,
    /// The number of the last answer registered, and of the last message queued.
    last_answer: u64,
    last_queued: u64,
}

/// An answer being written, with those going on after it: `number` tells it from the next one registered in its
/// conversation, `stop` asks it to end, `done` fires once it has ended and been saved, `answer` is its current state,
/// once the turn is stored, `questions` are its actions waiting for a decision, `halts` stop its actions running, and
/// `queue` holds the messages sent meanwhile, oldest first.
#[derive(Default)]
pub(super) struct Running {
    number: u64,
    stop: CancellationToken,
    pub(super) done: CancellationToken,
    answer: Option<watch::Receiver<AnswerState>>,
    /// The administrator's messages the followed answer goes on after, sent while the one before it was written:
    /// an interface that follows it from there shows them first.
    users: Vec<Message>,
    questions: HashMap<i64, Question>,
    halts: HashMap<i64, CancellationToken>,
    queue: VecDeque<Queued>,
    /// Whose calls these are, when not the model's: a minion's client. Its notes in the memory say so.
    author: Option<String>,
    /// That client's Full trust, read as each of its calls is decided: on, the call runs without asking.
    trusted: Option<Arc<AtomicBool>>,
}

impl Running {
    /// Asks the answer to stop, and returns the signal of its end.
    fn ask_to_stop(&self) -> CancellationToken {
        self.stop.cancel();
        self.done.clone()
    }
}

/// An answer registered in its conversation. Dropping it (once the answer has ended, or when its start failed or
/// its task panicked) unregisters the answer, unless [`Turns::finish`] did already, and signals its end, so the
/// conversation is never left busy.
struct Registered {
    turns: Arc<Turns>,
    session_id: i64,
    number: u64,
    done: CancellationToken,
}

impl Drop for Registered {
    fn drop(&mut self) {
        let mut answers = lock(&self.turns.answers);
        // Not the next answer, registered once this one was finished.
        if answers
            .running
            .get(&self.session_id)
            .is_some_and(|running| running.number == self.number)
        {
            answers.running.remove(&self.session_id);
        }
        drop(answers);
        self.done.cancel();
    }
}

/// What follows an answer that ended.
enum Then {
    /// The messages sent meanwhile: a new answer goes on after them.
    Continue(Vec<Queued>),
    /// Nothing: the answer is unregistered, and the messages that waited go back to the administrator.
    End(Vec<Queued>),
}

/// How an answer ends: its status, why it did not complete, and what its last request took (the tokens Kelpy
/// estimated, and those the provider counted).
struct Ending {
    status: Status,
    error: Option<String>,
    usage: Option<(u64, Option<u64>)>,
}

/// How the last answer of a turn ended, and the messages left waiting, which go back to the administrator.
struct Ended {
    state: AnswerState,
    returned: Vec<QueuedMessage>,
}

/// An operation of the administrator admitted in its conversation. Dropping it, once the operation has ended,
/// unregisters it and signals its end to whoever waits: stopping Kelpy, deleting the conversation.
pub(super) struct Operating {
    turns: Arc<Turns>,
    number: u64,
    done: CancellationToken,
}

impl Drop for Operating {
    fn drop(&mut self) {
        lock(&self.turns.answers).operations.remove(&self.number);
        self.done.cancel();
    }
}

/// A conversation being deleted: no answer can start in it until this is dropped, when the deletion has ended or
/// was abandoned (its request cancelled, or the wait for the answer timed out).
pub(super) struct Deletion<'a> {
    turns: &'a Turns,
    session_id: i64,
}

impl Drop for Deletion<'_> {
    fn drop(&mut self) {
        lock(&self.turns.answers).deleting.remove(&self.session_id);
    }
}

impl Turns {
    /// The account actions run as.
    pub(super) fn account(&self) -> &Account {
        self.executor.account()
    }

    /// Turns stored in `store`, answered through `client`, run in `tasks` and published to `events`, with the memory
    /// and the uploads of `home`. The model looks at the system through `executor`; what its changes leave is
    /// recorded by `server`.
    pub(super) fn new(
        store: Storage,
        client: Provider,
        tasks: TaskTracker,
        events: Events,
        home: &Home,
        executor: Executor,
        server: Arc<Server>,
    ) -> Self {
        Self {
            store,
            client,
            tasks,
            events,
            memory_index: home.memory_dir().join("MEMORY.md"),
            memory_shared: home.shares_memory(),
            uploads: home.uploads_dir(),
            provider_log: home.logs_dir().join("provider.log"),
            tools: Tools::new(executor.os()),
            executor,
            server,
            answers: Mutex::new(Answers::default()),
            windows: Mutex::new(HashMap::new()),
            tool_support: Mutex::new(HashMap::new()),
            vision: Mutex::new(HashMap::new()),
            seen: Mutex::new(Seen::default()),
            suggestions: AtomicBool::new(false),
            suggesting: Mutex::new(HashMap::new()),
            last_suggestion: AtomicU64::new(0),
        }
    }

    pub(super) fn is_running(&self, session_id: i64) -> bool {
        lock(&self.answers).running.contains_key(&session_id)
    }

    /// The conversations with an action waiting for approval, in order.
    pub(super) fn waiting(&self) -> Vec<i64> {
        let mut waiting: Vec<i64> = lock(&self.answers)
            .running
            .iter()
            .filter(|(_, running)| !running.questions.is_empty())
            .map(|(&session_id, _)| session_id)
            .collect();
        waiting.sort_unstable();
        waiting
    }

    pub(super) fn cancel(&self, session_id: i64) -> bool {
        lock(&self.answers)
            .running
            .get(&session_id)
            .map(Running::ask_to_stop)
            .is_some()
    }

    /// Refuses new answers and operations from now on and stops every answer being written. This happens at once,
    /// when called; the returned future then waits, up to `limit`, until the answers are saved and the operations
    /// under way have ended, and tells whether all have.
    pub(super) fn stop_all(&self, limit: Duration) -> impl Future<Output = bool> + use<> {
        self.stop_all_suggestions();
        let ends: Vec<CancellationToken> = {
            let mut answers = lock(&self.answers);
            answers.stopping = true;
            let operations: Vec<CancellationToken> = answers
                .operations
                .values()
                .map(|(_, done)| done.clone())
                .collect();
            answers
                .running
                .values()
                .map(Running::ask_to_stop)
                .chain(operations)
                .collect()
        };
        async move {
            let all_ended = async {
                for end in &ends {
                    end.cancelled().await;
                }
            };
            tokio::time::timeout(limit, all_ended).await.is_ok()
        }
    }

    pub(super) fn follow(&self, session_id: i64) -> Option<AnswerEvents> {
        let answers = lock(&self.answers);
        let running = answers.running.get(&session_id)?;
        Some(AnswerEvents::new(
            running.users.clone(),
            running.answer.clone()?,
        ))
    }

    /// The messages waiting for the answer being written in a conversation, oldest first.
    pub(super) fn queued(&self, session_id: i64) -> Vec<QueuedMessage> {
        lock(&self.answers)
            .running
            .get(&session_id)
            .map_or_else(Vec::new, |running| {
                running.queue.iter().map(Queued::shown).collect()
            })
    }

    /// Takes back message `id`, waiting in a conversation: it is not sent. Returns it, to give back to the
    /// administrator.
    pub(super) fn unqueue(&self, session_id: i64, id: u64) -> Result<QueuedMessage, AgentError> {
        let (taken, queued) = {
            let mut answers = lock(&self.answers);
            let queue = &mut answers
                .running
                .get_mut(&session_id)
                .ok_or(AgentError::NotQueued)?
                .queue;
            let index = queue
                .iter()
                .position(|queued| queued.id == id)
                .ok_or(AgentError::NotQueued)?;
            let taken = queue.remove(index).ok_or(AgentError::NotQueued)?;
            (taken.shown(), queue.iter().map(Queued::shown).collect())
        };
        self.queue_changed(session_id, queued, vec![taken.clone()]);
        Ok(taken)
    }

    /// Tells the interfaces which messages wait in a conversation now, and which were `returned` to the administrator.
    fn queue_changed(
        &self,
        session_id: i64,
        queued: Vec<QueuedMessage>,
        returned: Vec<QueuedMessage>,
    ) {
        self.events.publish(Event::QueueChanged {
            session_id,
            queued,
            returned,
        });
    }

    /// The messages sent since answer `number` of a conversation last took them.
    fn take_queued(&self, session_id: i64, number: u64) -> Vec<Queued> {
        lock(&self.answers)
            .running
            .get_mut(&session_id)
            .filter(|running| running.number == number)
            .map_or_else(Vec::new, |running| running.queue.drain(..).collect())
    }

    /// Answer `number` of a conversation ended, `answered` if the model finished it: the messages sent meanwhile go
    /// on after it, if it was. Otherwise it is unregistered at once, in the same critical section that would queue a
    /// message, so that none waits for an answer that will not take it.
    fn finish(&self, session_id: i64, number: u64, answered: bool) -> Then {
        let mut answers = lock(&self.answers);
        let Some(running) = answers
            .running
            .get_mut(&session_id)
            .filter(|running| running.number == number)
        else {
            return Then::End(Vec::new());
        };
        let queue: Vec<Queued> = running.queue.drain(..).collect();
        if answered && !queue.is_empty() {
            return Then::Continue(queue);
        }
        if let Some(running) = answers.running.remove(&session_id) {
            running.done.cancel();
        }
        Then::End(queue)
    }

    /// Marks a conversation as being deleted and stops its answer, in one critical section. Returns the mark and the
    /// signals of the end of its answer, if one was being written, and of its operations under way.
    pub(super) fn begin_deletion(
        &self,
        session_id: i64,
    ) -> Result<(Deletion<'_>, Vec<CancellationToken>), AgentError> {
        let mut answers = lock(&self.answers);
        if !answers.deleting.insert(session_id) {
            return Err(AgentError::Deleting);
        }
        lock(&self.seen).forget(session_id);
        self.stop_suggesting(session_id);
        let operations: Vec<CancellationToken> = answers
            .operations
            .values()
            .filter(|(session, _)| *session == session_id)
            .map(|(_, done)| done.clone())
            .collect();
        let ends = answers
            .running
            .get(&session_id)
            .map(Running::ask_to_stop)
            .into_iter()
            .chain(operations)
            .collect();
        let deletion = Deletion {
            turns: self,
            session_id,
        };
        Ok((deletion, ends))
    }

    /// Admits an operation of the administrator in a conversation, unless Kelpy is stopping or the conversation is
    /// being deleted: both then wait for it, until the returned [`Operating`] is dropped.
    pub(super) fn admit(self: &Arc<Self>, session_id: i64) -> Result<Operating, AgentError> {
        let mut answers = lock(&self.answers);
        if answers.stopping {
            return Err(AgentError::Stopping);
        }
        if answers.deleting.contains(&session_id) {
            return Err(AgentError::Deleting);
        }
        answers.last_operation += 1;
        let number = answers.last_operation;
        let done = CancellationToken::new();
        answers
            .operations
            .insert(number, (session_id, done.clone()));
        Ok(Operating {
            turns: Arc::clone(self),
            number,
            done,
        })
    }

    /// Sends the message `outgoing` with `settings`: it starts an answer, or waits for the one being written. `guard`
    /// is kept alive until the answer to the message ends, or until the message goes back to the administrator.
    ///
    /// Starting an answer, the conversation is busy from the start of the message's preparation, which stops as the
    /// answer does: then nothing is stored. While an answer is written, the message is prepared at once, then queued.
    pub(super) async fn send(
        self: &Arc<Self>,
        session_id: i64,
        outgoing: impl Future<Output = Result<Outgoing, AgentError>> + Send + 'static,
        settings: Settings,
        guard: impl Send + 'static,
    ) -> Result<Sent, AgentError> {
        let registered = self.register(&mut lock(&self.answers), session_id);
        match registered {
            Ok(registered) => {
                return self
                    .start(registered, outgoing, settings, guard)
                    .await
                    .map(Sent::Started);
            }
            Err(AgentError::Busy) => {}
            Err(error) => return Err(error),
        }
        let outgoing = outgoing.await?;
        let guard: Box<dyn Send> = Box::new(guard);
        let registered = {
            let mut answers = lock(&self.answers);
            match self.register(&mut answers, session_id) {
                Err(AgentError::Busy) => {
                    answers.last_queued += 1;
                    let id = answers.last_queued;
                    let queue = &mut answers
                        .running
                        .get_mut(&session_id)
                        .ok_or(AgentError::NotStarted)?
                        .queue;
                    if queue.len() >= MAX_QUEUED {
                        return Err(AgentError::Invalid(format!(
                            "{MAX_QUEUED} messages are already waiting for this answer"
                        )));
                    }
                    queue.push_back(Queued {
                        id,
                        outgoing,
                        _guard: guard,
                    });
                    let queued: Vec<QueuedMessage> = queue.iter().map(Queued::shown).collect();
                    drop(answers);
                    let shown = queued[queued.len() - 1].clone();
                    self.queue_changed(session_id, queued, Vec::new());
                    return Ok(Sent::Queued(shown));
                }
                registered => registered?,
            }
        };
        // The answer ended while the message was prepared: the message starts the next one.
        self.start(
            registered,
            std::future::ready(Ok(outgoing)),
            settings,
            guard,
        )
        .await
        .map(Sent::Started)
    }

    /// Prepares the message, `outgoing`, stores it and starts its answer, `registered` already, with `settings`,
    /// keeping its images for the model. `guard` is kept alive until the answer ends.
    async fn start(
        self: &Arc<Self>,
        (stop, registered): (CancellationToken, Registered),
        outgoing: impl Future<Output = Result<Outgoing, AgentError>> + Send + 'static,
        settings: Settings,
        guard: impl Send + 'static,
    ) -> Result<AnswerEvents, AgentError> {
        let session_id = registered.session_id;
        // From here the answer has one owner, a task of its own: a caller that stops waiting cancels nothing, the
        // turn is stored and answered all the same, and the conversation is freed however the task ends.
        let (started, start) = oneshot::channel();
        let turns = Arc::clone(self);
        self.tasks.spawn(async move {
            let prepared = tokio::select! {
                biased;
                () = stop.cancelled() => Err(turns.why_stopped(session_id)),
                prepared = outgoing => prepared,
            };
            // Not started: the messages sent meanwhile go back to the administrator.
            let give_back = || {
                if let Then::End(queued) = turns.finish(session_id, registered.number, false)
                    && !queued.is_empty()
                {
                    let returned = queued.iter().map(Queued::shown).collect();
                    turns.queue_changed(session_id, Vec::new(), returned);
                }
            };
            let outgoing = match prepared {
                Ok(outgoing) => outgoing,
                Err(error) => {
                    give_back();
                    let _ = started.send(Err(error));
                    return;
                }
            };
            let Outgoing {
                text,
                title,
                images,
            } = outgoing;
            let model = settings.model.clone();
            let suggesting = settings.clone();
            let turn = match turns
                .store
                .call(move |store| store.start_turn(session_id, &text, &title, &model))
                .await
            {
                Ok(turn) => turn,
                Err(error) => {
                    give_back();
                    let _ = started.send(Err(error.into()));
                    return;
                }
            };
            if let Some((images, tokens)) = images {
                lock(&turns.seen).keep(session_id, turn.user.id, images, tokens);
            }
            let (answer, follower) = watch::channel(AnswerState {
                message: turn.answer,
                error: None,
                summarised_through: turn.summary.as_ref().map(|summary| summary.through),
                context: None,
                next: None,
            });
            if let Some(running) = lock(&turns.answers).running.get_mut(&session_id) {
                running.answer = Some(follower.clone());
            }
            turns.events.publish(Event::SessionChanged {
                session: turn.session.clone(),
            });
            turns.events.publish(Event::AnswerStarted {
                session_id,
                user: turn.user.clone(),
                answer: follower.borrow().message.clone(),
            });
            // The caller may have stopped waiting: the answer can still be followed with `follow`.
            let _ = started.send(Ok(AnswerEvents::new(vec![turn.user], follower)));
            let Ended { state, returned } = turns
                .write_answer(
                    settings,
                    turn.session,
                    turn.history,
                    turn.administrator,
                    turn.summary,
                    answer,
                    stop,
                    &registered,
                )
                .await;
            // Unregistered already, before the end was shown: an interface told that the answer ended may send the
            // next message at once.
            drop(registered);
            let (after, completed) = (state.message.id, state.error.is_none());
            turns.events.publish(Event::AnswerEnded {
                session_id,
                message: state.message,
                error: state.error,
                summarised_through: state.summarised_through,
                context: state.context,
            });
            if !returned.is_empty() {
                turns.queue_changed(session_id, Vec::new(), returned);
            }
            // Only after an answer that completed: one stopped or failed is followed by the administrator's own call.
            // The answer is over for whoever waits on `guard`, such as the idle stop: the suggestion is not work.
            drop(guard);
            if completed {
                turns.suggest(suggesting, session_id, after).await;
            }
        });
        start.await.unwrap_or(Err(AgentError::NotStarted))
    }

    /// Why an answer was stopped before its message was stored: Kelpy stopping, the conversation deleted, or the
    /// administrator.
    fn why_stopped(&self, session_id: i64) -> AgentError {
        let answers = lock(&self.answers);
        if answers.stopping {
            AgentError::Stopping
        } else if answers.deleting.contains(&session_id) {
            AgentError::Deleting
        } else {
            AgentError::Stopped
        }
    }

    /// Registers a new answer for a conversation in `answers`, locked, unless Kelpy is stopping, the conversation is
    /// being deleted or an answer is already being written in it ([`AgentError::Busy`]).
    fn register(
        self: &Arc<Self>,
        answers: &mut Answers,
        session_id: i64,
    ) -> Result<(CancellationToken, Registered), AgentError> {
        if answers.stopping {
            return Err(AgentError::Stopping);
        }
        if answers.deleting.contains(&session_id) {
            return Err(AgentError::Deleting);
        }
        if answers.running.contains_key(&session_id) {
            return Err(AgentError::Busy);
        }
        self.stop_suggesting(session_id);
        answers.last_answer += 1;
        let running = Running {
            number: answers.last_answer,
            ..Running::default()
        };
        let registered = Registered {
            turns: Arc::clone(self),
            session_id,
            number: running.number,
            done: running.done.clone(),
        };
        let stop = running.stop.clone();
        answers.running.insert(session_id, running);
        Ok((stop, registered))
    }

    /// Writes the answer to the conversation `history`, whose older part `summary` may already summarise, in steps
    /// (see the module's description). Each step follows the conversation's `session` modes as they are then: the
    /// administrator may change them meanwhile. The answer as it is so far joins `history` for each step, in place of
    /// the previous step's copy: the rest is never copied again. The operations the `administrator` asked for are
    /// told to the model with the messages that follow them.
    ///
    /// Before each step after the first, and once the model has answered, the messages sent meanwhile are taken: the
    /// answer ends there and a new one goes on after them, as [`Turns::steer`] says. Returns how the last answer
    /// ended, `registered` unregistered already, and the messages left waiting, which go back to the administrator.
    #[allow(clippy::too_many_arguments)]
    async fn write_answer(
        &self,
        settings: Settings,
        mut session: Session,
        mut history: Vec<Message>,
        mut administrator: Vec<Action>,
        mut summary: Option<Summary>,
        mut answer: watch::Sender<AnswerState>,
        stop: CancellationToken,
        registered: &Registered,
    ) -> Ended {
        let session_id = session.id;
        let mut partial = PartialSave::new(&self.store, answer.borrow().message.id);
        let mut saved_at = Instant::now();
        // Cancelled by the first piece that would take the answer past its limit; that piece is left out.
        let full = CancellationToken::new();
        // Whether the model sees images is asked only when there are images to show it.
        let with_images = lock(&self.seen).has(session_id);
        // Stopped meanwhile, neither matters: the loop below ends at once.
        let (window, mut tools_supported, mut sees_images) = tokio::select! {
            known = async {
                tokio::join!(
                    self.window(&settings),
                    self.supports_tools(&settings),
                    async { with_images && self.sees_images(&settings).await },
                )
            } => known,
            () = stop.cancelled() => (0, false, false),
        };
        let mut budget = Budget::new(window, context::correction(&history, &settings.model));
        let mut asked = history.len();
        let memory = self.memory().await;
        // What changed on the server outside Kelpy, checked again if it was not lately.
        if session.access != Access::None {
            let _ = self.server.check(false).await;
        }
        let differences = if session.access == Access::None {
            None
        } else {
            self.server.notes().await
        };
        let secrets = self.server.secrets_note().await;
        // The tools that look with System access Read-only; with Full also those that change, and propose_plan in
        // the Approval mode Plan.
        let specs = |kind: ToolKind| -> Vec<ToolSpec> {
            self.tools
                .list()
                .into_iter()
                .filter(|tool| tool.kind == kind)
                .map(|tool| ToolSpec {
                    name: tool.name.to_owned(),
                    description: tool.description,
                    parameters: tool.parameters,
                })
                .collect()
        };
        let reading = specs(ToolKind::Looks);
        let every = [reading.clone(), specs(ToolKind::Changes)].concat();
        let planning = [every.clone(), specs(ToolKind::Plans)].concat();
        let size = |tools: &[ToolSpec]| {
            tools
                .iter()
                .map(|tool| {
                    context::estimate(&tool.description)
                        + context::estimate(&tool.parameters.to_string())
                })
                .sum::<u64>()
        };
        // What the model wrote besides text with the calls of each step, by answer and step, to give back with them.
        let mut replays: HashMap<(i64, u32), Vec<Value>> = HashMap::new();
        let mut replays_size = 0;
        let (mut step, mut retries) = (0, 0);
        // Messages taken that could not be stored: they go back to the administrator.
        let mut unsent = Vec::new();
        loop {
            // How the steps ended, and the estimated tokens of the last request.
            let (end, estimate) = 'steps: loop {
                // The messages sent since the last step: the answer ends here, and the next one reads them.
                if step > 0 && !stop.is_cancelled() {
                    let queued = self.take_queued(session_id, registered.number);
                    if !queued.is_empty() {
                        let ending = Ending {
                            status: Status::Complete,
                            error: None,
                            usage: None,
                        };
                        let thread = (&mut history, &mut asked, &mut administrator);
                        if let Err((problem, queued)) = self
                            .steer(
                                &mut answer,
                                &ending,
                                queued,
                                &settings,
                                thread,
                                summary.as_ref(),
                                budget,
                            )
                            .await
                        {
                            unsent = queued;
                            break (End::Failed(problem), 0);
                        }
                        partial = PartialSave::new(&self.store, answer.borrow().message.id);
                        (step, retries) = (0, 0);
                        sees_images =
                            sees_images || self.sees_new_images(session_id, &settings).await;
                    }
                }
                // Its modes may have changed. Unread, they are not assumed: the answer ends.
                session = match self
                    .store
                    .call(move |store| store.session(session_id))
                    .await
                {
                    Ok(session) => session,
                    Err(error) => {
                        let problem = format!("the conversation could not be read: {error}");
                        break (End::Failed(problem), 0);
                    }
                };
                let looking = if session.access == Access::None {
                    Looking::NotAllowed
                } else if !tools_supported {
                    Looking::Unsupported
                } else if step >= MAX_STEPS {
                    Looking::Exhausted
                } else {
                    Looking::Yes
                };
                let offered: &[ToolSpec] = match (looking, session.access, session.approval) {
                    (Looking::Yes, Access::Full, Approval::Plan) => &planning,
                    (Looking::Yes, Access::Full, _) => &every,
                    (Looking::Yes, _, _) => &reading,
                    _ => &[],
                };
                let modes = Modes {
                    explanations: session.explanations,
                    access: session.access,
                    approval: session.approval,
                };
                let mut instructions =
                    instructions(modes, looking, self.executor.account(), memory.as_deref());
                instructions.push_str("\n\n");
                instructions.push_str(&secrets);
                instructions.push_str(&format!(
                "\n\n## Files\n\nThe files the administrator uploads are in {}, readable by Kelpy's account only: \
                 their paths appear in the administrator's messages, and Files in the top bar lists them. Read them \
                 where they are; copy one where a service needs it. An image the administrator attaches shows in \
                 the message with its line, \"[Image: …]\": you see it, unless this model cannot see images; then \
                 the message holds the text read from it by OCR, which may misread some characters, such as 0 \
                 for o. That is all there is of it for you: the tools cannot read images, so do not open its \
                 file.",
                self.uploads.display()
            ));
                if let Some(differences) = differences.as_deref() {
                    instructions.push_str("\n\n");
                    instructions.push_str(differences);
                }
                history.truncate(asked);
                let current = answer.borrow().message.clone();
                if !current.content.is_empty() || !current.actions.is_empty() {
                    history.push(current);
                }
                // The images kept for the model, if it sees them: the latest, within half its window.
                let (shown, images_size) = if sees_images {
                    lock(&self.seen).of(session.id, budget.window / 2)
                } else {
                    (HashMap::new(), 0)
                };
                // The tools offered, what goes back with the calls of this answer and the images, beside its messages.
                let reserved = size(offered) + replays_size + images_size;
                let fitted = tokio::select! {
                    biased;
                    () = stop.cancelled() => break (End::Stopped, 0),
                    fitted = self.fit(&settings, &instructions, reserved, &mut summary, &history, budget) => fitted,
                };
                let messages = chat_messages(fitted.messages, &replays, &administrator, &shown);
                let request = ChatRequest {
                    system: &fitted.system,
                    messages: &messages,
                    tools: offered,
                };
                // Text after actions starts a paragraph of its own.
                let step_start = answer.borrow().message.content.len();
                let mut separated = step_start == 0;
                let on_text = |piece: &str| {
                    let separator = if separated { "" } else { "\n\n" };
                    if full.is_cancelled()
                        || answer.borrow().message.content.len() + separator.len() + piece.len()
                            > MAX_ANSWER
                    {
                        full.cancel();
                        return;
                    }
                    answer.send_modify(|state| {
                        state.message.content.push_str(separator);
                        state.message.content.push_str(piece);
                    });
                    separated = true;
                    if saved_at.elapsed() >= SAVE_EVERY {
                        // Best effort, against a crash: the final save below, sent after it, is the one that counts.
                        partial.save(answer.borrow().message.content.clone());
                        saved_at = Instant::now();
                    }
                };
                let result = tokio::select! {
                    result = self.client.stream(&settings, &request, on_text) => Some(result),
                    () = stop.cancelled() => None,
                    () = full.cancelled() => None,
                };
                match result {
                    None => break (End::Stopped, fitted.estimate),
                    // The window was smaller than Kelpy knew: it is remembered smaller, and the conversation fitted again.
                    Some(Err(error))
                        if error.is_context_overflow()
                            && retries < OVERFLOW_RETRIES
                            && answer.borrow().message.content.len() == step_start =>
                    {
                        retries += 1;
                        budget = budget.shrunk();
                        lock(&self.windows).insert(window_key(&settings), budget.window);
                    }
                    Some(Err(error)) => break (End::Failed(error.to_string()), fitted.estimate),
                    Some(Ok(outcome)) => {
                        if outcome.tools_refused {
                            tools_supported = false;
                            lock(&self.tool_support).insert(window_key(&settings), false);
                        }
                        if outcome.images_refused {
                            sees_images = false;
                            lock(&self.vision).insert(window_key(&settings), false);
                        }
                        if outcome.calls.is_empty() || offered.is_empty() {
                            break (End::Answered(outcome), fitted.estimate);
                        }
                        let (id, position) = {
                            let current = answer.borrow();
                            (current.message.id, current.message.content.len())
                        };
                        for call in &outcome.calls {
                            if let Err(end) = self
                                .act(call, step, position, session_id, &answer, &stop)
                                .await
                            {
                                break 'steps (end, fitted.estimate);
                            }
                        }
                        replays_size += outcome
                            .replay
                            .iter()
                            .map(|block| context::estimate(&block.to_string()))
                            .sum::<u64>();
                        replays.insert((id, step), outcome.replay);
                        step += 1;
                        retries = 0;
                    }
                }
            };
            let mut ending = self
                .save_end(&answer, &end, estimate, full.is_cancelled())
                .await;
            let answered = matches!(end, End::Answered(_))
                && ending.status != Status::Failed
                && !stop.is_cancelled();
            let mut returned = std::mem::take(&mut unsent);
            match self.finish(session_id, registered.number, answered) {
                Then::Continue(queued) => {
                    let thread = (&mut history, &mut asked, &mut administrator);
                    match self
                        .steer(
                            &mut answer,
                            &ending,
                            queued,
                            &settings,
                            thread,
                            summary.as_ref(),
                            budget,
                        )
                        .await
                    {
                        Ok(()) => {
                            partial = PartialSave::new(&self.store, answer.borrow().message.id);
                            (step, retries) = (0, 0);
                            sees_images =
                                sees_images || self.sees_new_images(session_id, &settings).await;
                            continue;
                        }
                        Err((problem, queued)) => {
                            ending.error.get_or_insert(problem);
                            returned.extend(queued);
                            if let Then::End(rest) =
                                self.finish(session_id, registered.number, false)
                            {
                                returned.extend(rest);
                            }
                        }
                    }
                }
                Then::End(rest) => returned.extend(rest),
            }
            Self::close(&answer, &ending, summary.as_ref(), budget, None);
            let state = answer.borrow().clone();
            return Ended {
                state,
                returned: returned.iter().map(Queued::shown).collect(),
            };
        }
    }

    /// Whether the model sees the images of messages taken after the answer began, when it had none to show then.
    async fn sees_new_images(&self, session_id: i64, settings: &Settings) -> bool {
        lock(&self.seen).has(session_id) && self.sees_images(settings).await
    }

    /// Ends `answer` as `ending` says, and goes on with a new answer after the `queued` messages, with `settings`:
    /// in one transaction, the answer is saved as far as it got, the messages after it and the new answer, empty.
    /// The messages' images are kept for the model; whoever follows the answer goes on with the new one. The
    /// model's `thread` (the conversation, how much of it was asked before the answer, the administrator's
    /// operations) goes on after the messages. Fails with the problem, and the messages, if they could not be stored:
    /// then nothing changed.
    #[allow(clippy::too_many_arguments)]
    async fn steer(
        &self,
        answer: &mut watch::Sender<AnswerState>,
        ending: &Ending,
        queued: Vec<Queued>,
        settings: &Settings,
        (history, asked, administrator): (&mut Vec<Message>, &mut usize, &mut Vec<Action>),
        summary: Option<&Summary>,
        budget: Budget,
    ) -> Result<(), (String, Vec<Queued>)> {
        let (session_id, id, content) = {
            let current = answer.borrow();
            let message = &current.message;
            (message.session_id, message.id, message.content.clone())
        };
        let texts: Vec<String> = queued
            .iter()
            .map(|queued| queued.outgoing.text.clone())
            .collect();
        let (status, model) = (ending.status, settings.model.clone());
        let continued = self
            .store
            .call(move |store| {
                let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
                store.continue_turn(session_id, (id, &content, status), &texts, &model)
            })
            .await;
        let continued = match continued {
            Ok(continued) => continued,
            Err(error) => {
                let problem = format!("the messages sent meanwhile could not be stored: {error}");
                return Err((problem, queued));
            }
        };
        for (queued, user) in queued.into_iter().zip(&continued.users) {
            if let Some((images, tokens)) = queued.outgoing.images {
                lock(&self.seen).keep(session_id, user.id, images, tokens);
            }
        }
        let (next, follower) = watch::channel(AnswerState {
            message: continued.answer,
            error: None,
            summarised_through: summary.map(|summary| summary.through),
            context: None,
            next: None,
        });
        if let Some(running) = lock(&self.answers).running.get_mut(&session_id) {
            running.answer = Some(follower.clone());
            running.users.clone_from(&continued.users);
        }
        let then = Next {
            users: continued.users.clone(),
            answer: follower,
        };
        Self::close(answer, ending, summary, budget, Some(Arc::new(then)));
        history.truncate(*asked);
        history.push(answer.borrow().message.clone());
        history.extend(continued.users);
        *asked = history.len();
        *administrator = continued.administrator;
        *answer = next;
        self.events.publish(Event::SessionChanged {
            session: continued.session,
        });
        self.queue_changed(session_id, self.queued(session_id), Vec::new());
        Ok(())
    }

    /// Saves the answer as the steps `end`ed, its last request estimated at `estimate` tokens, `full` if it reached
    /// its limit. What the interfaces are told is what was stored: a failed save is reported, never hidden.
    async fn save_end(
        &self,
        answer: &watch::Sender<AnswerState>,
        end: &End,
        estimate: u64,
        full: bool,
    ) -> Ending {
        let (status, error) = match end {
            End::Stopped if full => (
                Status::Interrupted,
                Some(format!(
                    "the answer reached Kelpy's limit of {} MiB",
                    MAX_ANSWER >> 20
                )),
            ),
            End::Stopped => (Status::Interrupted, Some("stopped".to_owned())),
            End::Failed(error) => (Status::Failed, Some(error.clone())),
            End::Answered(Outcome { stop, .. }) => match stop {
                StopReason::Complete | StopReason::Other(_) => (Status::Complete, None),
                StopReason::TooLong => (
                    Status::Interrupted,
                    Some("the answer reached the length limit".to_owned()),
                ),
                StopReason::Incomplete(reason) => (
                    Status::Interrupted,
                    Some(format!("the provider ended the answer early ({reason})")),
                ),
                StopReason::Refused => (
                    Status::Refused,
                    Some("the model declined to answer".to_owned()),
                ),
            },
        };
        let input_tokens = match end {
            End::Answered(Outcome { input_tokens, .. }) => *input_tokens,
            _ => None,
        };
        let (id, session_id, model, content) = {
            let current = answer.borrow();
            let message = &current.message;
            (
                message.id,
                message.session_id,
                message.model.clone(),
                message.content.clone(),
            )
        };
        if model.as_deref() != Some(minion::MINION_MODEL)
            && matches!(
                end,
                End::Failed(_)
                    | End::Answered(Outcome {
                        stop: StopReason::Incomplete(_),
                        ..
                    })
            )
            && let Some(error) = &error
        {
            self.note_provider_end(session_id, id, model.as_deref(), status, error);
        }
        let ending = error.clone();
        let saved = self
            .store
            .call(move |store| {
                store.end_message(id, &content, status, ending.as_deref())?;
                if estimate > 0 {
                    store.set_usage(id, estimate, input_tokens)?;
                }
                Ok(())
            })
            .await;
        match saved {
            Ok(()) => Ending {
                status,
                error,
                usage: (estimate > 0).then_some((estimate, input_tokens)),
            },
            Err(save) => Ending {
                status: Status::Failed,
                error: Some(format!("the answer could not be saved: {save}")),
                usage: None,
            },
        }
    }

    /// One line in `logs/provider.log` for an answer that failed or that the provider ended early, with why: the
    /// interfaces show it too, but this stays when nobody was looking. Best effort, as a full disk must not stop the
    /// answer from being saved.
    fn note_provider_end(
        &self,
        session_id: i64,
        id: i64,
        model: Option<&str>,
        status: Status,
        why: &str,
    ) {
        let line = format!(
            "{} conversation {session_id}, answer {id}, model {}: {}: {}\n",
            utc(unix_now()),
            model.unwrap_or("unknown"),
            match status {
                Status::Failed => "failed",
                Status::Refused => "declined",
                _ => "ended early",
            },
            why.replace(['\r', '\n'], " "),
        );
        if let Some(folder) = self.provider_log.parent() {
            let _ = std::fs::create_dir_all(folder);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.provider_log)
        {
            let _ = std::io::Write::write_all(&mut file, line.as_bytes());
        }
    }

    /// Shows `answer` ended as `ending` says, to whoever follows it, with the `next` answer going on after it.
    fn close(
        answer: &watch::Sender<AnswerState>,
        ending: &Ending,
        summary: Option<&Summary>,
        budget: Budget,
        next: Option<Arc<Next>>,
    ) {
        answer.send_modify(|state| {
            state.message.status = ending.status;
            state.message.ending.clone_from(&ending.error);
            state.summarised_through = summary.map(|summary| summary.through);
            if let Some((estimate, input_tokens)) = ending.usage {
                state.message.context_estimate = Some(estimate);
                state.message.input_tokens = input_tokens;
                state.context = Some(ContextUse {
                    used: input_tokens.unwrap_or_else(|| budget.counted(estimate)),
                    window: budget.window,
                });
            }
            state.error.clone_from(&ending.error);
            state.next = next;
        });
    }

    /// What a minion's clients are told when they connect (Minion mode): this computer and the account commands run
    /// as, how their calls are approved, how to work as Kelpy's model is told, Kelpy's memory index, and what was
    /// changed outside Kelpy. Their conversations start with `modes`.
    pub(super) async fn minion_guide(&self, modes: Modes) -> String {
        let account = self.executor.account();
        let limits = account
            .limits()
            .map(|limits| format!(" {limits}"))
            .unwrap_or_default();
        let mut guide = format!(
            "# Kelpy on {host}\n\nThis is Kelpy {version}, an assistant for system administrators, on {host} \
             ({system}, {arch}). Its tools look at this computer and change it: Kelpy carries out each call here, \
             under its own rules, and runs commands as {account}.{limits}\n\n## Approvals\n\n{approvals}\n\n\
             ## How to work\n\n{CHANGING}\n\n## Uploading files\n\n{MINION_UPLOADS}\n\n## Memory\n\n\
             {MEMORY_TOOLS} Notes you add are signed with your client's name.",
            host = kelpy_common::host_name(),
            version = env!("CARGO_PKG_VERSION"),
            system = kelpy_common::system_name(),
            arch = std::env::consts::ARCH,
            account = account.label(),
            approvals = minion_approvals(modes),
        );
        match self.memory().await {
            Some(index) => {
                guide.push_str("\n\nThe memory index (`read_memory` with page MEMORY):\n\n");
                if index.len() > MINION_INDEX {
                    let mut end = MINION_INDEX;
                    while !index.is_char_boundary(end) {
                        end -= 1;
                    }
                    guide.push_str(&index[..end]);
                    guide.push_str(
                        "\n\n(Cut here: `read_memory` with page MEMORY gives all of it.)",
                    );
                } else {
                    guide.push_str(&index);
                }
            }
            None => guide.push_str(" Kelpy's memory of this computer is empty so far."),
        }
        if let Some(notes) = self.server.notes().await {
            guide.push_str("\n\n");
            guide.push_str(&notes);
        }
        guide
    }

    /// The memory index, at most [`MAX_MEMORY_INDEX`] bytes of it, if there is one. Read once for each answer. An
    /// index other accounts could change is not read: the model is told why.
    pub(super) async fn memory(&self) -> Option<String> {
        if let Err(untrusted) = kelpy_tools::memory::trusted(&self.memory_index).await {
            return Some(format!("(Not read: {untrusted}. Tell the administrator.)"));
        }
        let file = tokio::fs::File::open(&self.memory_index).await.ok()?;
        let mut bytes = Vec::new();
        file.take(MAX_MEMORY_INDEX as u64)
            .read_to_end(&mut bytes)
            .await
            .ok()?;
        // A character cut by the limit is left out.
        let end = match std::str::from_utf8(&bytes) {
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            _ => bytes.len(),
        };
        let memory = String::from_utf8_lossy(&bytes[..end]).trim().to_owned();
        if memory.is_empty() {
            return None;
        }
        Some(if self.memory_shared {
            format!(
                "(This memory is shared with the other administrators of this server: their Kelpys read these pages \
                 and note on them too. Each note says who made it (\"- 2026-11-12, by alice: …\"), and server.md \
                 says whose Kelpy made each change: notes you add are signed with the name of the account you run \
                 as. When you tell the administrator what was done on this server, always say who did it, as the \
                 memory says, such as \"alice changed the nginx site on 2026-11-12, bob restarted it\"; a note or \
                 change without a name was made before the memory was shared, by an administrator not known.)\
                 \n\n{memory}"
            )
        } else {
            memory
        })
    }
}

/// The system prompt: Kelpy's instructions with what it may do on the system and in the style of the conversation's
/// `modes`, the interface with those modes, then the user's `memory` index if there is one.
pub(super) fn instructions(
    modes: Modes,
    looking: Looking,
    account: &Account,
    memory: Option<&str>,
) -> String {
    let acting = match (modes.access, modes.approval) {
        (Access::Full, Approval::Plan) => format!("{CHANGING} {PLANNING} {MEMORY_TOOLS}"),
        (Access::Full, _) => format!("{CHANGING} {MEMORY_TOOLS}"),
        (Access::ReadOnly | Access::None, _) => format!("{LOOKING} {MEMORY_TOOLS}"),
    };
    let access = match looking {
        Looking::Yes => acting,
        Looking::Exhausted => format!(
            "{acting} You have used the tools as many times as one answer allows: answer now with what you found \
             and did, and say what is still to do."
        ),
        Looking::NotAllowed => format!(
            "In this conversation the administrator has not let you look at the system: System access is None, \
             so you cannot run commands or read files. {NOT_LOOKING}"
        ),
        Looking::Unsupported => format!(
            "This model cannot use tools, so you cannot look at the system. {NOT_LOOKING} If looking at the \
             system would help, say that another model could, chosen in the AI provider menu."
        ),
    };
    let mut instructions = INSTRUCTIONS
        .replace("{os}", std::env::consts::OS)
        .replace("{arch}", std::env::consts::ARCH)
        .replace("{access}", &access);
    instructions.push(' ');
    instructions.push_str(if modes.explanations {
        EXPLAINED
    } else {
        CONCISE
    });
    instructions.push_str("\n\n");
    instructions.push_str(&interface::interface(modes, account));
    if let Some(memory) = memory {
        instructions.push_str("\n\n## Memory\n\nThe user's memory index (memory/MEMORY.md):\n\n");
        instructions.push_str(memory);
    }
    instructions
}

/// A message as sent: trimmed, not empty, within its limit.
pub(super) fn message(text: &str) -> Result<&str, AgentError> {
    let text = text.trim();
    if text.is_empty() {
        return Err(AgentError::EmptyMessage);
    }
    if text.len() > MAX_MESSAGE {
        return Err(AgentError::Invalid(format!(
            "the message is longer than {} KiB",
            MAX_MESSAGE >> 10
        )));
    }
    Ok(text)
}

/// How the steps of an answer ended.
enum End {
    /// The model answered without calling tools.
    Answered(Outcome),
    /// Stopped, or the answer reached its limit.
    Stopped,
    Failed(String),
}

/// A conversation title from its first message: the first line, cut at a word near `TITLE_LENGTH` characters.
pub(super) fn title_from(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or(text)
        .trim();
    if line.chars().count() <= TITLE_LENGTH {
        return line.to_owned();
    }
    let cut: String = line.chars().take(TITLE_LENGTH).collect();
    let cut = match cut.rfind(' ') {
        Some(space) if space > TITLE_LENGTH / 2 => &cut[..space],
        _ => &cut,
    };
    format!("{}…", cut.trim_end())
}
