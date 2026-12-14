//! The agent: conversations with the configured model, shared by every interface.
//!
//! Sending a message stores it, starts the answer in the background and returns its [`AnswerEvents`]. The answer
//! keeps going if the interface disconnects: it is saved as it arrives, can be followed again from any interface
//! with [`Agent::follow`], and can be stopped with [`Agent::cancel`]. While answering, the model may look at the
//! system, as each conversation's [`Access`] allows; its actions wait for the administrator's decision
//! ([`Agent::decide`]) when its [`Approval`] mode asks for one.
//!
//! The agent puts together four parts with one job each: [`providers`] chooses the provider, [`turns`] runs the
//! turns of the conversations, fitting each to the model's window with [`context`], [`server`] keeps what Kelpy left
//! on the server and runs the administrator's own operations, and [`Storage`] serves the database. The agent itself
//! only passes requests on, and publishes what changed to the interfaces' [`Events`].

mod context;
mod handover;
mod providers;
mod server;
mod turns;

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use kelpy_providers::chatgpt::Endpoints;
use kelpy_providers::{Images, Provider, ProviderError};
pub use kelpy_storage::{Access, Action, ActionState, Always, Approval, Modes, UNTITLED};
use kelpy_storage::{Message, Session, Storage, Store, StoreError};
use kelpy_tools::Executor;
use tokio_util::task::TaskTracker;

use crate::chatgpt::{ChatGpt, ChatGptError};
use crate::config::{ConfigError, ProviderConfig};
use crate::connections::Connections;
use crate::copilot::{Copilot, CopilotError};
use crate::events::{Event, Events, Subscription};
use crate::files::Files;
use crate::home::Home;
use crate::images;
use crate::ollama::Ollama;
use crate::ssh_agent::SshAgent;
use crate::vault::{Unlock, Vault, VaultError};
pub use context::ContextUse;
pub use handover::AgentState;
use providers::Providers;
pub use providers::{
    KeySource, KindInfo, ModelChoice, ModelList, ModelQuery, Needed, ProviderInfo, ProviderUpdate,
};
use server::Server;
pub use server::{
    AgentKeyView, DifferenceView, GeneratedSecret, Operated, SecretsView, SharedSecret,
};
use turns::Turns;
pub use turns::{AnswerEvents, ChatEvent, MinionResult, QueuedMessage, Sent};

/// How long deleting a conversation waits for its answer to stop. Stopping takes one database write.
const STOP_WAIT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    #[error("no AI provider is configured yet")]
    NotConfigured,
    #[error(transparent)]
    Provider(#[from] ProviderError),
    /// An answer is being written in the conversation, and did not stop in time for what was asked.
    #[error("the answer being written did not stop in time: try again")]
    Busy,
    #[error("Kelpy is stopping: nothing new can start")]
    Stopping,
    #[error("this conversation is being deleted")]
    Deleting,
    #[error("the message is empty")]
    EmptyMessage,
    /// Stopped while the message was being prepared, such as its images read: it was not sent.
    #[error("the message was stopped before it was sent")]
    Stopped,
    #[error("this action is not waiting for a decision")]
    NotWaiting,
    #[error("this action is not running")]
    NotRunning,
    /// The message taken back was answered already, or went back to the administrator.
    #[error("this message is no longer waiting")]
    NotQueued,
    /// The task that owns the answer ended before reporting its start: only a panic can do that.
    #[error("the answer could not start")]
    NotStarted,
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    ChatGpt(#[from] ChatGptError),
    #[error(transparent)]
    Copilot(#[from] CopilotError),
    #[error(transparent)]
    Vault(#[from] VaultError),
}

pub struct Agent {
    store: Storage,
    providers: Providers,
    turns: Arc<Turns>,
    server: Arc<Server>,
    /// Where the work in the background runs, answers and downloads: [`Agent::close`] waits for it.
    tasks: TaskTracker,
    events: Events,
    /// The files the administrator uploads.
    files: Arc<Files>,
    /// Remote connections and their approval.
    connections: Arc<Connections>,
    /// `config.toml`, where the settings changed from the interfaces are kept.
    config: PathBuf,
}

impl Agent {
    /// The agent of `home`, with conversations in `store`. `chatgpt` is where signing in with ChatGPT goes:
    /// OpenAI, or fakes in tests.
    pub fn new(
        home: &Home,
        store: Store,
        provider: Option<ProviderConfig>,
        chatgpt: Endpoints,
    ) -> Result<Self, AgentError> {
        let client = Provider::new()?;
        let tasks = TaskTracker::new();
        let events = Events::new();
        // A database held by another process slows every call: `logs/storage.log` says which, and how long.
        let store = Storage::start_logged(store, home.logs_dir().join("storage.log"))?;
        let backups = home.data_dir().join("backups");
        // Kelpy's own data holds credentials and every conversation: never read or changed for the model.
        let mut executor =
            Executor::local(vec![home.data_dir()], backups.clone()).with_memory(home.memory_dir());
        // Shared with the other administrators, the memory says whose Kelpy noted each fact.
        if home.shares_memory() {
            executor = executor.sharing_memory();
        }
        let providers = Providers::new(
            client.clone(),
            ChatGpt::new(home, client.clone(), chatgpt, events.clone()),
            Copilot::new(home, client.clone(), events.clone()),
            Arc::new(Ollama::new(client.clone(), tasks.clone(), executor.clone())),
            home.config_path(),
            provider,
        );
        let server = Arc::new(Server::new(
            store.clone(),
            executor.clone(),
            events.clone(),
            backups,
            home.memory_dir(),
            home.data_dir().join("vault.json"),
            SshAgent::of_session(),
        ));
        let turns = Turns::new(
            store.clone(),
            client,
            tasks.clone(),
            events.clone(),
            home,
            executor,
            Arc::clone(&server),
        );
        Ok(Self {
            store,
            providers,
            turns: Arc::new(turns),
            server,
            tasks,
            files: Arc::new(Files::new(home.uploads_dir(), events.clone())),
            connections: Arc::new(Connections::new(
                home.logs_dir().join("remote.log"),
                events.clone(),
            )),
            events,
            config: home.config_path(),
        })
    }

    /// Suggests the administrator's next message after each answer, as `config.toml` says. Off until turned on, so
    /// that an agent without a configuration sends no request beyond its answers.
    pub fn with_suggestions(self, enabled: bool) -> Self {
        self.turns.set_suggests(enabled);
        self
    }

    /// Whether the administrator's next message is suggested after each answer.
    pub fn suggestions(&self) -> bool {
        self.turns.suggests()
    }

    /// Turns suggesting the next message on or off, from now on and in `config.toml`.
    pub fn set_suggestions(&self, enabled: bool) -> Result<(), AgentError> {
        // Saved and applied in the same order: two changes at once leave the file and the runtime alike.
        static CHANGING: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _changing = kelpy_common::lock(&CHANGING);
        crate::config::save_suggestions(&self.config, enabled)?;
        self.turns.set_suggests(enabled);
        self.events
            .publish(crate::events::Event::SuggestionsChanged { enabled });
        Ok(())
    }

    /// Checks what Kelpy left on the server against what is there now, as when Kelpy starts: the differences found
    /// are shown and told to the model, never reverted.
    pub async fn check_server(&self) -> Result<(), AgentError> {
        self.server.check(true).await
    }

    /// The differences found between what Kelpy left on the server and what is there, not settled yet.
    pub async fn differences(&self) -> Result<Vec<DifferenceView>, AgentError> {
        self.server.differences().await
    }

    /// Accepts a difference: what was found is expected from now on.
    pub async fn accept_difference(&self, id: i64) -> Result<(), AgentError> {
        self.server.accept(id).await
    }

    /// Puts back a file as Kelpy last wrote it, in place of the difference `id`, as an operation of the
    /// administrator in the conversation `session_id`: shown without `confirmed`, run with the fingerprint the
    /// preview gave, only while the file is as shown.
    pub async fn put_back(
        &self,
        session_id: i64,
        id: i64,
        confirmed: Option<String>,
    ) -> Result<Operated, AgentError> {
        self.operation(session_id, move |server| async move {
            server.put_back(session_id, id, confirmed).await
        })
        .await
    }

    /// Puts a file back as it was before the change of an action, from its backup, as an operation of the
    /// administrator: shown without `confirmed`, run with the fingerprint the preview gave, only while the file is
    /// as shown. The administrator's own request: it does not depend on the conversation's System access or
    /// Approval mode, which govern what the model does.
    pub async fn restore(
        &self,
        session_id: i64,
        action_id: i64,
        confirmed: Option<String>,
    ) -> Result<Operated, AgentError> {
        self.operation(session_id, move |server| async move {
            server.restore(session_id, action_id, confirmed).await
        })
        .await
    }

    /// Runs an operation of the administrator in the conversation `session_id`, admitted like an answer: refused
    /// once Kelpy is stopping or the conversation is being deleted, which then wait for it. It runs in a task of its
    /// own, among the work [`Agent::close`] waits for: a caller that stops waiting cancels nothing, and the action
    /// is saved however it ends.
    async fn operation<Run, Ran>(&self, session_id: i64, run: Run) -> Result<Operated, AgentError>
    where
        Run: FnOnce(Arc<Server>) -> Ran,
        Ran: Future<Output = Result<Operated, AgentError>> + Send + 'static,
    {
        let operating = self.turns.admit(session_id)?;
        let ran = run(Arc::clone(&self.server));
        self.tasks
            .spawn(async move {
                let _operating = operating;
                ran.await
            })
            .await
            .unwrap_or(Err(AgentError::NotStarted))
    }

    /// The tools a minion serves to its clients (Minion mode): those the model has, but for proposing a plan.
    pub fn minion_tools(&self) -> Vec<kelpy_tools::Tool> {
        self.turns.minion_tools()
    }

    /// What a minion's clients are told when they connect: this computer, how their calls are approved, how to work,
    /// Kelpy's memory index and what was changed outside Kelpy. Their conversations start with `modes`.
    pub async fn minion_guide(&self, modes: Modes) -> String {
        self.turns.minion_guide(modes).await
    }

    /// Opens the conversation where the calls of the minion client `client` show, as an answer each, with the modes
    /// the minion's administrator chose for new clients (`--minion-access`, `--minion-approval`); they change them
    /// there afterwards, as in any other. A client never changes them.
    pub async fn minion_conversation(
        &self,
        client: &str,
        modes: Modes,
    ) -> Result<Session, AgentError> {
        let title = format!("Minion: {client}");
        let client = client.to_owned();
        let session = self
            .store
            .call(move |store| store.create_minion_session(&title, modes, &client))
            .await?;
        self.events.publish(Event::SessionCreated {
            session: session.clone(),
        });
        Ok(session)
    }

    /// Carries out, for the minion client `client`, the call of the tool `name` with `arguments` (JSON), in its
    /// conversation `session_id`: through the conversation's policy, as the model's own calls. Only the tools of
    /// [`Agent::minion_tools`], and `upload_file`, which Minion mode offers in its own terms and calls with the file
    /// it staged ([`kelpy_tools::Upload`]); busy while an answer is written in that conversation. Should the action wait for
    /// approval, it is sent to `waiting`: the client may be asked too, and [`Agent::decide`] given its answer.
    ///
    /// `trusted` is the client's Full trust, held by Minion mode and read as the call is decided: on, the call runs
    /// without asking, the floor included, and even with System access Read-only (never None), and is recorded as
    /// run under Full trust; off, the conversation's own modes decide. Its conversation's modes never change.
    pub async fn minion_call(
        &self,
        session_id: i64,
        client: &str,
        (name, arguments): (&str, String),
        trusted: Arc<std::sync::atomic::AtomicBool>,
        waiting: tokio::sync::oneshot::Sender<Action>,
    ) -> Result<MinionResult, AgentError> {
        static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if name != kelpy_tools::UPLOAD_FILE
            && !self.minion_tools().iter().any(|tool| tool.name == name)
        {
            return Err(AgentError::Invalid(format!(
                "{name} is not one of the tools this minion serves"
            )));
        }
        let number = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let call = kelpy_providers::ToolCall {
            id: format!("minion_{}_{number}", kelpy_common::unix_now()),
            name: name.to_owned(),
            arguments,
        };
        self.turns
            .minion_call(
                session_id,
                (format!("{client} calls {name}"), client.to_owned()),
                call,
                trusted,
                waiting,
            )
            .await
    }

    /// The operations the administrator asked for in a conversation, oldest first.
    pub async fn administrator_actions(&self, session_id: i64) -> Result<Vec<Action>, AgentError> {
        Ok(self
            .store
            .call(move |store| store.administrator_actions(session_id))
            .await?)
    }

    /// The handover report of a conversation, in Markdown.
    pub async fn report(&self, session_id: i64) -> Result<String, AgentError> {
        self.server.report(session_id).await
    }

    /// The operations of a conversation that succeeded, with their arguments and checks, as JSON.
    pub async fn export(&self, session_id: i64) -> Result<serde_json::Value, AgentError> {
        self.server.export(session_id).await
    }

    /// The changes from now on, until Kelpy stops: conversations, answers, the provider.
    pub fn subscribe(&self) -> Subscription {
        self.events.subscribe()
    }

    /// Where the changes are published, for the parts of Kelpy outside the agent, such as Minion mode.
    pub fn events(&self) -> &Events {
        &self.events
    }

    /// The administrator's secrets, those of the conversations and the vault.
    pub async fn secrets(&self) -> SecretsView {
        self.server.secrets_view().await
    }

    /// The value of a secret, for the administrator: one of theirs, or one the conversation `session_id` generated.
    pub fn secret_value(&self, session_id: Option<i64>, name: &str) -> Option<String> {
        self.server.secret_value(session_id, name)
    }

    /// Keeps a secret the conversation `session_id` generated in the vault, for every conversation.
    pub async fn keep_generated_secret(
        &self,
        session_id: i64,
        name: &str,
    ) -> Result<(), AgentError> {
        Ok(self.server.keep_generated(session_id, name).await?)
    }

    /// Remote connections and their approval.
    pub fn connections(&self) -> &Arc<Connections> {
        &self.connections
    }

    /// The files the administrator uploads.
    pub fn files(&self) -> &Arc<Files> {
        &self.files
    }

    /// Where the administrator keeps secrets across restarts.
    pub fn vault(&self) -> &Vault {
        self.server.vault()
    }

    /// Unlocks the vault with an SSH key of the session's agent, if one of its keys opens it. Returns whether the
    /// vault was unlocked.
    pub async fn unlock_vault_with_agent(&self) -> bool {
        self.vault().unlock(Unlock::SshKey(None)).await.is_ok()
    }

    pub fn chatgpt(&self) -> &ChatGpt {
        self.providers.chatgpt()
    }

    pub fn copilot(&self) -> &Copilot {
        self.providers.copilot()
    }

    pub fn ollama(&self) -> &Arc<Ollama> {
        self.providers.ollama()
    }

    pub fn provider_info(&self) -> ProviderInfo {
        self.providers.info()
    }

    /// Saves the provider to `config.toml`; the API key, if given, stays in memory until Kelpy stops. The file
    /// and the state in memory change together, one update at a time.
    pub fn configure_provider(&self, update: ProviderUpdate) -> Result<ProviderInfo, AgentError> {
        let info = self.providers.configure(update)?;
        self.events.publish(Event::ProviderChanged);
        Ok(info)
    }

    /// The models the service of a setup offers, its recommended ones first. A list the service refuses is not an
    /// error: the recommended models are offered with the reason, and any name can still be typed.
    pub async fn models(&self, query: ModelQuery) -> Result<ModelList, AgentError> {
        self.providers.models(query).await
    }

    pub async fn sessions(&self) -> Result<Vec<Session>, AgentError> {
        Ok(self.store.call(|store| store.sessions()).await?)
    }

    pub async fn create_session(
        &self,
        title: Option<&str>,
        modes: Modes,
    ) -> Result<Session, AgentError> {
        let title = title
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or(UNTITLED)
            .to_owned();
        let session = self
            .store
            .call(move |store| store.create_session(&title, modes))
            .await?;
        self.events.publish(Event::SessionCreated {
            session: session.clone(),
        });
        Ok(session)
    }

    pub async fn rename_session(&self, id: i64, title: &str) -> Result<Session, AgentError> {
        let title = title.trim().to_owned();
        if title.is_empty() {
            return Err(AgentError::Invalid("the title is empty".into()));
        }
        let session = self
            .store
            .call(move |store| {
                store.rename_session(id, &title)?;
                store.session(id)
            })
            .await?;
        Ok(self.changed(session))
    }

    /// Turns plain-word explanations on or off for the next answers of a conversation.
    pub async fn set_explanations(
        &self,
        id: i64,
        explanations: bool,
    ) -> Result<Session, AgentError> {
        let session = self
            .store
            .call(move |store| {
                store.set_explanations(id, explanations)?;
                store.session(id)
            })
            .await?;
        Ok(self.changed(session))
    }

    /// What Kelpy may do on the system in a conversation, from its next step on. None also denies the actions
    /// waiting for a decision; an action already running ends as it would.
    pub async fn set_access(&self, id: i64, access: Access) -> Result<Session, AgentError> {
        let session = self
            .store
            .call(move |store| {
                store.set_access(id, access)?;
                store.session(id)
            })
            .await?;
        if access == Access::None {
            self.turns.revoke(id);
        }
        Ok(self.changed(session))
    }

    /// When Kelpy asks before acting in a conversation, from its next action on.
    pub async fn set_approval(&self, id: i64, approval: Approval) -> Result<Session, AgentError> {
        let session = self
            .store
            .call(move |store| {
                store.set_approval(id, approval)?;
                store.session(id)
            })
            .await?;
        Ok(self.changed(session))
    }

    /// Revokes "Always approve" for the kind of risk `risk` in a conversation: its commands ask again from the next
    /// one.
    pub async fn revoke_always(&self, id: i64, risk: &str) -> Result<Session, AgentError> {
        let risk = risk.to_owned();
        let session = self
            .store
            .call(move |store| {
                store.revoke_always(id, &risk)?;
                store.session(id)
            })
            .await?;
        Ok(self.changed(session))
    }

    /// Approves or denies an action waiting for a decision in the answer being written in a conversation.
    /// Approving can also switch the conversation to another Approval mode, in which the action would not have
    /// asked: the following ones then follow it. With `always`, approving also approves the action's kind of risk
    /// for every later command of the conversation ("Always approve"). A decision refused changes nothing.
    pub async fn decide(
        &self,
        session_id: i64,
        action_id: i64,
        approve: bool,
        switch_to: Option<Approval>,
        always: bool,
    ) -> Result<(), AgentError> {
        let switched = self
            .turns
            .decide(session_id, action_id, approve, switch_to, always)
            .await?;
        if let Some(session) = switched {
            self.changed(session);
        }
        Ok(())
    }

    /// Stops an action running in the answer being written in a conversation. The answer goes on, and the model is
    /// told that the administrator stopped it.
    pub fn stop_action(&self, session_id: i64, action_id: i64) -> Result<(), AgentError> {
        self.turns.halt(session_id, action_id)
    }

    /// The account Kelpy's actions run as.
    pub fn account(&self) -> &kelpy_tools::Account {
        self.turns.account()
    }

    /// Publishes that `session` changed, and returns it.
    fn changed(&self, session: Session) -> Session {
        self.events.publish(Event::SessionChanged {
            session: session.clone(),
        });
        session
    }

    /// Deletes a conversation. From the start no new answer can begin in it; an answer being written is stopped
    /// and the deletion waits until it has ended, so that nothing is written for the conversation afterwards.
    pub async fn delete_session(&self, id: i64) -> Result<(), AgentError> {
        let (_deletion, ends) = self.turns.begin_deletion(id)?;
        let ended = async {
            for end in &ends {
                end.cancelled().await;
            }
        };
        if tokio::time::timeout(STOP_WAIT, ended).await.is_err() {
            return Err(AgentError::Busy);
        }
        self.store
            .call(move |store| store.delete_session(id))
            .await?;
        self.server.forget(id);
        self.events.publish(Event::SessionDeleted { id });
        Ok(())
    }

    pub async fn messages(&self, session_id: i64) -> Result<Vec<Message>, AgentError> {
        Ok(self
            .store
            .call(move |store| store.messages(session_id))
            .await?)
    }

    /// The last message of a conversation that its summary covers, if its older part is summarised for the model.
    /// The messages after it are given to the model as they are.
    pub async fn summarised_through(&self, session_id: i64) -> Result<Option<i64>, AgentError> {
        let summary = self
            .store
            .call(move |store| store.summary(session_id))
            .await?;
        Ok(summary.map(|summary| summary.through))
    }

    /// What the latest answer of a conversation, of which `messages` are the messages, took of the context window
    /// of the model set now; none if another model wrote it, or none is set.
    pub async fn context_use(&self, messages: &[Message]) -> Option<ContextUse> {
        let settings = self.providers.settings().ok()?;
        let window = self.turns.window(&settings).await;
        context::latest_use(messages, &settings.model, window)
    }

    /// Whether an answer is being written in this conversation.
    pub fn is_running(&self, session_id: i64) -> bool {
        self.turns.is_running(session_id)
    }

    /// The conversations with an action waiting for approval, in order.
    pub fn waiting(&self) -> Vec<i64> {
        self.turns.waiting()
    }

    /// Stops the answer being written in a conversation. Returns whether there was one.
    pub fn cancel(&self, session_id: i64) -> bool {
        self.turns.cancel(session_id)
    }

    /// Refuses new answers and downloads from now on, stops every answer being written and tells the interfaces that
    /// Kelpy is stopping. This happens at once, when called; the returned future then waits, up to `limit`, until the
    /// answers are saved, and tells whether all were.
    pub fn stop_all(&self, limit: Duration) -> impl Future<Output = bool> + use<> {
        self.providers.ollama().close();
        self.vault().stop();
        self.events.close();
        self.turns.stop_all(limit)
    }

    /// As [`Agent::stop_all`], for Kelpy restarting in another process: the interfaces are not told it stops, as
    /// they go on with the new one.
    pub fn stop_for_restart(&self, limit: Duration) -> impl Future<Output = bool> + use<> {
        self.providers.ollama().close();
        self.vault().stop();
        self.events.close_for_restart();
        self.turns.stop_all(limit)
    }

    /// Tells the interfaces that restarting as administrator changed: they read it again.
    pub fn elevation_changed(&self) {
        self.events.publish(Event::ElevationChanged);
    }

    /// Kelpy is stopping, after [`Agent::stop_all`]: waits for the work in the background and the vault's changes to
    /// end, then closes the
    /// database once the writes already sent are done, all until `deadline`. Returns whether everything ended in time;
    /// if not, the database is left to the process's exit, which its journal survives.
    pub async fn close(&self, deadline: tokio::time::Instant) -> bool {
        self.providers.ollama().close();
        self.tasks.close();
        let ended = async {
            tokio::join!(self.tasks.wait(), self.vault().stopped());
            self.store.stop().await;
        };
        tokio::time::timeout_at(deadline, ended).await.is_ok()
    }

    /// Follows the answer being written in a conversation, from where it is now, and the answers going on after it.
    /// `None` when there is none.
    pub fn follow(&self, session_id: i64) -> Option<AnswerEvents> {
        self.turns.follow(session_id)
    }

    /// The messages waiting for the answer being written in a conversation, oldest first.
    pub fn queued(&self, session_id: i64) -> Vec<QueuedMessage> {
        self.turns.queued(session_id)
    }

    /// Takes back message `id`, waiting for the answer being written in a conversation: it is not sent. Returns it,
    /// for the administrator to have it back.
    pub fn unqueue(&self, session_id: i64, id: u64) -> Result<QueuedMessage, AgentError> {
        self.turns.unqueue(session_id, id)
    }

    /// Sends `text` as the user's message: it is stored and starts the answer, or, while an answer is being
    /// written, waits for its next step. `guard` is kept alive until the answer to it ends, for example to keep
    /// the runtime from stopping for inactivity. A ChatGPT session is renewed first if needed, so that an ended one is
    /// reported before anything is stored.
    pub async fn send(
        &self,
        session_id: i64,
        text: &str,
        guard: impl Send + 'static,
    ) -> Result<Sent, AgentError> {
        self.send_with_images(session_id, text, &[], guard).await
    }

    /// As [`Agent::send`], with the uploaded images `images`, by name: shown to a model that sees images, and read
    /// by OCR. The conversation stores the message's text alone, each image's line with the text read from it;
    /// the images are kept for the model while Kelpy runs. The text may be empty when there are images.
    ///
    /// Starting an answer, the images are read once the conversation is busy with it, so stopping it, or deleting
    /// the conversation, stops the reading too: the message is then not sent, [`AgentError::Stopped`].
    pub async fn send_with_images(
        &self,
        session_id: i64,
        text: &str,
        images: &[String],
        guard: impl Send + 'static,
    ) -> Result<Sent, AgentError> {
        let typed = if images.is_empty() {
            turns::message(text)?
        } else {
            text.trim()
        }
        .to_owned();
        let settings = self.providers.ready().await?;
        let uploads = self.files.dir().to_path_buf();
        let images = images.to_vec();
        let outgoing = async move {
            let attached = images::attach(&uploads, &images)
                .await
                .map_err(AgentError::Invalid)?;
            Self::outgoing(&typed, &attached)
        };
        self.turns.send(session_id, outgoing, settings, guard).await
    }

    /// The message of the administrator, `typed`, with the images `attached`.
    fn outgoing(typed: &str, attached: &[images::Attached]) -> Result<turns::Outgoing, AgentError> {
        let first = attached.first().map(|image| image.name.as_str());
        let title = match (typed.is_empty(), first) {
            (true, Some(name)) => turns::title_from(&format!("Image: {name}")),
            _ => turns::title_from(typed),
        };
        let text = turns::message(&images::text_alone(typed, attached))?.to_owned();
        let shown: Vec<_> = attached
            .iter()
            .filter_map(|image| image.shown.as_ref().ok())
            .collect();
        // Each image not shown is in the text seen by the text read from it.
        let images = (!shown.is_empty()).then(|| {
            let seen = Images {
                text: images::text_seen(typed, attached),
                images: shown.iter().map(|(image, _)| Arc::clone(image)).collect(),
            };
            (seen, shown.iter().map(|(_, tokens)| tokens).sum())
        });
        Ok(turns::Outgoing {
            text,
            title,
            images,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::turns::{
        CHANGING, CONCISE, EXPLAINED, LOOKING, Looking, MAX_ANSWER, MAX_MEMORY_INDEX, MAX_MESSAGE,
        TITLE_LENGTH, instructions, title_from,
    };
    use super::*;
    use crate::config::Config;
    use crate::events::Event;
    use crate::services;
    use kelpy_common::lock;
    use kelpy_providers::Kind;
    use kelpy_storage::Status;
    use kelpy_test_support::{FakeServer, chat_completions};
    use serde_json::json;
    use std::fs;

    fn agent(dir: &tempfile::TempDir, base_url: String) -> Arc<Agent> {
        let home = Home::init(dir.path()).unwrap();
        let store = Store::in_memory().unwrap();
        let provider = ProviderConfig {
            kind: Kind::Ollama,
            model: "test".into(),
            base_url: Some(base_url),
            service: None,
        };
        Arc::new(Agent::new(&home, store, Some(provider), Endpoints::default()).unwrap())
    }

    async fn collect(mut answer: AnswerEvents) -> Vec<ChatEvent> {
        let mut events = Vec::new();
        while let Some(event) = answer.next().await {
            events.push(event);
        }
        events
    }

    #[tokio::test]
    async fn answers_are_streamed_and_stored() {
        let dir = tempfile::tempdir().unwrap();
        let agent = agent(&dir, chat_completions(&["Hel", "lo"], Duration::ZERO).await);
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let events = collect(
            agent
                .send(session.id, "Install nginx please", ())
                .await
                .unwrap()
                .started(),
        )
        .await;

        assert!(
            matches!(&events[0], ChatEvent::User { message } if message.content == "Install nginx please")
        );
        assert!(
            matches!(&events[1], ChatEvent::Started { message } if message.status == Status::Streaming)
        );
        let streamed: String = events
            .iter()
            .filter_map(|event| match event {
                ChatEvent::Delta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, "Hello");
        assert!(
            matches!(events.last(), Some(ChatEvent::Done { message, error: None, .. })
            if message.content == "Hello" && message.status == Status::Complete)
        );

        let stored = agent.messages(session.id).await.unwrap();
        assert_eq!(stored.len(), 2);
        assert_eq!(stored[1].content, "Hello");
        assert_eq!(
            agent.sessions().await.unwrap()[0].title,
            "Install nginx please"
        );
        assert!(!agent.is_running(session.id));
    }

    #[tokio::test]
    async fn every_change_is_published_to_the_interfaces() {
        let dir = tempfile::tempdir().unwrap();
        let base_url = chat_completions(&["Hi"], Duration::ZERO).await;
        let agent = agent(&dir, base_url.clone());
        let mut events = agent.subscribe();

        let session = agent.create_session(None, Modes::default()).await.unwrap();
        assert_eq!(
            events.next().await,
            Some(Event::SessionCreated {
                session: session.clone()
            })
        );
        let explained = agent.set_explanations(session.id, true).await.unwrap();
        assert_eq!(
            events.next().await,
            Some(Event::SessionChanged { session: explained })
        );

        let answer = collect(
            agent
                .send(session.id, "Install nginx", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let Some(ChatEvent::Done { message: done, .. }) = answer.last() else {
            panic!("no end in {answer:?}");
        };
        // The first message titles the conversation.
        assert!(
            matches!(events.next().await, Some(Event::SessionChanged { session: titled })
            if titled.id == session.id && titled.title == "Install nginx")
        );
        assert!(
            matches!(events.next().await, Some(Event::AnswerStarted { session_id, user, answer })
            if session_id == session.id && user.content == "Install nginx" && answer.content.is_empty())
        );
        assert_eq!(
            events.next().await,
            Some(Event::AnswerEnded {
                session_id: session.id,
                message: done.clone(),
                error: None,
                summarised_through: None,
                // Ollama's window, assumed: the test service does not tell it.
                context: Some(ContextUse {
                    used: done.context_estimate.unwrap(),
                    window: 4096,
                }),
            })
        );
        // Told that the answer ended, an interface can send the next message at once.
        assert!(!agent.is_running(session.id));

        let renamed = agent.rename_session(session.id, "Nginx").await.unwrap();
        assert_eq!(
            events.next().await,
            Some(Event::SessionChanged { session: renamed })
        );
        agent.delete_session(session.id).await.unwrap();
        assert_eq!(
            events.next().await,
            Some(Event::SessionDeleted { id: session.id })
        );
        agent
            .configure_provider(ProviderUpdate {
                kind: Kind::Ollama,
                model: "other".into(),
                base_url: Some(base_url),
                api_key: None,
                service: None,
            })
            .unwrap();
        assert_eq!(events.next().await, Some(Event::ProviderChanged));

        assert!(agent.stop_all(Duration::from_secs(1)).await);
        assert_eq!(events.next().await, Some(Event::Stopping));
        assert_eq!(events.next().await, None);
    }

    #[tokio::test]
    async fn a_completed_answer_is_followed_by_the_suggested_next_message() {
        let dir = tempfile::tempdir().unwrap();
        let server = model("\"Find out what stopped php-fpm\"").await;
        server.respond_once(
            CHAT,
            "200 OK",
            stream("php-fpm was down: started again.", None),
        );
        let agent = agent(&dir, format!("{}/v1", server.url));
        let agent = Arc::into_inner(agent).unwrap().with_suggestions(true);
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let mut events = agent.subscribe();
        let answer = collect(
            agent
                .send(session.id, "The shop returns 502", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let (done, _) = done(&answer);
        let suggested = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(Event::Suggestion {
                    session_id,
                    after,
                    text,
                }) = events.next().await
                {
                    return (session_id, after, text);
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(
            suggested,
            (
                session.id,
                done.id,
                "Find out what stopped php-fpm".to_owned()
            )
        );
        let asked = server.requests().pop().unwrap();
        assert!(
            asked.contains("predict the next message") && asked.contains("The shop returns 502")
        );

        // Turned off: kept in the configuration, told to the interfaces, and no request after the next answer.
        agent.set_suggestions(false).unwrap();
        assert!(!agent.suggestions());
        assert!(
            !Config::load(&dir.path().join("config.toml"))
                .unwrap()
                .suggestions
                .enabled
        );
        assert!(matches!(
            events.next().await,
            Some(Event::SuggestionsChanged { enabled: false })
        ));
        let before = server.requests().len();
        collect(
            agent
                .send(session.id, "Thanks", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let after = server.requests();
        assert!(after.len() > before);
        assert!(
            after[before..]
                .iter()
                .all(|request| !request.contains("predict the next message"))
        );
    }

    #[tokio::test]
    async fn answers_can_be_stopped_and_keep_their_partial_text() {
        let dir = tempfile::tempdir().unwrap();
        let pieces: &'static [&'static str] = &["one ", "two ", "three"];
        let agent = agent(
            &dir,
            chat_completions(pieces, Duration::from_millis(300)).await,
        );
        let session = agent
            .create_session(Some("Stop test"), Modes::default())
            .await
            .unwrap();
        let mut answer = agent.send(session.id, "Count", ()).await.unwrap().started();
        let Ok(Sent::Queued(again)) = agent.send(session.id, "Again", ()).await else {
            panic!("a message sent meanwhile waits for the answer");
        };
        assert_eq!(again.content, "Again");
        assert_eq!(agent.queued(session.id), [again]);

        while let Some(event) = answer.next().await {
            if matches!(event, ChatEvent::Delta { .. }) {
                assert!(agent.cancel(session.id));
                break;
            }
        }
        let rest = collect(answer).await;
        assert!(matches!(rest.last(), Some(ChatEvent::Done { message, .. })
            if message.status == Status::Interrupted && message.content == "one "));
        let messages = agent.messages(session.id).await.unwrap();
        assert_eq!(messages.len(), 2, "the message waiting is not sent");
        assert_eq!(messages[1].content, "one ");
        assert!(agent.queued(session.id).is_empty());
        assert_eq!(agent.sessions().await.unwrap()[0].title, "Stop test");
    }

    #[tokio::test]
    async fn sending_needs_a_provider_and_a_key() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::init(dir.path()).unwrap();
        let agent = Arc::new(
            Agent::new(
                &home,
                Store::in_memory().unwrap(),
                None,
                Endpoints::default(),
            )
            .unwrap(),
        );
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        assert!(matches!(
            agent.send(session.id, "Hi", ()).await,
            Err(AgentError::NotConfigured)
        ));
        assert!(matches!(
            agent.send(session.id, "   ", ()).await,
            Err(AgentError::EmptyMessage)
        ));
    }

    #[test]
    fn configuring_saves_the_provider_but_never_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::init(dir.path()).unwrap();
        let agent = Agent::new(
            &home,
            Store::in_memory().unwrap(),
            None,
            Endpoints::default(),
        )
        .unwrap();
        let info = agent
            .configure_provider(ProviderUpdate {
                kind: Kind::OpenAiCompatible,
                model: " llama3 ".into(),
                base_url: Some("http://10.0.0.5:8000/v1/".into()),
                api_key: Some("secret-key".into()),
                service: None,
            })
            .unwrap();
        assert_eq!(info.key, Some(KeySource::Session));
        let configured = info.configured.unwrap();
        assert_eq!(configured.model, "llama3");
        assert_eq!(
            configured.base_url.as_deref(),
            Some("http://10.0.0.5:8000/v1")
        );
        let text = fs::read_to_string(home.config_path()).unwrap();
        assert!(text.contains("llama3"));
        assert!(!text.contains("secret-key"));

        // Switching provider without a new key forgets the old one.
        let info = agent
            .configure_provider(ProviderUpdate {
                kind: Kind::Ollama,
                model: "qwen".into(),
                base_url: None,
                api_key: None,
                service: None,
            })
            .unwrap();
        assert_ne!(info.key, Some(KeySource::Session));

        assert!(
            agent
                .configure_provider(ProviderUpdate {
                    kind: Kind::OpenAiCompatible,
                    model: "x".into(),
                    base_url: None,
                    api_key: None,
                    service: None,
                })
                .is_err()
        );
    }

    #[test]
    fn a_configuration_without_its_service_is_recognised_by_its_address() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::init(dir.path()).unwrap();
        let service_of = |kind, base_url: Option<&str>| {
            let saved = ProviderConfig {
                kind,
                model: "model".into(),
                base_url: base_url.map(str::to_owned),
                service: None,
            };
            let agent = Agent::new(
                &home,
                Store::in_memory().unwrap(),
                Some(saved),
                Endpoints::default(),
            )
            .unwrap();
            agent.provider_info().configured.unwrap().service
        };
        let groq = services::find("groq").unwrap().base_url;
        assert_eq!(
            service_of(Kind::OpenAiCompatible, groq).as_deref(),
            Some("groq")
        );
        // Any other address keeps its destination: the service of the kind with an address of the user's.
        assert_eq!(
            service_of(Kind::OpenAiCompatible, Some("http://10.0.0.5:8000/v1")).as_deref(),
            Some("openai-compatible")
        );
        assert_eq!(
            service_of(Kind::Anthropic, None).as_deref(),
            Some("anthropic")
        );
    }

    #[test]
    fn a_service_brings_its_address_and_must_match_its_kind() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::init(dir.path()).unwrap();
        let agent = Agent::new(
            &home,
            Store::in_memory().unwrap(),
            None,
            Endpoints::default(),
        )
        .unwrap();
        let update = |kind, service: &str, base_url: Option<&str>| ProviderUpdate {
            kind,
            model: "model".into(),
            base_url: base_url.map(str::to_owned),
            service: Some(service.into()),
            api_key: None,
        };

        let configured = agent
            .configure_provider(update(Kind::OpenAiCompatible, "groq", None))
            .unwrap()
            .configured
            .unwrap();
        assert_eq!(
            configured.base_url.as_deref(),
            services::find("groq").unwrap().base_url
        );
        assert_eq!(configured.service.as_deref(), Some("groq"));
        // A free service needs a key, although its kind does not always.
        assert!(matches!(
            agent.providers.settings(),
            Err(AgentError::Provider(ProviderError::MissingKey { .. }))
        ));
        let saved = Config::load(&home.config_path()).unwrap().provider;
        assert_eq!(saved, Some(configured));
        // Interfaces learn it before the first message, and that a key entered for it is enough.
        assert_eq!(agent.provider_info().needs, Some(Needed::Key));
        let with_key = ProviderUpdate {
            api_key: Some("key".into()),
            ..update(Kind::OpenAiCompatible, "groq", None)
        };
        assert_eq!(agent.configure_provider(with_key).unwrap().needs, None);

        // Ollama's answers come from under /v1, however the address was typed.
        let configured = agent
            .configure_provider(update(
                Kind::Ollama,
                "ollama",
                Some("http://10.0.0.5:11434/"),
            ))
            .unwrap()
            .configured
            .unwrap();
        assert_eq!(
            configured.base_url.as_deref(),
            Some("http://10.0.0.5:11434/v1")
        );
        assert_eq!(agent.provider_info().needs, None);

        for refused in [
            update(Kind::OpenAi, "groq", None),
            update(Kind::OpenAiCompatible, "nonexistent", None),
        ] {
            assert!(matches!(
                agent.configure_provider(refused),
                Err(AgentError::Invalid(_))
            ));
        }
    }

    #[tokio::test]
    async fn explanations_change_the_instructions() {
        let dir = tempfile::tempdir().unwrap();
        let agent = agent(&dir, "http://127.0.0.1:9/v1".into());
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        assert!(!session.explanations);
        let explained = Modes {
            explanations: true,
            ..Modes::default()
        };
        assert!(
            instructions(
                Modes::default(),
                Looking::Yes,
                &kelpy_tools::Account::current(),
                None
            )
            .contains(CONCISE)
        );
        assert!(
            !instructions(
                Modes::default(),
                Looking::Yes,
                &kelpy_tools::Account::current(),
                None
            )
            .contains(EXPLAINED)
        );
        assert!(
            instructions(
                explained,
                Looking::Yes,
                &kelpy_tools::Account::current(),
                None
            )
            .contains(EXPLAINED)
        );
        // Without explanations the model is never shown how to write the panels.
        assert!(
            !instructions(
                Modes::default(),
                Looking::Yes,
                &kelpy_tools::Account::current(),
                None
            )
            .contains("```explanation")
        );

        let session = agent.set_explanations(session.id, true).await.unwrap();
        assert!(session.explanations);
        assert!(agent.sessions().await.unwrap()[0].explanations);
    }

    async fn first_delta(answer: &mut AnswerEvents) {
        while let Some(event) = answer.next().await {
            if matches!(event, ChatEvent::Delta { .. }) {
                return;
            }
        }
        panic!("the answer ended without text");
    }

    fn done(events: &[ChatEvent]) -> (&Message, Option<&str>) {
        match events.last() {
            Some(ChatEvent::Done { message, error, .. }) => (message, error.as_deref()),
            other => panic!("expected the end of the answer, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_answer_under_way_can_be_followed_from_where_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let pieces: &'static [&'static str] = &["one ", "two ", "three"];
        let agent = agent(
            &dir,
            chat_completions(pieces, Duration::from_millis(200)).await,
        );
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        assert!(agent.follow(session.id).is_none());
        let mut answer = agent.send(session.id, "Count", ()).await.unwrap().started();
        first_delta(&mut answer).await;

        let followed = collect(agent.follow(session.id).unwrap()).await;
        let ChatEvent::Started { message } = &followed[0] else {
            panic!("a follower starts from the answer so far, got {followed:?}");
        };
        assert!(message.content.starts_with("one "));
        let rebuilt: String = followed
            .iter()
            .filter_map(|event| match event {
                ChatEvent::Delta { text } => Some(text.as_str()),
                _ => None,
            })
            .fold(message.content.clone(), |text, piece| text + piece);
        assert_eq!(rebuilt, "one two three");
        assert_eq!(done(&followed).0.content, "one two three");
        assert_eq!(done(&collect(answer).await).0.status, Status::Complete);
    }

    #[tokio::test]
    async fn an_answer_stops_at_its_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let piece: &'static str = Box::leak("x".repeat(MAX_ANSWER / 2 + 1).into_boxed_str());
        let pieces: &'static [&'static str] = Box::leak(vec![piece; 3].into_boxed_slice());
        let agent = agent(&dir, chat_completions(pieces, Duration::ZERO).await);
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let events = collect(
            agent
                .send(session.id, "Write a lot", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let (message, error) = done(&events);
        assert_eq!(message.status, Status::Interrupted);
        assert_eq!(message.content.len(), MAX_ANSWER / 2 + 1);
        assert!(
            error.is_some_and(|error| error.contains("limit")),
            "{error:?}"
        );
    }

    /// An Ollama that runs its model `test` with a context window of `window` tokens, and answers "Answered",
    /// reporting the tokens of the request.
    async fn ollama(window: u64) -> FakeServer {
        let running =
            serde_json::json!({ "models": [{ "name": "test", "context_length": window }] });
        FakeServer::start(vec![
            ("GET /api/ps", "200 OK", running.to_string()),
            (CHAT, "200 OK", stream("Answered", Some(900))),
        ])
        .await
    }

    const CHAT: &str = "POST /v1/chat/completions";

    /// A streamed chat completion of `text`, reporting `input_tokens` if given.
    fn stream(text: &str, input_tokens: Option<u64>) -> String {
        let mut events = format!(
            "data: {}\n\ndata: {}\n\n",
            serde_json::json!({ "choices": [{ "delta": { "content": text } }] }),
            serde_json::json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] }),
        );
        if let Some(tokens) = input_tokens {
            let usage = serde_json::json!({ "choices": [], "usage": { "prompt_tokens": tokens } });
            events.push_str(&format!("data: {usage}\n\n"));
        }
        events + "data: [DONE]\n\n"
    }

    /// A streamed chat completion calling `tool` with `arguments`.
    fn calling(tool: &str, arguments: &serde_json::Value) -> String {
        let call = json!({ "choices": [{ "delta": { "tool_calls": [{
            "index": 0, "id": "call_1", "type": "function",
            "function": { "name": tool, "arguments": arguments.to_string() },
        }]}}]});
        let end = json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] });
        format!("data: {call}\n\ndata: {end}\n\ndata: [DONE]\n\n")
    }

    /// A model on Ollama with a large window, answering `text` once its queued answers are used up.
    async fn model(text: &str) -> FakeServer {
        let running = json!({ "models": [{ "name": "test", "context_length": 32_768 }] });
        FakeServer::start(vec![
            ("GET /api/ps", "200 OK", running.to_string()),
            (CHAT, "200 OK", stream(text, None)),
        ])
        .await
    }

    /// The events of `answer` up to its first action in `state`.
    async fn until(answer: &mut AnswerEvents, state: ActionState) -> Action {
        loop {
            match answer.next().await {
                Some(ChatEvent::Action { action }) if action.state == state => return *action,
                Some(_) => {}
                None => panic!("the answer ended without a {state:?} action"),
            }
        }
    }

    #[tokio::test]
    async fn an_action_waits_for_approval_and_what_it_gave_goes_back_to_the_model() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::write(folder.path().join("nginx.conf"), "worker_processes 2;").unwrap();
        let server = model("The folder holds nginx.conf.").await;
        let listing = json!({ "reason": "To see the files", "path": folder.path() });
        server.respond_once(CHAT, "200 OK", calling("list_directory", &listing));
        let agent = agent(&dir, format!("{}/v1", server.url));
        // Read-only / Ask, the defaults.
        let session = agent.create_session(None, Modes::default()).await.unwrap();

        let mut answer = agent
            .send(session.id, "What is in the folder?", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        assert_eq!(waiting.summary, format!("List {}", folder.path().display()));
        assert_eq!(waiting.reason, "To see the files");
        assert_eq!(waiting.command, None);
        assert!(matches!(
            agent
                .decide(session.id, waiting.id + 1, true, None, false)
                .await,
            Err(AgentError::NotWaiting)
        ));
        agent
            .decide(session.id, waiting.id, true, None, false)
            .await
            .unwrap();
        let done = until(&mut answer, ActionState::Done).await;
        assert!(
            done.output.contains("nginx.conf  19 bytes"),
            "{}",
            done.output
        );
        let rest = collect(answer).await;
        assert!(matches!(rest.last(), Some(ChatEvent::Done { message, .. })
            if message.content == "The folder holds nginx.conf."
                && message.status == Status::Complete
                && message.actions.len() == 1));

        let requests = chat_requests(&server);
        assert_eq!(requests.len(), 2);
        assert!(requests[0].contains("\"tools\":[") && requests[0].contains("list_directory"));
        assert!(requests[1].contains("\"tool_call_id\":\"call_1\""));
        assert!(requests[1].contains("nginx.conf  19 bytes"));
        // The Command log stays with the conversation.
        let stored = agent.messages(session.id).await.unwrap();
        assert_eq!(stored[1].actions[0].state, ActionState::Done);
        assert_eq!(stored[1].actions[0].output, done.output);
    }

    #[tokio::test]
    async fn a_message_sent_while_the_model_works_is_read_at_its_next_step() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let server = model("The folder holds nginx.conf; the logs are clean.").await;
        let listing = json!({ "reason": "To see the files", "path": folder.path() });
        server.respond_once(CHAT, "200 OK", calling("list_directory", &listing));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let mut events = agent.subscribe();

        let mut answer = agent
            .send(session.id, "What is in the folder?", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        let Ok(Sent::Queued(queued)) = agent.send(session.id, "Check the logs too", ()).await
        else {
            panic!("a message sent meanwhile waits for the answer");
        };
        agent
            .decide(session.id, waiting.id, true, None, false)
            .await
            .unwrap();
        let rest = collect(answer).await;

        // The answer ends where the message was taken, and a new one goes on after it, in the same stream.
        let shown: Vec<String> = rest
            .iter()
            .filter_map(|event| match event {
                ChatEvent::User { message } => Some(format!("user {}", message.content)),
                ChatEvent::Started { message } => Some(format!("started {}", message.id)),
                ChatEvent::Done { message, .. } => {
                    Some(format!("done {} {:?}", message.id, message.status))
                }
                _ => None,
            })
            .collect();
        let stored = agent.messages(session.id).await.unwrap();
        let ids: Vec<i64> = stored.iter().map(|message| message.id).collect();
        assert_eq!(
            shown,
            [
                format!("done {} Complete", ids[1]),
                "user Check the logs too".to_owned(),
                format!("started {}", ids[3]),
                format!("done {} Complete", ids[3]),
            ]
        );
        assert_eq!(stored[1].actions.len(), 1);
        assert_eq!(stored[2].content, "Check the logs too");
        assert_eq!(
            stored[3].content,
            "The folder holds nginx.conf; the logs are clean."
        );
        assert!(stored[3].actions.is_empty());
        assert!(!agent.is_running(session.id) && agent.queued(session.id).is_empty());

        // The model read what the action gave, then the message, in the request after the action.
        let requests = chat_requests(&server);
        assert_eq!(requests.len(), 2);
        let (result, message) = (
            requests[1].find("\"tool_call_id\":\"call_1\"").unwrap(),
            requests[1].find("Check the logs too").unwrap(),
        );
        assert!(result < message, "{}", requests[1]);

        // The interfaces saw the message wait, then go, and one answer start and end.
        let mut seen = Vec::new();
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(100), events.next()).await
        {
            match event {
                Event::QueueChanged {
                    queued: waiting,
                    returned,
                    ..
                } => seen.push(format!("queue {} {}", waiting.len(), returned.len())),
                Event::AnswerStarted { .. } => seen.push("started".into()),
                Event::AnswerEnded { .. } => seen.push("ended".into()),
                _ => {}
            }
        }
        assert_eq!(seen, ["started", "queue 1 0", "queue 0 0", "ended"]);
        assert_eq!(queued.content, "Check the logs too");
    }

    #[tokio::test]
    async fn a_message_sent_while_the_model_answers_is_answered_next() {
        let dir = tempfile::tempdir().unwrap();
        let pieces: &'static [&'static str] = &["one ", "two ", "three"];
        let agent = agent(
            &dir,
            chat_completions(pieces, Duration::from_millis(100)).await,
        );
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let mut answer = agent.send(session.id, "Count", ()).await.unwrap().started();
        first_delta(&mut answer).await;
        assert!(matches!(
            agent.send(session.id, "Again", ()).await,
            Ok(Sent::Queued(_))
        ));
        let mut events = Vec::new();
        while let Some(event) = answer.next().await {
            let next = matches!(event, ChatEvent::Started { .. });
            events.push(event);
            if next {
                break;
            }
        }
        // An interface that follows the answer from here shows the message it goes on after first.
        let mut followed = agent.follow(session.id).unwrap();
        assert!(
            matches!(followed.next().await, Some(ChatEvent::User { message }) if message.content == "Again")
        );
        assert!(matches!(
            followed.next().await,
            Some(ChatEvent::Started { .. })
        ));
        events.extend(collect(answer).await);
        let ends: Vec<Status> = events
            .iter()
            .filter_map(|event| match event {
                ChatEvent::Done { message, .. } => Some(message.status),
                _ => None,
            })
            .collect();
        assert_eq!(ends, [Status::Complete, Status::Complete]);
        let stored: Vec<String> = agent
            .messages(session.id)
            .await
            .unwrap()
            .into_iter()
            .map(|message| message.content)
            .collect();
        assert_eq!(stored, ["Count", "one two three", "Again", "one two three"]);
        assert!(!agent.is_running(session.id));
    }

    #[tokio::test]
    async fn a_message_taken_back_is_not_sent_and_returns_to_the_administrator() {
        let dir = tempfile::tempdir().unwrap();
        let pieces: &'static [&'static str] = &["one ", "two ", "three"];
        let agent = agent(
            &dir,
            chat_completions(pieces, Duration::from_millis(100)).await,
        );
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let mut answer = agent.send(session.id, "Count", ()).await.unwrap().started();
        first_delta(&mut answer).await;
        let Ok(Sent::Queued(queued)) = agent.send(session.id, "Again", ()).await else {
            panic!("a message sent meanwhile waits for the answer");
        };
        let mut events = agent.subscribe();
        assert_eq!(agent.unqueue(session.id, queued.id).unwrap(), queued);
        assert!(matches!(
            agent.unqueue(session.id, queued.id),
            Err(AgentError::NotQueued)
        ));
        assert!(
            matches!(events.next().await, Some(Event::QueueChanged { queued: waiting, returned, .. })
            if waiting.is_empty() && returned == [queued.clone()])
        );
        collect(answer).await;
        assert_eq!(agent.messages(session.id).await.unwrap().len(), 2);
        // There are at most so many.
        let mut answer = agent.send(session.id, "Count", ()).await.unwrap().started();
        first_delta(&mut answer).await;
        for _ in 0..turns::MAX_QUEUED {
            assert!(matches!(
                agent.send(session.id, "More", ()).await,
                Ok(Sent::Queued(_))
            ));
        }
        assert!(matches!(
            agent.send(session.id, "More", ()).await,
            Err(AgentError::Invalid(_))
        ));
        assert!(agent.cancel(session.id));
        collect(answer).await;
        assert!(agent.queued(session.id).is_empty());
    }

    #[tokio::test]
    async fn a_denied_action_is_reported_and_switching_to_auto_stops_the_questions() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let server = model("Looked again.").await;
        let listing = calling(
            "list_directory",
            &json!({ "reason": "Files", "path": folder.path() }),
        );
        for queued in [
            listing.clone(),
            stream("I could not look.", None),
            listing.clone(),
            stream("Looked.", None),
            listing,
        ] {
            server.respond_once(CHAT, "200 OK", queued);
        }
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent.create_session(None, Modes::default()).await.unwrap();

        let mut answer = agent.send(session.id, "Look", ()).await.unwrap().started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        agent
            .decide(session.id, waiting.id, false, None, false)
            .await
            .unwrap();
        until(&mut answer, ActionState::Denied).await;
        collect(answer).await;
        assert!(chat_requests(&server)[1].contains("The administrator denied this action."));

        let mut answer = agent
            .send(session.id, "Look now", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        // Switching to Auto from the question approves it, and the next looks do not ask.
        agent
            .decide(session.id, waiting.id, true, Some(Approval::Auto), false)
            .await
            .unwrap();
        until(&mut answer, ActionState::Done).await;
        collect(answer).await;
        assert_eq!(agent.sessions().await.unwrap()[0].approval, Approval::Auto);

        let events = collect(agent.send(session.id, "Again", ()).await.unwrap().started()).await;
        let states: Vec<ActionState> = events
            .iter()
            .filter_map(|event| match event {
                ChatEvent::Action { action } => Some(action.state),
                _ => None,
            })
            .collect();
        assert!(!states.contains(&ActionState::Waiting), "{states:?}");
        assert_eq!(states.last(), Some(&ActionState::Done));
    }

    #[tokio::test]
    async fn in_auto_a_file_change_runs_backed_up_and_its_result_goes_to_the_model() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let path = folder.path().join("app.ini");
        fs::write(&path, "debug = true\n").unwrap();
        let server = model("Debugging is off.").await;
        let edit = json!({ "reason": "To turn debugging off", "path": path, "old": "true", "new": "false" });
        server.respond_once(CHAT, "200 OK", calling("edit_file", &edit));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let modes = Modes {
            access: Access::Full,
            approval: Approval::Auto,
            ..Modes::default()
        };
        let session = agent.create_session(None, modes).await.unwrap();

        let events = collect(
            agent
                .send(session.id, "Turn debugging off", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let actions: Vec<&Action> = events
            .iter()
            .filter_map(|event| match event {
                ChatEvent::Action { action } => Some(action.as_ref()),
                _ => None,
            })
            .collect();
        assert!(
            actions
                .iter()
                .all(|action| action.state != ActionState::Waiting)
        );
        let done = actions.last().unwrap();
        assert_eq!(done.state, ActionState::Done, "{:?}", done.error);
        let change = done.change.as_ref().unwrap();
        assert!(
            change.diff.contains("-debug = true\n+debug = false"),
            "{}",
            change.diff
        );
        assert_eq!(change.floor, None);
        assert_eq!(fs::read_to_string(&path).unwrap(), "debug = false\n");
        let backups = dir.path().join("data").join("backups");
        assert_eq!(fs::read_dir(backups).unwrap().count(), 1);
        let requests = chat_requests(&server);
        assert!(requests[0].contains("\"edit_file\""));
        assert!(requests[1].contains("Backed up to"));
    }

    #[tokio::test]
    async fn read_only_offers_no_change_and_refuses_one_asked_for() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let path = folder.path().join("new.txt");
        let server = model("I cannot.").await;
        let write = json!({ "reason": "To create it", "path": path, "content": "hello" });
        server.respond_once(CHAT, "200 OK", calling("write_file", &write));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let modes = Modes {
            approval: Approval::Auto,
            ..Modes::default()
        };
        let session = agent.create_session(None, modes).await.unwrap();

        let mut answer = agent
            .send(session.id, "Create it", ())
            .await
            .unwrap()
            .started();
        let denied = until(&mut answer, ActionState::Denied).await;
        assert!(
            denied
                .error
                .unwrap()
                .contains("changing the system needs Full")
        );
        collect(answer).await;
        assert!(!path.exists());
        let request = &chat_requests(&server)[0];
        assert!(request.contains("\"read_file\"") && !request.contains("\"write_file\""));
    }

    #[tokio::test]
    async fn kelpys_own_model_is_never_offered_upload_file_and_cannot_call_it() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let staging = folder.path().join(kelpy_tools::upload::STAGING);
        fs::create_dir_all(&staging).unwrap();
        let staged = staging.join("0123");
        fs::write(&staged, b"\x00\xffbinary").unwrap();
        let target = folder.path().join("placed.bin");
        let server = model("I cannot.").await;
        let upload = json!({
            "reason": "To place it", "path": target, "staged": staged, "size": 8,
            "sha256": "0".repeat(64),
        });
        server.respond_once(CHAT, "200 OK", calling("upload_file", &upload));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let modes = Modes {
            access: Access::Full,
            approval: Approval::Auto,
            ..Modes::default()
        };
        let session = agent.create_session(None, modes).await.unwrap();

        let mut answer = agent
            .send(session.id, "Place it", ())
            .await
            .unwrap()
            .started();
        let failed = until(&mut answer, ActionState::Failed).await;
        let error = failed.error.unwrap();
        assert!(error.contains("only for a minion's clients"), "{error}");
        collect(answer).await;
        assert!(!target.exists() && staged.exists());
        let request = &chat_requests(&server)[0];
        assert!(request.contains("\"write_file\"") && !request.contains("upload_file"));
    }

    #[tokio::test]
    async fn a_change_where_a_mistake_could_lock_the_administrator_out_asks_even_in_auto() {
        let dir = tempfile::tempdir().unwrap();
        let path = if cfg!(windows) {
            std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("kelpy-test.txt")
        } else {
            std::path::PathBuf::from("/etc/fstab")
        };
        let server = model("Left as it is.").await;
        let write = json!({ "reason": "A test", "path": path, "content": "kelpy test\n" });
        server.respond_once(CHAT, "200 OK", calling("write_file", &write));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let modes = Modes {
            access: Access::Full,
            approval: Approval::Auto,
            ..Modes::default()
        };
        let session = agent.create_session(None, modes).await.unwrap();

        let mut answer = agent
            .send(session.id, "Change it", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        assert!(
            waiting
                .change
                .unwrap()
                .floor
                .unwrap()
                .contains("explicit approval")
        );
        agent
            .decide(session.id, waiting.id, false, None, false)
            .await
            .unwrap();
        until(&mut answer, ActionState::Denied).await;
        collect(answer).await;
        if cfg!(windows) {
            assert!(!path.exists());
        }
    }

    #[tokio::test]
    async fn always_approve_runs_the_next_commands_of_that_kind_of_risk_until_revoked() {
        let dir = tempfile::tempdir().unwrap();
        for file in ["first.txt", "second.txt", "third.txt"] {
            std::fs::write(dir.path().join(file), "old").unwrap();
        }
        let server = model("Done.").await;
        let agent = agent(&dir, format!("{}/v1", server.url));
        let call = |text: &str| {
            let command =
                json!({ "reason": "To tidy up", "command": text, "directory": dir.path() });
            server.respond_once(CHAT, "200 OK", calling("run_command", &command));
        };
        let session = agent
            .create_session(
                None,
                Modes {
                    access: Access::Full,
                    approval: Approval::Auto,
                    ..Modes::default()
                },
            )
            .await
            .unwrap();
        let mut events = agent.subscribe();

        // A deletion asks; approved with "Always approve", it runs and the conversation keeps the kind.
        call("rm first.txt");
        let mut answer = agent
            .send(session.id, "Remove first", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        assert_eq!(waiting.risk_kind.as_deref(), Some("deletes"));
        assert_eq!(waiting.always, None);
        agent
            .decide(session.id, waiting.id, true, None, true)
            .await
            .unwrap();
        let ran = until(&mut answer, ActionState::Done).await;
        assert_eq!(
            ran.always,
            Some(Always::Approved),
            "approved by hand, with Always approve"
        );
        collect(answer).await;
        assert!(!dir.path().join("first.txt").exists());
        let approved = agent.sessions().await.unwrap()[0].always_approved.clone();
        assert_eq!(approved.len(), 1);
        assert_eq!(
            (
                approved[0].risk.as_str(),
                approved[0].label.as_str(),
                approved[0].ran
            ),
            ("deletes", "Deleting files or folders", 0)
        );

        // The next deletion runs without asking, says so, and is counted.
        call("rm second.txt");
        let mut answer = agent
            .send(session.id, "Remove second", ())
            .await
            .unwrap()
            .started();
        let ran = until(&mut answer, ActionState::Done).await;
        assert_eq!(ran.always, Some(Always::Ran));
        collect(answer).await;
        assert!(!dir.path().join("second.txt").exists());
        assert_eq!(agent.sessions().await.unwrap()[0].always_approved[0].ran, 1);
        let mut counted = false;
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(50), events.next()).await
        {
            if let Event::SessionChanged { session } = event {
                counted |= session
                    .always_approved
                    .first()
                    .is_some_and(|always| always.ran == 1);
            }
        }
        assert!(counted, "every interface hears of the count");

        // Another kind of risk still asks.
        call("reboot");
        let mut answer = agent
            .send(session.id, "Restart it", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        assert_eq!(waiting.risk_kind.as_deref(), Some("power"));
        agent
            .decide(session.id, waiting.id, false, None, false)
            .await
            .unwrap();
        until(&mut answer, ActionState::Denied).await;
        collect(answer).await;

        // A deletion that does something else risky too asks for that.
        call("rm third.txt; reboot");
        let mut answer = agent
            .send(session.id, "Remove third and restart", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        assert_eq!(waiting.risk_kind.as_deref(), Some("power"));
        agent
            .decide(session.id, waiting.id, false, None, false)
            .await
            .unwrap();
        until(&mut answer, ActionState::Denied).await;
        collect(answer).await;
        assert!(dir.path().join("third.txt").exists());

        // Out of Auto, "Always approve" is refused, nothing is kept, and the question stands.
        agent.set_approval(session.id, Approval::Ask).await.unwrap();
        call("reboot");
        let mut answer = agent
            .send(session.id, "Restart it", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        assert!(matches!(
            agent.decide(session.id, waiting.id, true, None, true).await,
            Err(AgentError::Invalid(_))
        ));
        assert_eq!(agent.sessions().await.unwrap()[0].always_approved.len(), 1);
        agent
            .decide(session.id, waiting.id, false, None, false)
            .await
            .unwrap();
        until(&mut answer, ActionState::Denied).await;
        collect(answer).await;
        agent
            .set_approval(session.id, Approval::Auto)
            .await
            .unwrap();

        // Revoked, a deletion asks again.
        let revoked = agent.revoke_always(session.id, "deletes").await.unwrap();
        assert!(revoked.always_approved.is_empty());
        call("rm third.txt");
        let mut answer = agent
            .send(session.id, "Remove third", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        agent
            .decide(session.id, waiting.id, false, None, false)
            .await
            .unwrap();
        until(&mut answer, ActionState::Denied).await;
        collect(answer).await;
        assert!(dir.path().join("third.txt").exists());
    }

    #[tokio::test]
    async fn in_auto_with_full_a_command_the_model_wrote_runs_unless_it_looks_risky() {
        let dir = tempfile::tempdir().unwrap();
        let server = model("It printed hello.").await;
        let agent = agent(&dir, format!("{}/v1", server.url));
        let call = |text: &str| {
            let command =
                json!({ "reason": "To check the shell", "command": text, "directory": dir.path() });
            server.respond_once(CHAT, "200 OK", calling("run_command", &command));
        };
        let session = |access| {
            agent.create_session(
                None,
                Modes {
                    access,
                    approval: Approval::Auto,
                    ..Modes::default()
                },
            )
        };

        // Full and Auto: an ordinary command runs without asking.
        let full = session(Access::Full).await.unwrap();
        call("echo hello");
        let mut answer = agent
            .send(full.id, "Say hello", ())
            .await
            .unwrap()
            .started();
        let done = until(&mut answer, ActionState::Done).await;
        assert_eq!(
            (done.summary, done.command.as_deref()),
            (
                format!("Run a command in {}", dir.path().display()),
                Some("echo hello")
            )
        );
        assert_eq!((done.exit_code, done.output.as_str()), (Some(0), "hello"));
        assert_eq!(done.risk, None);
        collect(answer).await;
        let requests = chat_requests(&server);
        assert!(requests[0].contains(CHANGING.split(". ").next().unwrap()));
        assert!(requests[1].contains("hello"));

        // One that looks like it deletes files asks, saying why.
        call("rm -rf old-site");
        let mut answer = agent
            .send(full.id, "Remove the old site", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        assert!(
            waiting
                .risk
                .as_deref()
                .unwrap()
                .starts_with("File deletion tasks")
        );
        agent
            .decide(full.id, waiting.id, false, None, false)
            .await
            .unwrap();
        until(&mut answer, ActionState::Denied).await;
        collect(answer).await;

        // Read-only and Auto: a command asks, whatever it looks like.
        let read_only = session(Access::ReadOnly).await.unwrap();
        call("echo hello");
        let mut answer = agent
            .send(read_only.id, "Say hello", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        agent
            .decide(read_only.id, waiting.id, false, None, false)
            .await
            .unwrap();
        until(&mut answer, ActionState::Denied).await;
        collect(answer).await;
    }

    #[tokio::test]
    async fn the_administrator_stops_one_command_and_the_answer_goes_on() {
        let dir = tempfile::tempdir().unwrap();
        let server = model("It was stopped.").await;
        let long = if cfg!(windows) {
            "'Copying'; Start-Sleep -Seconds 120"
        } else {
            "echo Copying; sleep 120"
        };
        let command =
            json!({ "reason": "A long backup", "command": long, "directory": dir.path() });
        server.respond_once(CHAT, "200 OK", calling("run_command", &command));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent.create_session(None, Modes::default()).await.unwrap();

        let mut answer = agent
            .send(session.id, "Back it up", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        assert!(matches!(
            agent.stop_action(session.id, waiting.id),
            Err(AgentError::NotRunning)
        ));
        agent
            .decide(session.id, waiting.id, true, None, false)
            .await
            .unwrap();
        let mut running = until(&mut answer, ActionState::Running).await;
        assert!(running.started_at.is_some());
        // What it prints shows while it runs.
        while running.output.is_empty() {
            running = until(&mut answer, ActionState::Running).await;
        }
        assert_eq!(running.output, "Copying");
        agent.stop_action(session.id, running.id).unwrap();
        let failed = until(&mut answer, ActionState::Failed).await;
        assert_eq!(
            (failed.error.as_deref(), failed.output.as_str()),
            (Some("stopped by the administrator"), "Copying")
        );
        let rest = collect(answer).await;
        assert!(matches!(rest.last(), Some(ChatEvent::Done { message, .. })
            if message.content == "It was stopped." && message.status == Status::Complete));
        assert!(chat_requests(&server)[1].contains(
            "It did not complete: stopped by the administrator. Its output until then:\\nCopying"
        ));
    }

    #[tokio::test]
    async fn without_access_no_tools_are_offered() {
        let dir = tempfile::tempdir().unwrap();
        let server = model("Run `df -h`.").await;
        let agent = agent(&dir, format!("{}/v1", server.url));
        let modes = Modes {
            access: Access::None,
            ..Modes::default()
        };
        let session = agent.create_session(None, modes).await.unwrap();
        collect(
            agent
                .send(session.id, "Disks?", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let request = &chat_requests(&server)[0];
        assert!(!request.contains("\"tools\""));
        assert!(request.contains("has not let you look at the system"));
    }

    #[tokio::test]
    async fn stopping_while_an_action_waits_ends_the_answer() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let server = model("Never asked for.").await;
        let listing = json!({ "reason": "Files", "path": folder.path() });
        server.respond_once(CHAT, "200 OK", calling("list_directory", &listing));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent.create_session(None, Modes::default()).await.unwrap();

        let mut answer = agent.send(session.id, "Look", ()).await.unwrap().started();
        until(&mut answer, ActionState::Waiting).await;
        assert!(agent.cancel(session.id));
        let rest = collect(answer).await;
        assert!(matches!(rest.last(), Some(ChatEvent::Done { message, .. })
            if message.status == Status::Interrupted));
        let action = &agent.messages(session.id).await.unwrap()[1].actions[0];
        assert_eq!(action.state, ActionState::Failed);
        assert_eq!(action.error.as_deref(), Some("stopped before it ran"));
        assert_eq!(chat_requests(&server).len(), 1);
    }

    #[tokio::test]
    async fn setting_access_to_none_denies_the_action_waiting() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::write(folder.path().join("secret.txt"), "the content").unwrap();
        let server = model("Nothing read.").await;
        let reading = json!({ "reason": "To read it", "path": folder.path().join("secret.txt") });
        server.respond_once(CHAT, "200 OK", calling("read_file", &reading));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent.create_session(None, Modes::default()).await.unwrap();

        let mut answer = agent
            .send(session.id, "Read it", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        agent.set_access(session.id, Access::None).await.unwrap();
        // A tab that still shows the question.
        assert!(matches!(
            agent
                .decide(session.id, waiting.id, true, None, false)
                .await,
            Err(AgentError::NotWaiting)
        ));
        let denied = until(&mut answer, ActionState::Denied).await;
        assert_eq!(
            denied.error.as_deref(),
            Some("System access is None in this conversation")
        );
        collect(answer).await;
        assert!(!chat_requests(&server)[1].contains("the content"));
    }

    #[tokio::test]
    async fn an_approval_runs_nothing_once_access_is_none() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::write(folder.path().join("secret.txt"), "the content").unwrap();
        let server = model("Nothing read.").await;
        let reading = json!({ "reason": "To read it", "path": folder.path().join("secret.txt") });
        server.respond_once(CHAT, "200 OK", calling("read_file", &reading));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent.create_session(None, Modes::default()).await.unwrap();

        let mut answer = agent
            .send(session.id, "Read it", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        // Access changed while the approval was on its way: what is stored decides.
        let id = session.id;
        agent
            .store
            .call(move |store| store.set_access(id, Access::None))
            .await
            .unwrap();
        agent
            .decide(session.id, waiting.id, true, None, false)
            .await
            .unwrap();
        let denied = until(&mut answer, ActionState::Denied).await;
        assert_eq!(denied.output, "");
        collect(answer).await;
        assert!(!chat_requests(&server)[1].contains("the content"));
        let stored = &agent.messages(session.id).await.unwrap()[1].actions[0];
        assert_eq!(stored.state, ActionState::Denied);
    }

    #[tokio::test]
    async fn a_decision_refused_changes_no_mode() {
        let dir = tempfile::tempdir().unwrap();
        let agent = agent(&dir, "http://127.0.0.1:9/v1".into());
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        assert!(matches!(
            agent
                .decide(session.id, 1, true, Some(Approval::Auto), false)
                .await,
            Err(AgentError::NotWaiting)
        ));
        assert_eq!(agent.sessions().await.unwrap()[0].approval, Approval::Ask);
    }

    #[tokio::test]
    async fn the_question_stands_if_the_mode_chosen_with_it_cannot_be_saved() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let home = Home::init(dir.path()).unwrap();
        let path = home.data_dir().join("kelpy.db");
        let server = model("Looked.").await;
        let listing = json!({ "reason": "Files", "path": folder.path() });
        server.respond_once(CHAT, "200 OK", calling("list_directory", &listing));
        let provider = ProviderConfig {
            kind: Kind::Ollama,
            model: "test".into(),
            base_url: Some(format!("{}/v1", server.url)),
            service: None,
        };
        let store = Store::open(&path).unwrap();
        let agent = Agent::new(&home, store, Some(provider), Endpoints::default()).unwrap();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER no_mode_save BEFORE UPDATE OF approval ON sessions
                 BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )
            .unwrap();
        let session = agent.create_session(None, Modes::default()).await.unwrap();

        let mut answer = agent.send(session.id, "Look", ()).await.unwrap().started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        assert!(matches!(
            agent
                .decide(session.id, waiting.id, true, Some(Approval::Auto), false)
                .await,
            Err(AgentError::Store(_))
        ));
        agent
            .decide(session.id, waiting.id, true, None, false)
            .await
            .unwrap();
        until(&mut answer, ActionState::Done).await;
        collect(answer).await;
        assert_eq!(agent.sessions().await.unwrap()[0].approval, Approval::Ask);
    }

    #[tokio::test]
    async fn a_minion_call_runs_through_the_conversation_and_shows_as_its_action() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(folder.path().join("seen.txt"), "x").unwrap();
        let server = model("Never asked.").await;
        let agent = agent(&dir, format!("{}/v1", server.url));
        let mut events = agent.subscribe();
        let served = |name: &str| agent.minion_tools().iter().any(|tool| tool.name == name);
        assert!(served("list_directory") && served("write_file") && served("remember"));
        assert!(!served("propose_plan"));

        // Its modes are those chosen for new clients, then the administrator's to change.
        let chosen = agent
            .minion_conversation(
                "trusted@pc",
                Modes {
                    access: Access::Full,
                    approval: Approval::Auto,
                    ..Modes::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            (chosen.access, chosen.approval),
            (Access::Full, Approval::Auto)
        );
        let session = agent
            .minion_conversation("controller@pc", Modes::default())
            .await
            .unwrap();
        assert_eq!(session.title, "Minion: controller@pc");
        assert_eq!(
            (session.access, session.approval),
            (Access::ReadOnly, Approval::Ask)
        );
        // A call asks, as the model's would: the waiting action is told, and the decision given back.
        let conversation = session.id;
        let trust = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let call = |name: &'static str, arguments: String, approve: Option<bool>| {
            let agent = Arc::clone(&agent);
            let trust = Arc::clone(&trust);
            async move {
                let (waiting, waited) = tokio::sync::oneshot::channel();
                let call = tokio::spawn({
                    let agent = Arc::clone(&agent);
                    async move {
                        agent
                            .minion_call(
                                conversation,
                                "controller@pc",
                                (name, arguments),
                                trust,
                                waiting,
                            )
                            .await
                    }
                });
                if let Some(approve) = approve {
                    let action = waited.await.unwrap();
                    assert_eq!(action.tool, name);
                    assert_eq!(agent.waiting(), [conversation]);
                    agent
                        .decide(conversation, action.id, approve, None, false)
                        .await
                        .unwrap();
                }
                call.await.unwrap()
            }
        };
        let arguments = json!({ "reason": "Files", "path": folder.path() }).to_string();
        let result = call("list_directory", arguments, Some(true)).await.unwrap();
        assert!(!result.is_error, "{result:?}");
        assert!(result.text.contains("seen.txt"), "{}", result.text);
        assert_eq!(result.action.state, ActionState::Done);

        // Shown as an answer of its own, with the action, and no model asked.
        let id = session.id;
        let messages = agent
            .store
            .call(move |store| store.messages(id))
            .await
            .unwrap();
        assert_eq!(messages[0].content, "controller@pc calls list_directory");
        assert_eq!(messages[1].model.as_deref(), Some("minion"));
        assert_eq!(messages[1].status, Status::Complete);
        assert_eq!(messages[1].actions.len(), 1);
        assert!(chat_requests(&server).is_empty());
        assert!(agent.waiting().is_empty());
        let mut seen = Vec::new();
        let mut told = Vec::new();
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(100), events.next()).await
        {
            seen.push(event.name());
            if let Event::ApprovalsWaiting { sessions } = event {
                told.push(sessions);
            }
        }
        assert!(
            seen.contains(&"answer_started") && seen.contains(&"answer_ended"),
            "{seen:?}"
        );
        // The interfaces are told the conversation waits, then that none does.
        assert_eq!(told, [vec![conversation], vec![]]);

        // Denied, it does not run.
        let arguments = json!({ "reason": "Files", "path": folder.path() }).to_string();
        let denied = call("list_directory", arguments, Some(false))
            .await
            .unwrap();
        assert!(denied.is_error);
        assert_eq!(denied.action.state, ActionState::Denied);

        // A client's note says whose it is.
        let note = json!({ "page": "nginx", "note": "The site is in /srv/www." }).to_string();
        let noted = call("remember", note, Some(true)).await.unwrap();
        assert!(!noted.is_error, "{noted:?}");
        let page = json!({ "page": "nginx" }).to_string();
        let read = call("read_memory", page, Some(true)).await.unwrap();
        assert!(
            read.text
                .contains("by controller@pc: The site is in /srv/www."),
            "{}",
            read.text
        );

        // A change in Read-only is denied without asking, as the model's would be.
        let path = folder.path().join("new.txt");
        let write = json!({ "reason": "Test", "path": path, "content": "x" }).to_string();
        let refused = call("write_file", write, None).await.unwrap();
        assert_eq!(refused.action.state, ActionState::Denied, "{refused:?}");
        assert!(!path.exists());

        // Full trust: the same change runs without asking, despite Read-only, and says so.
        trust.store(true, std::sync::atomic::Ordering::SeqCst);
        let write = json!({ "reason": "Test", "path": path, "content": "x" }).to_string();
        let trusted = call("write_file", write, None).await.unwrap();
        assert_eq!(trusted.action.state, ActionState::Done, "{trusted:?}");
        assert_eq!(trusted.action.always, Some(Always::Trusted));
        assert!(path.exists());
        // In Ask a read asks too: let through as well, and marked.
        let arguments = json!({ "reason": "Files", "path": folder.path() }).to_string();
        let read = call("list_directory", arguments, None).await.unwrap();
        assert_eq!(read.action.state, ActionState::Done, "{read:?}");
        assert_eq!(read.action.always, Some(Always::Trusted));
        // Off, the conversation's own modes decide at once: they never changed.
        trust.store(false, std::sync::atomic::Ordering::SeqCst);
        let other = folder.path().join("other.txt");
        let write = json!({ "reason": "Test", "path": other, "content": "x" }).to_string();
        let refused = call("write_file", write, None).await.unwrap();
        assert_eq!(refused.action.state, ActionState::Denied, "{refused:?}");
        assert!(!other.exists());
        let modes = agent
            .store
            .call(move |store| store.session(conversation))
            .await
            .unwrap();
        assert_eq!(
            (modes.access, modes.approval),
            (Access::ReadOnly, Approval::Ask)
        );

        // A tool not served is refused.
        let (waiting, _) = tokio::sync::oneshot::channel();
        let unknown = agent
            .minion_call(
                session.id,
                "controller@pc",
                ("propose_plan", "{}".into()),
                Arc::default(),
                waiting,
            )
            .await;
        assert!(
            matches!(unknown, Err(AgentError::Invalid(_))),
            "{unknown:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_answer_keeps_why_and_notes_it_in_the_provider_log() {
        let dir = tempfile::tempdir().unwrap();
        let server = model("Never written.").await;
        server.respond_once(
            CHAT,
            "500 Internal Server Error",
            r#"{"error":{"message":"The model is overloaded"}}"#.to_owned(),
        );
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent.create_session(None, Modes::default()).await.unwrap();

        let events = collect(agent.send(session.id, "Hello", ()).await.unwrap().started()).await;
        let (message, error) = done(&events);
        assert_eq!(message.status, Status::Failed);
        let error = error.unwrap().to_owned();
        assert!(error.contains("The model is overloaded"), "{error}");
        assert_eq!(message.ending.as_deref(), Some(error.as_str()));
        // Kept: it shows after a reload too.
        let id = session.id;
        let stored = agent
            .store
            .call(move |store| store.messages(id))
            .await
            .unwrap();
        assert_eq!(stored[1].ending.as_deref(), Some(error.as_str()));
        let log = std::fs::read_to_string(
            Home::init(dir.path())
                .unwrap()
                .logs_dir()
                .join("provider.log"),
        )
        .unwrap();
        assert!(
            log.contains(&format!(
                "conversation {id}, answer {}, model test: failed: {error}",
                stored[1].id
            )),
            "{log}"
        );

        // An answer that ends well notes nothing.
        let events = collect(agent.send(session.id, "Again", ()).await.unwrap().started()).await;
        assert_eq!(done(&events).0.ending, None);
        let after = std::fs::read_to_string(
            Home::init(dir.path())
                .unwrap()
                .logs_dir()
                .join("provider.log"),
        )
        .unwrap();
        assert_eq!(after.lines().count(), 1);
    }

    #[tokio::test]
    async fn an_action_that_cannot_be_saved_ends_the_answer_as_failed() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let home = Home::init(dir.path()).unwrap();
        let path = home.data_dir().join("kelpy.db");
        let server = model("Never written.").await;
        let listing = json!({ "reason": "Files", "path": folder.path() });
        server.respond_once(CHAT, "200 OK", calling("list_directory", &listing));
        let provider = ProviderConfig {
            kind: Kind::Ollama,
            model: "test".into(),
            base_url: Some(format!("{}/v1", server.url)),
            service: None,
        };
        let store = Store::open(&path).unwrap();
        let agent = Agent::new(&home, store, Some(provider), Endpoints::default()).unwrap();
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER no_action_save BEFORE UPDATE ON actions
                 BEGIN SELECT RAISE(ABORT, 'injected failure'); END;",
            )
            .unwrap();
        let modes = Modes {
            approval: Approval::Auto,
            ..Modes::default()
        };
        let session = agent.create_session(None, modes).await.unwrap();

        let events = collect(agent.send(session.id, "Look", ()).await.unwrap().started()).await;
        let (message, error) = done(&events);
        assert_eq!(message.status, Status::Failed);
        assert!(
            error.is_some_and(|error| error.contains("could not be saved")),
            "{error:?}"
        );
        assert!(!events.iter().any(|event| matches!(event,
            ChatEvent::Action { action } if action.state == ActionState::Done)));
        // The model is not given a result Kelpy could not record.
        assert_eq!(chat_requests(&server).len(), 1);
    }

    #[test]
    fn each_access_tells_the_model_what_it_may_do() {
        assert!(
            instructions(
                Modes::default(),
                Looking::Yes,
                &kelpy_tools::Account::current(),
                None
            )
            .contains(LOOKING)
        );
        let full = Modes {
            access: Access::Full,
            ..Modes::default()
        };
        let told = instructions(full, Looking::Yes, &kelpy_tools::Account::current(), None);
        assert!(told.contains(CHANGING) && !told.contains(LOOKING));
        // Files that may hold secrets: the rule by its aim, what shows nothing allowed, consent no exception.
        for rule in [LOOKING, CHANGING] {
            assert!(rule.contains("must never reach the AI service"), "{rule}");
            assert!(rule.contains("Never count a pattern on a value"), "{rule}");
            assert!(rule.contains("consent does not change this"), "{rule}");
            assert!(
                !rule.contains("Never use a command to read files"),
                "{rule}"
            );
        }
        assert!(CHANGING.contains("use `edit_file`, never a command"));
        for (looking, words) in [
            (Looking::NotAllowed, "System access is None"),
            (Looking::Unsupported, "This model cannot use tools"),
            (Looking::Exhausted, "answer now with what you found"),
        ] {
            assert!(
                instructions(
                    Modes::default(),
                    looking,
                    &kelpy_tools::Account::current(),
                    None
                )
                .contains(words),
                "{looking:?}"
            );
        }
    }

    fn chat_requests(server: &FakeServer) -> Vec<String> {
        let requests = server.requests().into_iter();
        requests
            .filter(|request| request.starts_with(CHAT))
            .collect()
    }

    /// Stores finished turns in a conversation: each question with its answer.
    async fn seed(agent: &Agent, session_id: i64, turns: &[(&str, &str)]) {
        let turns: Vec<(String, String)> = turns
            .iter()
            .map(|(question, answer)| ((*question).to_owned(), (*answer).to_owned()))
            .collect();
        agent
            .store
            .call(move |store| {
                for (question, answer) in &turns {
                    let turn = store.start_turn(session_id, question, "x", "test")?;
                    store.update_message(turn.answer.id, answer, Status::Complete)?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    /// Three turns of about 1,500 tokens each, beginning with their names: too much for a window of 4,096.
    async fn long_conversation(agent: &Agent, session_id: i64) {
        let long = |name: &str| format!("{name} {}", "x".repeat(3_000));
        let turns = ["FIRST", "SECOND", "THIRD"].map(|name| {
            (
                long(&format!("{name}-QUESTION")),
                long(&format!("{name}-ANSWER")),
            )
        });
        let turns: Vec<(&str, &str)> = turns
            .iter()
            .map(|(question, answer)| (question.as_str(), answer.as_str()))
            .collect();
        seed(agent, session_id, &turns).await;
    }

    /// Uploads a small screenshot, `shot.png`, to `agent`'s files.
    fn upload_screenshot(agent: &Agent) {
        let mut png = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::new(64, 48))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        fs::create_dir_all(agent.files().dir()).unwrap();
        fs::write(agent.files().dir().join("shot.png"), png).unwrap();
    }

    #[tokio::test]
    async fn a_screenshot_is_shown_to_a_model_that_sees_and_its_text_stored_alone() {
        let dir = tempfile::tempdir().unwrap();
        let server = ollama(32_768).await;
        let vision = serde_json::json!({ "capabilities": ["completion", "vision"] });
        server.respond("POST /api/show", "200 OK", vision.to_string());
        let agent = agent(&dir, format!("{}/v1", server.url));
        upload_screenshot(&agent);
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let images = ["shot.png".to_owned()];

        collect(
            agent
                .send_with_images(session.id, "", &images, ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        // The conversation stores the text alone, the image's line first, and is named after the image.
        let stored = &agent.messages(session.id).await.unwrap()[0];
        assert!(
            stored
                .content
                .starts_with("[Image: shot.png, uploaded to `"),
            "{}",
            stored.content
        );
        assert!(
            ["from it by OCR.", "from it by OCR:", "could not be read:"]
                .iter()
                .any(|read| stored.content.contains(read))
        );
        assert_eq!(agent.sessions().await.unwrap()[0].title, "Image: shot.png");
        // The model sees the image, with the image's line and not the text read from it; and again later, while
        // Kelpy runs.
        collect(
            agent
                .send(session.id, "And now?", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        for request in chat_requests(&server) {
            assert_eq!(
                request.matches("data:image/png;base64,").count(),
                1,
                "{request}"
            );
            assert!(
                !["from it by OCR.", "from it by OCR:", "could not be read:"]
                    .iter()
                    .any(|read| request.contains(read))
            );
        }

        // A model that does not see images reads the text alone.
        let dir = tempfile::tempdir().unwrap();
        let server = ollama(32_768).await;
        let text = serde_json::json!({ "capabilities": ["completion"] });
        server.respond("POST /api/show", "200 OK", text.to_string());
        let agent = super::tests::agent(&dir, format!("{}/v1", server.url));
        upload_screenshot(&agent);
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        collect(
            agent
                .send_with_images(session.id, "Why?", &images, ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let request = &chat_requests(&server)[0];
        assert!(!request.contains("image_url"));
        assert!(request.contains("Why?\\n\\n[Image: shot.png"));
        // Only uploaded images.
        let refused = agent
            .send_with_images(session.id, "Why?", &["../config.toml".to_owned()], ())
            .await;
        assert!(matches!(refused, Err(AgentError::Invalid(_))));
    }

    #[tokio::test]
    async fn an_image_that_cannot_be_shown_goes_by_its_text_with_one_that_is() {
        let dir = tempfile::tempdir().unwrap();
        let server = ollama(32_768).await;
        let vision = serde_json::json!({ "capabilities": ["completion", "vision"] });
        server.respond("POST /api/show", "200 OK", vision.to_string());
        let agent = agent(&dir, format!("{}/v1", server.url));
        upload_screenshot(&agent);
        // A GIF of 8000 by 8000 pixels: more than Kelpy shows to a model.
        let mut huge = b"GIF89a\x40\x1f\x40\x1f\x80\x00\x00\x00\x00\x00\xff\xff\xff".to_vec();
        huge.extend_from_slice(b",\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;");
        fs::write(agent.files().dir().join("huge.gif"), huge).unwrap();
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let images = ["shot.png".to_owned(), "huge.gif".to_owned()];

        collect(
            agent
                .send_with_images(session.id, "Why?", &images, ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let request = &chat_requests(&server)[0];
        assert_eq!(request.matches("data:image/").count(), 1, "{request}");
        let huge = &request[request.find("[Image: huge.gif").unwrap()..];
        assert!(
            huge.contains("It cannot be shown to you: 8000×8000 pixels"),
            "{huge}"
        );
        assert!(
            ["from it by OCR.", "from it by OCR:", "could not be read:"]
                .iter()
                .any(|read| huge.contains(read)),
            "{huge}"
        );
        // The image shown goes by its line alone.
        let shot = &request
            [request.find("[Image: shot.png").unwrap()..request.find("[Image: huge.gif").unwrap()];
        assert!(
            !shot.contains("OCR") && !shot.contains("could not be read"),
            "{shot}"
        );
    }

    /// The conversation is busy while its message is prepared, and stopping it then, or deleting it, stops the
    /// preparation and sends nothing.
    #[tokio::test]
    async fn a_message_being_prepared_is_stopped_with_its_answer() {
        struct Dropped(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                let _ = self.0.take().unwrap().send(());
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let server = FakeServer::start(vec![(CHAT, "200 OK", stream("Answered", None))]).await;
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent.create_session(None, Modes::default()).await.unwrap();

        let preparing = |agent: &Arc<Agent>| {
            let (dropped, ended) = tokio::sync::oneshot::channel();
            let agent = Arc::clone(agent);
            let sending = tokio::spawn(async move {
                let settings = agent.providers.ready().await.unwrap();
                let never = async move {
                    let _dropped = Dropped(Some(dropped));
                    std::future::pending::<Result<turns::Outgoing, AgentError>>().await
                };
                agent.turns.send(session.id, never, settings, ()).await
            });
            (sending, ended)
        };
        let busy = |agent: Arc<Agent>| async move {
            for _ in 0..500 {
                if agent.is_running(session.id) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the message was never being prepared");
        };

        let (sending, ended) = preparing(&agent);
        busy(Arc::clone(&agent)).await;
        // A message sent meanwhile waits, and goes back when the first one is stopped.
        let mut events = agent.subscribe();
        assert!(matches!(
            agent.send(session.id, "Again", ()).await,
            Ok(Sent::Queued(_))
        ));
        assert!(agent.cancel(session.id));
        assert!(matches!(sending.await.unwrap(), Err(AgentError::Stopped)));
        let returned = loop {
            if let Some(Event::QueueChanged { returned, .. }) = events.next().await
                && !returned.is_empty()
            {
                break returned;
            }
        };
        assert_eq!(returned[0].content, "Again");
        ended.await.unwrap();
        assert!(!agent.is_running(session.id));
        assert!(agent.messages(session.id).await.unwrap().is_empty());

        let (sending, ended) = preparing(&agent);
        busy(Arc::clone(&agent)).await;
        agent.delete_session(session.id).await.unwrap();
        assert!(matches!(sending.await.unwrap(), Err(AgentError::Deleting)));
        ended.await.unwrap();
        assert!(chat_requests(&server).is_empty());
    }

    #[tokio::test]
    async fn a_long_conversation_is_summarised_for_the_model_and_kept_whole() {
        let dir = tempfile::tempdir().unwrap();
        let server = ollama(4_096).await;
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        long_conversation(&agent, session.id).await;
        // Each older message fills a request to summarise: four parts, each folded into the summary so far.
        for part in 1..=4 {
            let summary = format!("## Server\nDebian 13, part {part}");
            server.respond_once(CHAT, "200 OK", stream(&summary, None));
        }

        let events = collect(
            agent
                .send(session.id, "What next?", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        assert_eq!(
            done(&events),
            (&agent.messages(session.id).await.unwrap()[7], None)
        );
        assert_eq!(done(&events).0.content, "Answered");

        let requests = chat_requests(&server);
        let [summarising @ .., answering] = &requests[..] else {
            unreachable!()
        };
        assert_eq!(summarising.len(), 4);
        assert!(
            summarising
                .iter()
                .all(|request| request.contains("You keep the record"))
        );
        assert!(
            summarising[0].contains("FIRST-QUESTION")
                && !summarising[0].contains("previous-summary")
        );
        assert!(summarising[1].contains(r"<previous-summary>\n## Server\nDebian 13, part 1"));
        assert!(summarising[3].contains("SECOND-ANSWER"));
        assert!(!summarising.concat().contains("THIRD-QUESTION"));
        // The model reads the summary, then the recent turn and the question as they are.
        assert!(
            answering.contains("## Earlier in this conversation") && answering.contains("part 4")
        );
        assert!(!answering.contains("FIRST-QUESTION") && !answering.contains("SECOND-ANSWER"));
        assert!(answering.contains("THIRD-QUESTION") && answering.contains("What next?"));

        let messages = agent.messages(session.id).await.unwrap();
        assert_eq!(messages.len(), 8);
        assert!(
            matches!(events.last(), Some(ChatEvent::Done { summarised_through: Some(through), .. })
            if *through == messages[3].id)
        );
        assert_eq!(
            agent.summarised_through(session.id).await.unwrap(),
            Some(messages[3].id)
        );
        let summary = agent
            .store
            .call(move |store| store.summary(session.id))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(summary.through, messages[3].id);
        assert_eq!(summary.content, "## Server\nDebian 13, part 4");
        // What the request took is kept, to correct the next estimates.
        assert_eq!(messages[7].input_tokens, Some(900));
        assert!(
            messages[7]
                .context_estimate
                .is_some_and(|estimate| estimate > 0)
        );

        // The next answer reads the same summary, without writing it again.
        let events = collect(
            agent
                .send(session.id, "And then?", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        assert_eq!(done(&events).0.status, Status::Complete);
        let requests = chat_requests(&server);
        assert_eq!(requests.len(), 6);
        assert!(requests[5].contains("part 4") && !requests[5].contains("You keep the record"));
    }

    #[tokio::test]
    async fn without_a_summary_the_oldest_whole_turns_are_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let server = ollama(4_096).await;
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        long_conversation(&agent, session.id).await;
        server.respond_once(CHAT, "500 Internal Server Error", "{}".to_owned());

        let events = collect(
            agent
                .send(session.id, "What next?", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        assert_eq!(done(&events).0.content, "Answered");
        let answering = &chat_requests(&server)[1];
        assert!(answering.contains("were left out"));
        assert!(!answering.contains("FIRST-QUESTION") && !answering.contains("SECOND-ANSWER"));
        assert!(answering.contains("What next?"));
        let summary = agent
            .store
            .call(move |store| store.summary(session.id))
            .await;
        assert_eq!(summary.unwrap(), None);
    }

    #[tokio::test]
    async fn a_request_refused_as_too_long_is_fitted_again_a_few_times() {
        let dir = tempfile::tempdir().unwrap();
        let server = ollama(100_000).await;
        let agent = agent(&dir, format!("{}/v1", server.url));
        let too_long = serde_json::json!({ "error": { "message":
            "This model's maximum context length is 2048 tokens. However, you requested 2100 tokens." } })
        .to_string();
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        for _ in 0..2 {
            server.respond_once(CHAT, "400 Bad Request", too_long.clone());
        }
        let events = collect(agent.send(session.id, "Hi", ()).await.unwrap().started()).await;
        assert_eq!(
            done(&events),
            (&agent.messages(session.id).await.unwrap()[1], None)
        );
        assert_eq!(chat_requests(&server).len(), 3);
        // The smaller window is remembered.
        let settings = agent.providers.settings().unwrap();
        assert_eq!(agent.turns.window(&settings).await, 44_444);

        server.respond(CHAT, "400 Bad Request", too_long);
        let events = collect(agent.send(session.id, "Again", ()).await.unwrap().started()).await;
        let (message, error) = done(&events);
        assert_eq!(message.status, Status::Failed);
        assert!(error.is_some_and(|error| error.contains("maximum context length")));
        assert_eq!(chat_requests(&server).len(), 3 + 4);
    }

    #[tokio::test]
    async fn a_message_too_long_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let agent = agent(&dir, chat_completions(&["Hi"], Duration::ZERO).await);
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let long = "x".repeat(MAX_MESSAGE + 1);
        assert!(matches!(
            agent.send(session.id, &long, ()).await,
            Err(AgentError::Invalid(_))
        ));
        assert!(agent.messages(session.id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_memory_index_is_read_up_to_its_limit() {
        let dir = tempfile::tempdir().unwrap();
        let agent = agent(&dir, "http://127.0.0.1:9/v1".into());
        // A character cut by the limit is left out.
        fs::write(
            &agent.turns.memory_index,
            format!("a{}", "è".repeat(MAX_MEMORY_INDEX)),
        )
        .unwrap();
        let memory = agent.turns.memory().await.unwrap();
        assert_eq!(memory.len(), MAX_MEMORY_INDEX - 1);
        assert!(
            instructions(
                Modes::default(),
                Looking::Yes,
                &kelpy_tools::Account::current(),
                Some(&memory)
            )
            .ends_with(&memory)
        );
    }

    #[tokio::test]
    async fn closing_stops_downloads_waits_for_the_work_under_way_then_closes_the_database() {
        let dir = tempfile::tempdir().unwrap();
        let server = FakeServer::start(vec![("POST /api/pull", "200 OK", String::new())]).await;
        let _held = server.hold("POST /api/pull");
        let agent = agent(&dir, server.url.clone());
        let download = agent
            .ollama()
            .download(&server.url, "qwen3:8b", ())
            .unwrap();
        server.received("/api/pull").await;

        assert!(agent.stop_all(Duration::from_secs(1)).await);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let closed = tokio::time::timeout(Duration::from_secs(2), agent.close(deadline)).await;
        assert_eq!(closed.ok(), Some(true), "the download was not stopped");
        let ended = download.borrow().clone();
        assert!(ended.done && ended.error.is_some(), "{ended:?}");
        assert!(matches!(
            agent.sessions().await,
            Err(AgentError::Store(StoreError::Unavailable))
        ));
    }

    #[tokio::test]
    async fn no_download_starts_once_kelpy_is_stopping() {
        let dir = tempfile::tempdir().unwrap();
        let server = FakeServer::start(vec![("POST /api/pull", "200 OK", String::new())]).await;
        let agent = agent(&dir, server.url.clone());
        let _stopped = agent.stop_all(Duration::from_secs(1));
        let refused = agent.ollama().download(&server.url, "qwen3:8b", ());
        assert!(matches!(refused, Err(crate::ollama::Stopping)));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(server.requests().is_empty(), "a download started");
    }

    #[tokio::test]
    async fn nothing_starts_once_kelpy_is_stopping() {
        let dir = tempfile::tempdir().unwrap();
        let pieces: &'static [&'static str] = &["one ", "two ", "three"];
        let agent = agent(
            &dir,
            chat_completions(pieces, Duration::from_millis(300)).await,
        );
        let running = agent.create_session(None, Modes::default()).await.unwrap();
        let mut answer = agent.send(running.id, "Count", ()).await.unwrap().started();
        first_delta(&mut answer).await;

        // Refusing starts when `stop_all` is called, before its future runs.
        let stopped = agent.stop_all(Duration::from_secs(5));
        let other = agent.create_session(None, Modes::default()).await.unwrap();
        assert!(matches!(
            agent.send(other.id, "Hi", ()).await,
            Err(AgentError::Stopping)
        ));
        assert!(stopped.await);
        assert!(!agent.is_running(running.id));
        assert_eq!(
            agent.messages(running.id).await.unwrap()[1].status,
            Status::Interrupted
        );
        assert!(agent.messages(other.id).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn deleting_a_conversation_waits_for_its_answer_and_spares_the_next_one() {
        let dir = tempfile::tempdir().unwrap();
        let pieces: &'static [&'static str] = &["one ", "two ", "three"];
        let agent = agent(
            &dir,
            chat_completions(pieces, Duration::from_millis(200)).await,
        );
        let first = agent.create_session(None, Modes::default()).await.unwrap();
        let mut answer = agent.send(first.id, "A", ()).await.unwrap().started();
        first_delta(&mut answer).await;
        agent.delete_session(first.id).await.unwrap();
        assert!(!agent.is_running(first.id));
        let rest = collect(answer).await;
        assert_eq!(done(&rest).0.status, Status::Interrupted);

        let second = agent.create_session(None, Modes::default()).await.unwrap();
        let events = collect(agent.send(second.id, "B", ()).await.unwrap().started()).await;
        let (message, error) = done(&events);
        assert_eq!((message.status, error), (Status::Complete, None));
        let stored = agent.messages(second.id).await.unwrap();
        assert_eq!(stored[0].content, "B");
        assert_eq!(stored[1].content, "one two three");
        assert_eq!(stored[1].status, Status::Complete);
    }

    /// Polls a future once: `None` if it is still pending.
    async fn poll_once<F: Future + Unpin>(future: &mut F) -> Option<F::Output> {
        tokio::select! {
            biased;
            output = future => Some(output),
            () = std::future::ready(()) => None,
        }
    }

    #[tokio::test]
    async fn no_answer_starts_while_its_conversation_is_being_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let pieces: &'static [&'static str] = &["one ", "two ", "three"];
        let agent = agent(
            &dir,
            chat_completions(pieces, Duration::from_millis(200)).await,
        );
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let mut answer = agent.send(session.id, "A", ()).await.unwrap().started();
        first_delta(&mut answer).await;
        let answer_end = lock(&agent.turns.answers).running[&session.id].done.clone();

        // The deletion stops the answer and waits for it; it is polled again only at the end.
        let mut deletion = Box::pin(agent.delete_session(session.id));
        assert!(poll_once(&mut deletion).await.is_none());
        assert!(matches!(
            agent.send(session.id, "B", ()).await,
            Err(AgentError::Deleting)
        ));
        // The old answer has ended, the conversation is not deleted yet: still no new answer.
        answer_end.cancelled().await;
        assert!(matches!(
            agent.send(session.id, "B", ()).await,
            Err(AgentError::Deleting)
        ));
        assert!(matches!(
            agent.delete_session(session.id).await,
            Err(AgentError::Deleting)
        ));

        deletion.await.unwrap();
        assert!(agent.sessions().await.unwrap().is_empty());
        assert!(lock(&agent.turns.answers).deleting.is_empty());
    }

    #[tokio::test]
    async fn an_abandoned_deletion_frees_the_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let pieces: &'static [&'static str] = &["one ", "two ", "three"];
        let agent = agent(
            &dir,
            chat_completions(pieces, Duration::from_millis(200)).await,
        );
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let mut answer = agent.send(session.id, "A", ()).await.unwrap().started();
        first_delta(&mut answer).await;

        let mut deletion = Box::pin(agent.delete_session(session.id));
        assert!(poll_once(&mut deletion).await.is_none());
        drop(deletion);
        assert_eq!(done(&collect(answer).await).0.status, Status::Interrupted);

        let events = collect(agent.send(session.id, "B", ()).await.unwrap().started()).await;
        assert_eq!(done(&events).0.status, Status::Complete);
        assert_eq!(agent.messages(session.id).await.unwrap().len(), 4);
    }

    #[tokio::test]
    async fn a_copilot_plan_is_saved_without_an_address_and_answers_once_signed_in() {
        use crate::chatgpt::Lifetime;
        use crate::copilot::tests::{fake_github, sign_in};
        let dir = tempfile::tempdir().unwrap();
        let home = Home::init(dir.path()).unwrap();
        let server = fake_github(Some(28800)).await;
        server.respond(
            "POST /chat/completions",
            "200 OK",
            "data: {\"choices\":[{\"delta\":{\"content\":\"Done\"},\"finish_reason\":\"stop\"}]}

             data: [DONE]

"
            .to_owned(),
        );
        let agent = Arc::new(
            Agent::new(
                &home,
                Store::in_memory().unwrap(),
                None,
                Endpoints::default(),
            )
            .unwrap(),
        );
        agent
            .copilot()
            .use_endpoints(kelpy_providers::copilot::Endpoints {
                site: server.url.clone(),
                api: server.url.clone(),
            });
        let info = agent
            .configure_provider(ProviderUpdate {
                kind: Kind::Copilot,
                model: "gpt-4.1".into(),
                base_url: None,
                service: Some("copilot".into()),
                api_key: None,
            })
            .unwrap();
        assert_eq!(info.needs, Some(Needed::SignIn));
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        assert!(matches!(
            agent.send(session.id, "Hi", ()).await,
            Err(AgentError::Copilot(
                crate::copilot::CopilotError::NotSignedIn
            ))
        ));

        sign_in(agent.copilot(), Lifetime::Run).await.unwrap();
        assert_eq!(agent.provider_info().needs, None);
        // A model the plan lists with Chat Completions only.
        server.respond(
            "GET /models",
            "200 OK",
            serde_json::json!({ "data": [{ "id": "gpt-4.1", "model_picker_enabled": true,
                "supported_endpoints": ["/chat/completions"] }] })
            .to_string(),
        );
        let events = collect(agent.send(session.id, "Hi", ()).await.unwrap().started()).await;
        assert_eq!(done(&events).0.content, "Done");
        let inference = server
            .requests()
            .into_iter()
            .find(|request| request.starts_with("POST /chat/completions"))
            .unwrap()
            .to_ascii_lowercase();
        assert!(
            inference.contains("authorization: bearer ghu_1"),
            "{inference}"
        );
        assert!(inference.contains("x-initiator: user"), "{inference}");
    }

    #[tokio::test]
    async fn chatgpt_answers_are_paid_by_the_session_and_need_one() {
        use crate::chatgpt::tests::{fake_openai, sign_in};
        let dir = tempfile::tempdir().unwrap();
        let home = Home::init(dir.path()).unwrap();
        let (server, endpoints) = fake_openai().await;
        server.respond(
            "POST /v1/responses",
            "200 OK",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"Done\"}\n\n\
             data: {\"type\":\"response.completed\",\"response\":{}}\n\n"
                .to_owned(),
        );
        let provider = ProviderConfig {
            kind: Kind::ChatGpt,
            model: "gpt-test".into(),
            base_url: Some(endpoints.api.clone()),
            service: None,
        };
        let agent = Arc::new(
            Agent::new(
                &home,
                Store::in_memory().unwrap(),
                Some(provider),
                endpoints,
            )
            .unwrap(),
        );
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        assert_eq!(agent.provider_info().needs, Some(Needed::SignIn));
        assert!(matches!(
            agent.send(session.id, "Hi", ()).await,
            Err(AgentError::ChatGpt(ChatGptError::NotSignedIn))
        ));
        assert!(agent.messages(session.id).await.unwrap().is_empty());

        sign_in(agent.chatgpt(), &server, "user-1", 3600)
            .await
            .unwrap();
        assert_eq!(agent.provider_info().needs, None);
        let events = collect(agent.send(session.id, "Hi", ()).await.unwrap().started()).await;
        assert_eq!(done(&events).0.content, "Done");
        let inference = server
            .requests()
            .into_iter()
            .find(|request| request.starts_with("POST /v1/responses"))
            .unwrap();
        assert!(
            inference
                .to_ascii_lowercase()
                .contains("authorization: bearer access-user-1")
        );
        assert!(inference.contains("\"store\":false"));
    }

    #[tokio::test]
    async fn an_answer_that_cannot_be_saved_is_reported_as_failed() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::init(dir.path()).unwrap();
        let path = home.data_dir().join("kelpy.db");
        let provider = ProviderConfig {
            kind: Kind::Ollama,
            model: "test".into(),
            base_url: Some(chat_completions(&["Hello"], Duration::ZERO).await),
            service: None,
        };
        let agent = Arc::new(
            Agent::new(
                &home,
                Store::open(&path).unwrap(),
                Some(provider),
                Endpoints::default(),
            )
            .unwrap(),
        );
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TRIGGER no_final_save BEFORE UPDATE OF status ON messages
                 WHEN NEW.status <> 'streaming' BEGIN SELECT RAISE(FAIL, 'injected failure'); END;",
            )
            .unwrap();

        let session = agent.create_session(None, Modes::default()).await.unwrap();
        let events = collect(agent.send(session.id, "Hi", ()).await.unwrap().started()).await;
        let (message, error) = done(&events);
        assert_eq!(message.status, Status::Failed);
        assert!(error.is_some_and(|error| error.contains("could not be saved")));
        assert_eq!(
            agent.messages(session.id).await.unwrap()[1].status,
            Status::Streaming
        );
    }

    #[test]
    fn concurrent_provider_changes_stay_consistent() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::init(dir.path()).unwrap();
        let agent = Arc::new(
            Agent::new(
                &home,
                Store::in_memory().unwrap(),
                None,
                Endpoints::default(),
            )
            .unwrap(),
        );
        let threads: Vec<_> = (0..16)
            .map(|n| {
                let agent = Arc::clone(&agent);
                std::thread::spawn(move || {
                    agent.configure_provider(ProviderUpdate {
                        kind: Kind::Ollama,
                        model: format!("model-{n}"),
                        base_url: None,
                        api_key: None,
                        service: None,
                    })
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap().unwrap();
        }
        let in_memory = agent.provider_info().configured.unwrap().model;
        let on_disk = crate::config::Config::load(&home.config_path())
            .unwrap()
            .provider
            .unwrap()
            .model;
        assert_eq!(in_memory, on_disk);
    }

    #[test]
    fn a_key_is_never_sent_to_another_address() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::init(dir.path()).unwrap();
        let agent = Agent::new(
            &home,
            Store::in_memory().unwrap(),
            None,
            Endpoints::default(),
        )
        .unwrap();
        let update = |model: &str, base_url: &str, api_key: Option<&str>| ProviderUpdate {
            kind: Kind::OpenAiCompatible,
            model: model.into(),
            base_url: Some(base_url.into()),
            api_key: api_key.map(str::to_owned),
            service: None,
        };
        let info = agent
            .configure_provider(update("a", "http://10.0.0.5:8000/v1", Some("secret")))
            .unwrap();
        assert_eq!(info.key, Some(KeySource::Session));
        // Same address, another model: the key stays.
        let info = agent
            .configure_provider(update("b", "http://10.0.0.5:8000/v1/", None))
            .unwrap();
        assert_eq!(info.key, Some(KeySource::Session));
        // Another address: the key is forgotten.
        let info = agent
            .configure_provider(update("b", "http://10.0.0.6:8000/v1", None))
            .unwrap();
        assert_ne!(info.key, Some(KeySource::Session));
    }

    #[test]
    fn titles_come_from_the_first_line() {
        assert_eq!(
            title_from("\n  Install WordPress\nthen nginx"),
            "Install WordPress"
        );
        let long =
            "Configure nginx as a reverse proxy for the application running on port 8080 please";
        let title = title_from(long);
        assert!(title.ends_with('…'));
        assert!(title.chars().count() <= TITLE_LENGTH + 1);
        assert!(!title.contains("  "));
    }

    #[test]
    fn recommended_models_come_first_and_the_rest_in_name_order() {
        let listed = Ok(vec![
            "b".to_owned(),
            "rec-2".to_owned(),
            "a".to_owned(),
            "b".to_owned(),
        ]);
        let list = ModelList::new(&["rec-1", "rec-2"], listed);
        let ids: Vec<(&str, bool)> = list
            .models
            .iter()
            .map(|choice| (choice.id.as_str(), choice.recommended))
            .collect();
        assert_eq!(
            ids,
            [("rec-1", true), ("rec-2", true), ("a", false), ("b", false)]
        );
        assert_eq!(list.error, None);

        let refused = ModelList::new(&["rec-1"], Err(ProviderError::Network("down".into())));
        assert_eq!(refused.models.len(), 1);
        assert!(refused.error.unwrap().contains("down"));
    }

    #[tokio::test]
    async fn a_session_key_lists_models_only_at_its_own_endpoint() {
        let list = serde_json::json!({ "data": [{ "id": "m" }] }).to_string();
        let own = FakeServer::start(vec![("GET /v1/models", "200 OK", list.clone())]).await;
        let other = FakeServer::start(vec![("GET /v1/models", "200 OK", list)]).await;
        let dir = tempfile::tempdir().unwrap();
        let agent = agent(&dir, format!("{}/v1", own.url));
        let compatible = |url: &str, api_key: Option<&str>| ModelQuery {
            kind: Kind::OpenAiCompatible,
            service: Some("openai-compatible".into()),
            base_url: Some(format!("{url}/v1")),
            api_key: api_key.map(str::to_owned),
        };
        agent
            .configure_provider(ProviderUpdate {
                kind: Kind::OpenAiCompatible,
                model: "m".into(),
                base_url: Some(format!("{}/v1", own.url)),
                service: Some("openai-compatible".into()),
                api_key: Some("session-key".into()),
            })
            .unwrap();

        let listed = agent.models(compatible(&own.url, None)).await.unwrap();
        assert_eq!(listed.models[0].id, "m");
        assert!(own.requests()[0].contains("Bearer session-key"));

        agent.models(compatible(&other.url, None)).await.unwrap();
        assert!(!other.requests()[0].contains("authorization"));
        agent
            .models(compatible(&other.url, Some("typed-key")))
            .await
            .unwrap();
        assert!(other.requests()[1].contains("Bearer typed-key"));
    }

    #[tokio::test]
    async fn a_send_given_up_while_the_database_is_busy_still_ends_its_answer() {
        let dir = tempfile::tempdir().unwrap();
        let agent = agent(&dir, chat_completions(&["Hello"], Duration::ZERO).await);
        let session = agent.create_session(None, Modes::default()).await.unwrap();
        // The database is busy: the send waits for it, and its caller gives up meanwhile.
        assert!(
            agent
                .store
                .submit(|_| std::thread::sleep(Duration::from_millis(300)))
        );
        let send = agent.send(session.id, "Hi", ());
        assert!(
            tokio::time::timeout(Duration::from_millis(50), send)
                .await
                .is_err()
        );

        let ended = async {
            while agent.is_running(session.id) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(5), ended)
            .await
            .expect("the conversation stayed busy");
        let stored = agent.messages(session.id).await.unwrap();
        assert_eq!(
            stored
                .last()
                .map(|message| (message.content.as_str(), message.status)),
            Some(("Hello", Status::Complete))
        );
    }

    /// The actions of `events`, in order.
    fn actions_of(events: &[ChatEvent]) -> Vec<Action> {
        events
            .iter()
            .filter_map(|event| match event {
                ChatEvent::Action { action } => Some(action.as_ref().clone()),
                _ => None,
            })
            .collect()
    }

    fn full(approval: Approval) -> Modes {
        Modes {
            access: Access::Full,
            approval,
            ..Modes::default()
        }
    }

    #[tokio::test]
    async fn a_plan_approved_once_lets_its_steps_run_and_a_change_outside_it_ask() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (site, other) = (
            folder.path().join("site.conf"),
            folder.path().join("other.conf"),
        );
        let write = json!({ "path": site, "content": "listen 80;\n" });
        let server = model("Done.").await;
        let plan = json!({
            "reason": "To set up the site",
            "goal": "Set up the site",
            "steps": [{ "tool": "write_file", "arguments": write }],
        });
        let mut step = write.clone();
        step["reason"] = json!("The site's configuration");
        for queued in [
            calling("propose_plan", &plan),
            calling("write_file", &step),
            calling(
                "write_file",
                &json!({ "reason": "Also this", "path": other, "content": "x\n" }),
            ),
            // The same step again: carried out already, so it asks.
            calling("write_file", &step),
        ] {
            server.respond_once(CHAT, "200 OK", queued);
        }
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent
            .create_session(None, full(Approval::Plan))
            .await
            .unwrap();

        let mut answer = agent
            .send(session.id, "Set it up", ())
            .await
            .unwrap()
            .started();
        let proposed = until(&mut answer, ActionState::Waiting).await;
        assert_eq!(proposed.tool, "propose_plan");
        let shown = proposed.plan.as_ref().unwrap();
        assert_eq!(shown.goal, "Set up the site");
        assert_eq!(shown.steps[0].summary, format!("Write {}", site.display()));
        assert_eq!(shown.steps[0].detail.as_deref(), Some("+listen 80;"));
        agent
            .decide(session.id, proposed.id, true, None, false)
            .await
            .unwrap();
        // The step runs without asking.
        let written = until(&mut answer, ActionState::Done).await;
        assert_eq!(written.tool, "propose_plan");
        let written = until(&mut answer, ActionState::Done).await;
        assert_eq!(written.plan_step.unwrap().plan_id, proposed.id);
        assert_eq!(fs::read_to_string(&site).unwrap(), "listen 80;\n");
        // Outside the plan: it asks, and says why.
        let outside = until(&mut answer, ActionState::Waiting).await;
        assert!(
            outside
                .change
                .as_ref()
                .unwrap()
                .notes
                .iter()
                .any(|note| note.starts_with("Not in the plan approved"))
        );
        agent
            .decide(session.id, outside.id, false, None, false)
            .await
            .unwrap();
        // The step again: the system is as asked already, so it ends without running.
        let again = until(&mut answer, ActionState::Done).await;
        assert!(
            again.output.contains("nothing to change"),
            "{}",
            again.output
        );
        assert_eq!(again.plan_step, None);
        collect(answer).await;
        // propose_plan is offered in Plan only.
        assert!(chat_requests(&server)[0].contains("\"propose_plan\""));
    }

    #[tokio::test]
    async fn a_secret_of_one_conversation_is_masked_in_another() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let log = folder.path().join("setup.log");
        let server = model("Done.").await;
        for queued in [
            calling(
                "generate_secret",
                &json!({ "reason": "Database password", "name": "wp_db" }),
            ),
            calling(
                "write_file",
                &json!({ "reason": "Log", "path": log, "content": "password {{secret:wp_db}}\n" }),
            ),
        ] {
            server.respond_once(CHAT, "200 OK", queued);
        }
        let agent = agent(&dir, format!("{}/v1", server.url));
        let first = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        collect(
            agent
                .send(first.id, "Set it up", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let written = fs::read_to_string(&log).unwrap();
        let value = written.trim().strip_prefix("password ").unwrap();
        assert_eq!(value.len(), 32, "{written}");

        // A program writes the password in a log of its own: Kelpy did not write it, so it is not held back.
        let other = folder.path().join("app.log");
        fs::write(&other, format!("Access denied (password {value})\n")).unwrap();
        server.respond_once(
            CHAT,
            "200 OK",
            calling("read_file", &json!({ "reason": "Look", "path": other })),
        );
        let second = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        collect(
            agent
                .send(second.id, "What is in the log?", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let last = chat_requests(&server).pop().unwrap();
        assert!(!last.contains(value), "{last}");
        assert!(
            last.contains("[a secret of another conversation]"),
            "{last}"
        );
    }

    #[tokio::test]
    async fn a_kelpy_restarted_in_another_process_takes_over_what_was_only_in_memory() {
        let dir = tempfile::tempdir().unwrap();
        let server = model("Done.").await;
        server.respond_once(
            CHAT,
            "200 OK",
            calling(
                "generate_secret",
                &json!({ "reason": "Database password", "name": "wp_db" }),
            ),
        );
        let before = agent(&dir, format!("{}/v1", server.url));
        before
            .configure_provider(ProviderUpdate {
                kind: Kind::OpenAiCompatible,
                model: "llama3".into(),
                base_url: Some(format!("{}/v1", server.url)),
                api_key: Some("session-key".into()),
                service: None,
            })
            .unwrap();
        let passphrase = || Unlock::Passphrase(zeroize::Zeroizing::new("a long passphrase".into()));
        before.vault().create(passphrase()).await.unwrap();
        let secret = |value: &str| zeroize::Zeroizing::new(value.to_owned());
        before
            .vault()
            .add("smtp", secret("kept-value"), true)
            .await
            .unwrap();
        before
            .vault()
            .add("token", secret("run-value"), false)
            .await
            .unwrap();
        let session = before
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        collect(
            before
                .send(session.id, "A password", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let generated = before.secret_value(Some(session.id), "wp_db").unwrap();

        let state = serde_json::to_string(&before.handed_over()).unwrap();
        let home = Home::init(dir.path()).unwrap();
        let config = crate::config::Config::load(&home.config_path()).unwrap();
        let after = Agent::new(
            &home,
            Store::in_memory().unwrap(),
            config.provider,
            Endpoints::default(),
        )
        .unwrap();
        assert!(after.vault().view().state == crate::vault::VaultState::Locked);
        let problems = after.take_over(serde_json::from_str(&state).unwrap()).await;
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(after.provider_info().key, Some(KeySource::Session));
        assert!(after.vault().view().state == crate::vault::VaultState::Unlocked);
        assert_eq!(
            after.secret_value(None, "smtp").as_deref(),
            Some("kept-value")
        );
        assert_eq!(
            after.secret_value(None, "token").as_deref(),
            Some("run-value")
        );
        assert_eq!(
            after.secret_value(Some(session.id), "wp_db"),
            Some(generated)
        );
        let view = after.secrets().await;
        let kept: Vec<_> = view
            .shared
            .iter()
            .map(|secret| (secret.name.as_str(), secret.kept))
            .collect();
        assert_eq!(kept, [("smtp", true), ("token", false)]);
    }

    #[tokio::test]
    async fn the_vault_s_secrets_come_back_only_once_the_vault_is_open_again() {
        let dir = tempfile::tempdir().unwrap();
        let server = model("Done.").await;
        let before = agent(&dir, format!("{}/v1", server.url));
        let passphrase = || Unlock::Passphrase(zeroize::Zeroizing::new("a long passphrase".into()));
        before.vault().create(passphrase()).await.unwrap();
        let secret = |value: &str| zeroize::Zeroizing::new(value.to_owned());
        before
            .vault()
            .add("smtp", secret("kept-value"), true)
            .await
            .unwrap();
        before
            .vault()
            .add("token", secret("run-value"), false)
            .await
            .unwrap();
        let state = serde_json::to_string(&before.handed_over()).unwrap();

        // The vault's file changed meanwhile: the key handed over no longer opens it.
        let home = Home::init(dir.path()).unwrap();
        let path = home.data_dir().join("vault.json");
        let mut file: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        file["secrets"] = json!("AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=");
        fs::write(&path, file.to_string()).unwrap();
        let config = crate::config::Config::load(&home.config_path()).unwrap();
        let after = Agent::new(
            &home,
            Store::in_memory().unwrap(),
            config.provider,
            Endpoints::default(),
        )
        .unwrap();
        let problems = after.take_over(serde_json::from_str(&state).unwrap()).await;
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(after.vault().view().state == crate::vault::VaultState::Locked);
        // Locked, the vault's secret cannot be used, now or once locked again; the one added without keeping can.
        assert_eq!(after.secret_value(None, "smtp"), None);
        after.vault().lock();
        assert_eq!(after.secret_value(None, "smtp"), None);
        assert_eq!(
            after.secret_value(None, "token").as_deref(),
            Some("run-value")
        );
    }

    #[tokio::test]
    async fn a_secret_is_written_where_it_goes_and_never_reaches_the_model() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let config = folder.path().join("wp-config.php");
        let server = model("Configured.").await;
        for queued in [
            calling(
                "generate_secret",
                &json!({ "reason": "Database password", "name": "wp_db" }),
            ),
            calling(
                "write_file",
                &json!({
                    "reason": "WordPress's configuration",
                    "path": config,
                    "content": "<?php define('DB_PASSWORD', '{{secret:wp_db}}');\n",
                }),
            ),
        ] {
            server.respond_once(CHAT, "200 OK", queued);
        }
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        let events = collect(
            agent
                .send(session.id, "Configure", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let actions = actions_of(&events);
        // Once, on a Windows runner, the file was not there: say what each action did and how the answer ended.
        let written = fs::read_to_string(&config).unwrap_or_else(|error| {
            let done: Vec<_> = actions
                .iter()
                .map(|action| (&action.tool, action.state, &action.error, &action.output))
                .collect();
            let end = &events[events.len().saturating_sub(3)..];
            panic!(
                "{} not read ({error}); the actions: {done:#?}; the answer's last events: {end:#?}",
                config.display()
            )
        });
        let value = &written["<?php define('DB_PASSWORD', '".len()..written.len() - "');\n".len()];
        assert_eq!(value.len(), 32);
        assert!(
            actions
                .iter()
                .all(|action| action.state != ActionState::Waiting)
        );
        let stored = serde_json::to_string(&agent.messages(session.id).await.unwrap()).unwrap();
        assert!(!stored.contains(value));
        for request in chat_requests(&server) {
            assert!(!request.contains(value));
        }
        // The report says where it went, not what it is.
        let report = agent.report(session.id).await.unwrap();
        assert!(
            report.contains("- wp_db: in ") && report.contains("wp-config.php\n"),
            "{report}"
        );
        assert!(!report.contains(value));
    }

    #[tokio::test]
    async fn a_secret_file_is_edited_blind_and_asks_even_in_auto_what_it_finds_included() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let env = folder.path().join(".env");
        let content = "DB_HOST=old-db\nDB_PASSWORD=hunter2\nCACHE_HOST=old-db\n";
        fs::write(&env, content).unwrap();
        let server = model("Done.").await;
        for queued in [
            calling(
                "edit_file",
                &json!({ "reason": "New host", "path": env, "old": "old-db", "new": "new-db", "all": true }),
            ),
            calling(
                "edit_file",
                &json!({ "reason": "Guess", "path": env, "old": "DB_PASSWORD=letmein", "new": "x" }),
            ),
        ] {
            server.respond_once(CHAT, "200 OK", queued);
        }
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();

        let mut answer = agent
            .send(session.id, "Move the host", ())
            .await
            .unwrap()
            .started();
        // In Auto too, each asks: the administrator sees each text looked for.
        let waiting = until(&mut answer, ActionState::Waiting).await;
        let change = waiting.change.as_ref().unwrap();
        assert!(
            change.diff.contains("@@ line 1 @@\n-old-db\n+new-db\n"),
            "{}",
            change.diff
        );
        assert!(!change.diff.contains("hunter2"), "{}", change.diff);
        assert!(change.floor.is_some());
        agent
            .decide(session.id, waiting.id, true, None, false)
            .await
            .unwrap();
        let done = until(&mut answer, ActionState::Done).await;
        assert!(
            done.output.contains("2 occurrences replaced"),
            "{}",
            done.output
        );
        assert_eq!(
            fs::read_to_string(&env).unwrap(),
            "DB_HOST=new-db\nDB_PASSWORD=hunter2\nCACHE_HOST=new-db\n"
        );
        // A text that does not occur is told only once approved: denied, the model learns nothing of the file.
        let guess = until(&mut answer, ActionState::Waiting).await;
        let notes = &guess.change.as_ref().unwrap().notes;
        assert!(notes[0].contains("cannot be made"), "{notes:?}");
        agent
            .decide(session.id, guess.id, false, None, false)
            .await
            .unwrap();
        collect(answer).await;
        let requests = chat_requests(&server);
        assert!(!requests.iter().any(|request| request.contains("hunter2")));
        assert!(
            !requests
                .iter()
                .any(|request| request.contains("does not occur"))
        );
        let stored = serde_json::to_string(&agent.messages(session.id).await.unwrap()).unwrap();
        assert!(!stored.contains("hunter2"));
    }

    #[tokio::test]
    async fn the_administrators_secret_is_named_to_the_model_and_written_where_it_goes() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let config = folder.path().join("mail.ini");
        let server = model("Configured.").await;
        server.respond_once(
            CHAT,
            "200 OK",
            calling(
                "write_file",
                &json!({
                    "reason": "Mail settings",
                    "path": config,
                    "content": "password = {{secret:smtp}}\n",
                }),
            ),
        );
        let agent = agent(&dir, format!("{}/v1", server.url));
        agent
            .vault()
            .add(
                "smtp",
                zeroize::Zeroizing::new("the-smtp-password".into()),
                false,
            )
            .await
            .unwrap();
        let session = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        collect(
            agent
                .send(session.id, "Configure mail", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        assert_eq!(
            fs::read_to_string(&config).unwrap(),
            "password = the-smtp-password\n"
        );
        let requests = chat_requests(&server);
        assert!(
            requests[0].contains("The administrator's secrets") && requests[0].contains(": smtp.")
        );
        for request in &requests {
            assert!(!request.contains("the-smtp-password"));
        }
        assert_eq!(
            agent.secret_value(None, "smtp").as_deref(),
            Some("the-smtp-password")
        );
        // Keeping a secret needs a vault.
        assert!(matches!(
            agent.keep_generated_secret(session.id, "smtp").await,
            Err(AgentError::Vault(crate::vault::VaultError::Missing))
        ));
        // Once Kelpy is stopping, the vault takes no change.
        assert!(agent.stop_all(Duration::from_secs(1)).await);
        let value = zeroize::Zeroizing::new("value".to_owned());
        assert!(matches!(
            agent.vault().add("late", value, false).await,
            Err(crate::vault::VaultError::Stopping)
        ));
        assert!(
            agent
                .close(tokio::time::Instant::now() + Duration::from_secs(5))
                .await
        );
    }

    #[tokio::test]
    async fn a_change_is_restored_from_the_command_log_and_the_model_is_told() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let path = folder.path().join("app.ini");
        fs::write(&path, "debug = true\n").unwrap();
        let server = model("Done.").await;
        let edit = json!({ "reason": "Off", "path": path, "old": "true", "new": "false" });
        server.respond_once(CHAT, "200 OK", calling("edit_file", &edit));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        let events = collect(
            agent
                .send(session.id, "Turn it off", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let edited = actions_of(&events).pop().unwrap();
        assert!(edited.change.as_ref().unwrap().backup.is_some());

        let Operated::Preview {
            change,
            fingerprint,
            ..
        } = agent.restore(session.id, edited.id, None).await.unwrap()
        else {
            panic!("not a preview");
        };
        assert!(
            change.diff.contains("-debug = false\n+debug = true"),
            "{}",
            change.diff
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), "debug = false\n");

        // Changed after the preview: what runs would not be what was shown.
        fs::write(&path, "debug = false\nport = 81\n").unwrap();
        let refused = agent
            .restore(session.id, edited.id, Some(fingerprint.clone()))
            .await
            .unwrap_err();
        assert!(
            refused.to_string().contains("changed after it was shown"),
            "{refused}"
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "debug = false\nport = 81\n"
        );
        assert!(
            agent
                .restore(session.id, edited.id, Some("sha256:other".into()))
                .await
                .is_err()
        );
        fs::write(&path, "debug = false\n").unwrap();

        let mut events = agent.subscribe();
        let Operated::Done { action } = agent
            .restore(session.id, edited.id, Some(fingerprint))
            .await
            .unwrap()
        else {
            panic!("not done");
        };
        assert_eq!(action.state, ActionState::Done, "{:?}", action.error);
        assert_eq!(action.message_id, None);
        assert_eq!(fs::read_to_string(&path).unwrap(), "debug = true\n");
        // The version it replaced was backed up too.
        assert!(action.change.as_ref().unwrap().backup.is_some());
        assert!(matches!(
            events.next().await,
            Some(Event::ActionChanged { .. })
        ));
        assert_eq!(
            agent.administrator_actions(session.id).await.unwrap(),
            [*action]
        );
        // Told to the model with the next message.
        collect(
            agent
                .send(session.id, "Is it on?", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let last = chat_requests(&server).pop().unwrap();
        assert!(
            last.contains("the administrator did this through Kelpy:\\n- Put back"),
            "{last}"
        );
    }

    #[tokio::test]
    async fn no_operation_of_the_administrator_starts_once_kelpy_is_stopping() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let path = folder.path().join("app.ini");
        fs::write(&path, "debug = true\n").unwrap();
        let server = model("Done.").await;
        let edit = json!({ "reason": "Off", "path": path, "old": "true", "new": "false" });
        server.respond_once(CHAT, "200 OK", calling("edit_file", &edit));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        let events = collect(
            agent
                .send(session.id, "Turn it off", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let edited = actions_of(&events).pop().unwrap();
        let Operated::Preview { fingerprint, .. } =
            agent.restore(session.id, edited.id, None).await.unwrap()
        else {
            panic!("not a preview");
        };

        assert!(agent.stop_all(Duration::from_secs(1)).await);
        let refused = agent
            .restore(session.id, edited.id, Some(fingerprint))
            .await;
        assert!(matches!(refused, Err(AgentError::Stopping)), "{refused:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "debug = false\n");
    }

    #[tokio::test]
    async fn a_change_made_outside_kelpy_is_found_shown_told_and_accepted() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let path = folder.path().join("site.conf");
        let server = model("Noted.").await;
        let write = json!({ "reason": "Site", "path": path, "content": "listen 80;\n" });
        server.respond_once(CHAT, "200 OK", calling("write_file", &write));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        collect(
            agent
                .send(session.id, "Write it", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        agent.check_server().await.unwrap();
        assert!(agent.differences().await.unwrap().is_empty());

        fs::write(&path, "listen 8080;\n").unwrap();
        agent.check_server().await.unwrap();
        let differences = agent.differences().await.unwrap();
        assert_eq!(differences.len(), 1);
        let diff = differences[0].diff.as_deref().unwrap();
        assert!(diff.contains("-listen 80;\n+listen 8080;"), "{diff}");
        assert!(differences[0].can_put_back);
        // Checked again: noted once.
        agent.check_server().await.unwrap();
        assert_eq!(agent.differences().await.unwrap()[0].id, differences[0].id);

        collect(
            agent
                .send(session.id, "Anything new?", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let last = chat_requests(&server).pop().unwrap();
        assert!(last.contains("Changes made outside Kelpy"), "{last}");
        assert!(last.contains("+listen 8080;"));

        // Put back as Kelpy wrote it, then changed again and accepted.
        let Operated::Preview { fingerprint, .. } = agent
            .put_back(session.id, differences[0].id, None)
            .await
            .unwrap()
        else {
            panic!("not a preview");
        };
        let Operated::Done { action } = agent
            .put_back(session.id, differences[0].id, Some(fingerprint))
            .await
            .unwrap()
        else {
            panic!("not done");
        };
        assert_eq!(action.state, ActionState::Done, "{:?}", action.error);
        assert_eq!(fs::read_to_string(&path).unwrap(), "listen 80;\n");
        assert!(agent.differences().await.unwrap().is_empty());
        fs::write(&path, "listen 81;\n").unwrap();
        agent.check_server().await.unwrap();
        let id = agent.differences().await.unwrap()[0].id;
        agent.accept_difference(id).await.unwrap();
        agent.check_server().await.unwrap();
        assert!(agent.differences().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn what_kelpys_own_command_changes_is_not_a_change_made_outside_kelpy() {
        let dir = tempfile::tempdir().unwrap();
        let (mine, theirs) = (dir.path().join("mine.conf"), dir.path().join("theirs.conf"));
        let meanwhile = dir.path().join("meanwhile.conf");
        let server = model("Done.").await;
        for (path, content) in [
            (&mine, "listen 80;\n"),
            (&theirs, "listen 90;\n"),
            (&meanwhile, "listen 70;\n"),
        ] {
            let write = json!({ "reason": "Site", "path": path, "content": content });
            server.respond_once(CHAT, "200 OK", calling("write_file", &write));
        }
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent
            .create_session(None, full(Approval::Ask))
            .await
            .unwrap();
        let approve = async |answer: &mut AnswerEvents| {
            let waiting = until(answer, ActionState::Waiting).await;
            agent
                .decide(session.id, waiting.id, true, None, false)
                .await
                .unwrap();
            until(answer, ActionState::Done).await
        };
        let mut answer = agent
            .send(session.id, "Write them", ())
            .await
            .unwrap()
            .started();
        approve(&mut answer).await;
        approve(&mut answer).await;
        approve(&mut answer).await;
        collect(answer).await;

        // Changed outside Kelpy before the command: still a difference after it.
        fs::write(&theirs, "listen 91;\n").unwrap();
        let command = json!({
            "reason": "Change the port",
            "command": "echo changed > mine.conf; sleep 2",
            "directory": dir.path(),
        });
        server.respond_once(CHAT, "200 OK", calling("run_command", &command));
        let mut answer = agent
            .send(session.id, "Change mine", ())
            .await
            .unwrap()
            .started();
        let waiting = until(&mut answer, ActionState::Waiting).await;
        agent
            .decide(session.id, waiting.id, true, None, false)
            .await
            .unwrap();
        // Changed outside Kelpy while the command runs, by something it does not name: not the command's.
        until(&mut answer, ActionState::Running).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        fs::write(&meanwhile, "listen 71;\n").unwrap();
        let ran = until(&mut answer, ActionState::Done).await;
        collect(answer).await;
        // PowerShell writes it as UTF-16.
        assert_ne!(fs::read(&mine).unwrap(), b"listen 80;\n");

        agent.check_server().await.unwrap();
        let differences = agent.differences().await.unwrap();
        // Kelpy may name the folder in its long form.
        let mut changed: Vec<_> = differences
            .iter()
            .map(|difference| difference.subject.rsplit(['/', '\\']).next().unwrap())
            .collect();
        changed.sort_unstable();
        assert_eq!(
            changed,
            ["meanwhile.conf", "theirs.conf"],
            "{differences:?}"
        );
        // The command's change is recorded as left by it.
        let page = fs::read_to_string(dir.path().join("memory").join("server.md")).unwrap();
        assert!(page.contains("mine.conf"), "{page}");
        let records = agent.store.call(|store| store.records()).await.unwrap();
        let record = records
            .iter()
            .find(|record| record.subject.ends_with("mine.conf"))
            .unwrap();
        assert_eq!(record.action_id, Some(ran.id));
    }

    #[tokio::test]
    async fn a_command_that_only_reads_a_file_changed_outside_kelpy_leaves_the_difference() {
        let dir = tempfile::tempdir().unwrap();
        let (before, during) = (
            dir.path().join("before.conf"),
            dir.path().join("during.conf"),
        );
        let server = model("Done.").await;
        for (path, content) in [(&before, "listen 80;\n"), (&during, "listen 90;\n")] {
            let write = json!({ "reason": "Site", "path": path, "content": content });
            server.respond_once(CHAT, "200 OK", calling("write_file", &write));
        }
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        collect(
            agent
                .send(session.id, "Write them", ())
                .await
                .unwrap()
                .started(),
        )
        .await;

        // Changed outside Kelpy before the command, and while it runs; the command only reads them.
        fs::write(&before, "listen 81;\n").unwrap();
        let reader = if cfg!(windows) { "Get-Content" } else { "cat" };
        let command = json!({
            "reason": "Look at the sites",
            "command": format!("{reader} before.conf; sleep 2; {reader} during.conf"),
            "directory": dir.path(),
        });
        server.respond_once(CHAT, "200 OK", calling("run_command", &command));
        let mut answer = agent
            .send(session.id, "Show them", ())
            .await
            .unwrap()
            .started();
        until(&mut answer, ActionState::Running).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        fs::write(&during, "listen 91;\n").unwrap();
        let ran = until(&mut answer, ActionState::Done).await;
        collect(answer).await;
        assert!(ran.output.contains("listen 91;"), "{}", ran.output);

        agent.check_server().await.unwrap();
        let differences = agent.differences().await.unwrap();
        let mut changed: Vec<_> = differences
            .iter()
            .map(|difference| difference.subject.rsplit(['/', '\\']).next().unwrap())
            .collect();
        changed.sort_unstable();
        assert_eq!(changed, ["before.conf", "during.conf"], "{differences:?}");
    }

    #[tokio::test]
    async fn the_export_lists_the_operations_that_succeeded_with_their_arguments() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let path = folder.path().join("motd");
        let server = model("Done.").await;
        let write = json!({ "reason": "Greeting", "path": path, "content": "Hello\n" });
        server.respond_once(CHAT, "200 OK", calling("write_file", &write));
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        collect(agent.send(session.id, "Greet", ()).await.unwrap().started()).await;
        let export = agent.export(session.id).await.unwrap();
        let operations = export["operations"].as_array().unwrap();
        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0]["tool"], "write_file");
        assert_eq!(operations[0]["arguments"]["content"], "Hello\n");
        assert_eq!(operations[0]["arguments"].get("reason"), None);
        assert!(export["note"].as_str().unwrap().contains("Not repeatable"));
    }

    #[tokio::test]
    async fn facts_are_remembered_and_kelpys_own_page_lists_its_changes() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let path = folder.path().join("site.conf");
        let server = model("Noted.").await;
        for queued in [
            calling(
                "write_file",
                &json!({ "reason": "Site", "path": path, "content": "listen 80;\n" }),
            ),
            calling(
                "remember",
                &json!({ "reason": "For next time", "page": "web", "note": "The site is served by nginx." }),
            ),
            calling(
                "read_memory",
                &json!({ "reason": "What changed?", "page": "server" }),
            ),
        ] {
            server.respond_once(CHAT, "200 OK", queued);
        }
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        collect(
            agent
                .send(session.id, "Set it up", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let actions = agent.messages(session.id).await.unwrap()[1].actions.clone();
        assert!(
            actions
                .iter()
                .all(|action| action.state == ActionState::Done),
            "{actions:?}"
        );
        let memory = dir.path().join("memory");
        let web = fs::read_to_string(memory.join("web.md")).unwrap();
        assert!(
            web.starts_with("# Web\n\n- 20") && web.ends_with(": The site is served by nginx.\n"),
            "{web}"
        );
        assert!(
            fs::read_to_string(memory.join("MEMORY.md"))
                .unwrap()
                .contains("- [Web](web.md)")
        );
        // Kelpy's page lists the file it wrote, and the model read it.
        let page = fs::read_to_string(memory.join("server.md")).unwrap();
        assert!(
            page.contains("## Files") && page.contains("site.conf (since "),
            "{page}"
        );
        assert!(actions.last().unwrap().output.contains("## Files"));
        // The index goes to the model with each answer, with how to use the memory.
        let first = chat_requests(&server).remove(0);
        assert!(first.contains("read_memory") && first.contains("The user's memory index"));

        // Edited outside Kelpy: a difference, and the page is not written over it.
        fs::write(memory.join("server.md"), "# Mine\n").unwrap();
        agent.check_server().await.unwrap();
        let differences = agent.differences().await.unwrap();
        assert!(
            differences
                .iter()
                .any(|difference| difference.subject.ends_with("server.md")),
            "{differences:?}"
        );
        assert_eq!(
            fs::read_to_string(memory.join("server.md")).unwrap(),
            "# Mine\n"
        );
    }

    #[tokio::test]
    async fn a_file_kelpy_wrote_a_secret_into_is_kept_from_the_model() {
        let (dir, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let config = folder.path().join("app.yml");
        let server = model("Done.").await;
        for queued in [
            calling(
                "generate_secret",
                &json!({ "reason": "Password", "name": "app_db" }),
            ),
            calling(
                "write_file",
                &json!({ "reason": "Configuration", "path": config, "content": "password: {{secret:app_db}}\n" }),
            ),
            calling("read_file", &json!({ "reason": "Check", "path": config })),
        ] {
            server.respond_once(CHAT, "200 OK", queued);
        }
        let agent = agent(&dir, format!("{}/v1", server.url));
        let session = agent
            .create_session(None, full(Approval::Auto))
            .await
            .unwrap();
        collect(
            agent
                .send(session.id, "Configure", ())
                .await
                .unwrap()
                .started(),
        )
        .await;
        let actions = agent.messages(session.id).await.unwrap()[1].actions.clone();
        let read = actions.last().unwrap();
        assert_eq!(read.state, ActionState::Failed, "{read:?}");
        assert!(read.error.as_deref().unwrap().contains("may hold secrets"));
        let written = fs::read_to_string(&config).unwrap();
        assert!(!written.contains("{{secret"));
        for request in chat_requests(&server) {
            assert!(!request.contains(written.trim_start_matches("password: ").trim()));
        }
    }
}
