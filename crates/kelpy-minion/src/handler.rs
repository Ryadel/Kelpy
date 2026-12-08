//! The MCP server of a minion: Kelpy's tools, each call carried out in the conversation of the client that made it,
//! under the same rules as the model's own calls. An action that waits for approval is asked about on the minion
//! and, when the client can ask its user (elicitation), there too: the first answer counts. With protocol 2026-07-28
//! the question goes back as the call's result (`input_required`), and the client calls again with the answer;
//! before it, the minion asks the client while the call waits. A call the client gives up (cancelled, or its request
//! gone) stops on the minion as an answer stopped there would: an action waiting is not carried out, one running is
//! stopped.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kelpy_common::lock;
use kelpy_core::agent::{Agent, AgentError, Modes};
use kelpy_core::storage::{Action, StoreError};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, ContentBlock,
    DiscoverResult, ElicitRequest, ElicitRequestParams, ElicitationAction, ElicitationSchema,
    EnumSchema, Implementation, InitializeRequestParams, InitializeResult, InputRequest,
    InputRequests, InputRequiredResult, ListToolsResult, PaginatedRequestParams,
    ProgressNotificationParam, ProtocolVersion, RequestStateCodec, SealOptions, ServerCapabilities,
    ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use crate::clients::Client;

/// What the server tells clients about itself where nothing more can be read: when they connect, they are told
/// this computer, how to work and Kelpy's memory index ([`Agent::minion_guide`]).
const INSTRUCTIONS: &str = "A Kelpy minion: Kelpy's tools on this computer (its system, services, packages, files, \
logs, network, and changes to them). Each call is carried out by Kelpy on this computer, under its rules, and shows \
there in a conversation of this client, whose modes the person at this computer sets: a call may wait for their \
approval, or yours when your client can ask you. Give each call a short reason: it is read before approving. Kelpy's \
memory of this computer: read_memory with page MEMORY lists its pages (server is what Kelpy changed here); remember \
adds a fact, signed with this client's name.";

/// How long the answer to a question sent back with `input_required` is awaited: as long as the approval itself.
const ANSWER_WAIT: Duration = Duration::from_secs(30 * 60);
/// How often a waiting call tells the client it is still going, when it asked to be told.
const PROGRESS_EVERY: Duration = Duration::from_secs(15);
/// The name of the question in a call's `input_required`.
const QUESTION: &str = "approval";

/// The answers offered. A client approves or denies one call; it never changes its conversation's Approval mode:
/// Auto is granted on the minion, by its administrator.
const APPROVE: &str = "approve";
const DENY: &str = "deny";

/// A call whose question went back to the client: its result, once it has one.
pub struct Pending {
    since: Instant,
    result: oneshot::Receiver<CallToolResult>,
    /// Stops the call, should the client give it up.
    stop: CancellationToken,
}

/// What the client sends back with its answer: which call, sealed by the minion.
#[derive(Serialize, Deserialize)]
struct Ticket {
    pending: u64,
    session_id: i64,
    action_id: i64,
}

#[derive(Clone)]
pub struct Handler {
    pub agent: Arc<Agent>,
    /// Seals the tickets, with a key of this start.
    pub seal: Arc<RequestStateCodec>,
    /// What a new client's conversation starts with: the System access and Approval mode chosen for new
    /// clients, changed by the administrator while the minion serves.
    pub modes: Arc<Mutex<Modes>>,
}

impl ServerHandler for Handler {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(
                "kelpy-minion",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_instructions(INSTRUCTIONS)
    }

    /// Up to protocol 2025-11-25: the client is told this computer and how to work when it connects.
    async fn initialize(
        &self,
        request: InitializeRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<InitializeResult, McpError> {
        context.peer.set_peer_info(request.clone());
        let mut result = self.negotiate_initialize(&request)?;
        result.instructions = Some(self.agent.minion_guide(self.modes()).await);
        Ok(result)
    }

    /// From protocol 2026-07-28, which has no `initialize`: the same, when the client asks.
    async fn discover(
        &self,
        _context: RequestContext<RoleServer>,
    ) -> Result<DiscoverResult, McpError> {
        let mut info = self.get_info();
        info.instructions = Some(self.agent.minion_guide(self.modes()).await);
        Ok(DiscoverResult::from_server_info(
            self.supported_protocol_versions().into_owned(),
            info,
        ))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let tools = self
            .agent
            .minion_tools()
            .into_iter()
            .map(|tool| {
                let schema = match tool.parameters {
                    serde_json::Value::Object(schema) => schema,
                    _ => serde_json::Map::new(),
                };
                Tool::new(tool.name, tool.description, Arc::new(schema))
            })
            .collect();
        Ok(ListToolsResult::with_all_items(tools))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let client = context
            .extensions
            .get::<http::request::Parts>()
            .and_then(|parts| parts.extensions.get::<Arc<Client>>())
            .cloned()
            .ok_or_else(|| McpError::internal_error("the client is not known", None))?;
        if let Some(state) = &request.request_state {
            let answer = request
                .input_responses
                .as_ref()
                .and_then(|responses| responses.get(QUESTION));
            return Ok(self.resume(&client, state, answer, &context).await.into());
        }
        let arguments = request
            .arguments
            .map(|arguments| serde_json::Value::Object(arguments).to_string())
            .unwrap_or_else(|| "{}".to_owned());
        // Dropped with this request, the guard stops the call: the client gave it up. Revoked, the client's calls
        // stop too.
        let stop = client.call_stop();
        let giving_up = stop.clone().drop_guard();
        let (mut result, waited) = self.start(
            Arc::clone(&client),
            request.name.to_string(),
            arguments,
            stop.clone(),
        );
        let returns_questions = context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28);
        let asks = context.client_capabilities().as_ref().is_some_and(elicits);
        let progress = Progress::new(&context);
        let mut waited = Some(waited);
        // The question to the client, once the action waits; and the decision it brought.
        let mut asking: Option<std::pin::Pin<Box<dyn Future<Output = Option<Decision>> + Send>>> =
            None;
        let mut waiting: Option<Action> = None;
        let mut tick = tokio::time::interval(PROGRESS_EVERY);
        tick.tick().await;
        loop {
            tokio::select! {
                ended = &mut result => {
                    giving_up.disarm();
                    return Ok(ended.unwrap_or_else(|_| not_carried_out()).into());
                }
                () = context.ct.cancelled() => return Ok(given_up().into()),
                action = async { waited.as_mut().expect("guarded").await }, if waited.is_some() => {
                    waited = None;
                    let Ok(action) = action else { continue };
                    if !asks {
                        // Approved or not on the minion only.
                        continue;
                    }
                    if returns_questions {
                        // The call goes on while the client answers, and stops if it gives the answer up.
                        return Ok(self.question(&client, &action, result, giving_up.disarm()));
                    }
                    let peer = context.peer.clone();
                    let params = question(&client, &action);
                    asking = Some(Box::pin(async move {
                        match peer.create_elicitation_with_timeout(params, Some(ANSWER_WAIT)).await {
                            Ok(answer) => Some(decision(answer.action, answer.content.as_ref())),
                            // Not asked, or no answer: the minion decides.
                            Err(_) => None,
                        }
                    }));
                    waiting = Some(action);
                }
                decided = async { asking.as_mut().expect("guarded").await }, if asking.is_some() => {
                    asking = None;
                    if let (Some(decided), Some(action)) = (decided, waiting.take()) {
                        self.decide(&action, decided).await;
                    }
                }
                _ = tick.tick() => progress.tell().await,
            }
        }
    }
}

impl Handler {
    /// What a new client's conversation starts with, now.
    fn modes(&self) -> Modes {
        *lock(&self.modes)
    }

    /// Starts a call of `client` in its conversation, one at a time, made at its first call and again if it was
    /// deleted on the minion. It runs on whether or not the request waits for it: returns its result and, should it
    /// wait for approval, its action.
    fn start(
        &self,
        client: Arc<Client>,
        name: String,
        arguments: String,
        stop: CancellationToken,
    ) -> (oneshot::Receiver<CallToolResult>, oneshot::Receiver<Action>) {
        let (give_result, result) = oneshot::channel();
        let (tell, waited) = oneshot::channel();
        let agent = Arc::clone(&self.agent);
        let modes = self.modes();
        tokio::spawn(async move {
            // Given up, or the client revoked, while an earlier call of the client runs: never started.
            let conversation = tokio::select! {
                biased;
                () = stop.cancelled() => None,
                conversation = Arc::clone(&client.conversation).lock_owned() => Some(conversation),
            };
            let Some(mut conversation) = conversation.filter(|_| !stop.is_cancelled()) else {
                let _ = give_result.send(given_up());
                return;
            };
            let mut tell = Some(tell);
            let mut ended = None;
            for attempt in 0..2 {
                let session_id = match *conversation {
                    Some(id) => id,
                    None => match agent.minion_conversation(&client.label, modes).await {
                        Ok(session) => {
                            client.attach(session.id);
                            *conversation.insert(session.id)
                        }
                        Err(error) => {
                            ended = Some(failed(&error));
                            break;
                        }
                    },
                };
                let (waiting, waited) = oneshot::channel();
                let call = async {
                    let call = agent.minion_call(
                        session_id,
                        &client.label,
                        (&name, arguments.clone()),
                        waiting,
                    );
                    tokio::pin!(call);
                    let mut stopped = false;
                    loop {
                        tokio::select! {
                            // First: polled once, the call is under way in its conversation, and can be stopped.
                            biased;
                            called = &mut call => break called,
                            () = stop.cancelled(), if !stopped => {
                                stopped = true;
                                agent.cancel(session_id);
                            }
                        }
                    }
                };
                let forward = async {
                    if let (Ok(action), Some(tell)) = (waited.await, tell.take()) {
                        let _ = tell.send(action);
                    }
                };
                let (called, ()) = tokio::join!(call, forward);
                match called {
                    Ok(called) => {
                        let content = vec![ContentBlock::text(called.text)];
                        ended = Some(if called.is_error {
                            CallToolResult::error(content)
                        } else {
                            CallToolResult::success(content)
                        });
                        break;
                    }
                    // The conversation was deleted on the minion: a new one, once.
                    Err(
                        AgentError::Store(StoreError::SessionNotFound(_)) | AgentError::Deleting,
                    ) if attempt == 0 => {
                        *conversation = None;
                    }
                    Err(error) => {
                        ended = Some(failed(&error));
                        break;
                    }
                }
            }
            drop(conversation);
            let _ = give_result.send(ended.unwrap_or_else(not_carried_out));
        });
        (result, waited)
    }

    /// Sends the question about `action` back to the client as the call's result, keeping the call's `result` for its
    /// answer.
    fn question(
        &self,
        client: &Client,
        action: &Action,
        result: oneshot::Receiver<CallToolResult>,
        stop: CancellationToken,
    ) -> CallToolResponse {
        static PENDING: AtomicU64 = AtomicU64::new(0);
        let pending = PENDING.fetch_add(1, Ordering::Relaxed) + 1;
        let ticket = Ticket {
            pending,
            session_id: action.session_id,
            action_id: action.id,
        };
        let options = SealOptions::new()
            .associated_data(client.label.as_bytes())
            .ttl(ANSWER_WAIT);
        let Ok(state) = self.seal.seal_json_with(&ticket, &options) else {
            return CallToolResult::error(vec![ContentBlock::text(
                "the call waits for approval on the minion, and could not be asked about here",
            )])
            .into();
        };
        {
            let mut pending_calls = lock(&client.pending);
            pending_calls
                .retain(|_, pending: &mut Pending| pending.since.elapsed() < ANSWER_WAIT * 2);
            pending_calls.insert(
                pending,
                Pending {
                    since: Instant::now(),
                    result,
                    stop,
                },
            );
        }
        let mut questions = InputRequests::new();
        questions.insert(
            QUESTION.to_owned(),
            InputRequest::Elicitation(ElicitRequest::new(question(client, action))),
        );
        InputRequiredResult::new(Some(questions), Some(state)).into()
    }

    /// The call again, with the client's `answer` to its question: decided, then awaited.
    async fn resume(
        &self,
        client: &Client,
        state: &str,
        answer: Option<&serde_json::Value>,
        context: &RequestContext<RoleServer>,
    ) -> CallToolResult {
        let Ok(ticket) = self
            .seal
            .open_json_with::<Ticket>(state, client.label.as_bytes())
        else {
            return CallToolResult::error(vec![ContentBlock::text(
                "this answer is not for a call of this client, or it came too late",
            )]);
        };
        let Some(pending) = lock(&client.pending).remove(&ticket.pending) else {
            return CallToolResult::error(vec![ContentBlock::text(
                "this call was answered already",
            )]);
        };
        let answered = answer.and_then(|answer| {
            let action =
                serde_json::from_value::<ElicitationAction>(answer.get("action")?.clone()).ok()?;
            Some(decision(action, answer.get("content")))
        });
        if let Some(decided) = answered {
            self.decide_ids(ticket.session_id, ticket.action_id, decided)
                .await;
        }
        let progress = Progress::new(context);
        let giving_up = pending.stop.drop_guard();
        let mut result = pending.result;
        let mut tick = tokio::time::interval(PROGRESS_EVERY);
        tick.tick().await;
        loop {
            tokio::select! {
                ended = &mut result => {
                    giving_up.disarm();
                    return ended.unwrap_or_else(|_| not_carried_out());
                }
                () = context.ct.cancelled() => return given_up(),
                _ = tick.tick() => progress.tell().await,
            }
        }
    }

    async fn decide(&self, action: &Action, decided: Decision) {
        self.decide_ids(action.session_id, action.id, decided).await;
    }

    /// Gives the client's decision on the waiting action, that action alone: the conversation's modes stay as the
    /// minion's administrator set them. Decided on the minion already, it is not needed.
    async fn decide_ids(&self, session_id: i64, action_id: i64, decided: Decision) {
        let approve = decided == Decision::Approve;
        let _ = self
            .agent
            .decide(session_id, action_id, approve, None, false)
            .await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Approve,
    Deny,
}

/// The decision in an answer: anything but an approval accepted denies.
fn decision(action: ElicitationAction, content: Option<&serde_json::Value>) -> Decision {
    let chosen = content
        .and_then(|content| content.get("decision"))
        .and_then(serde_json::Value::as_str);
    match (action, chosen) {
        (ElicitationAction::Accept, Some(APPROVE)) => Decision::Approve,
        _ => Decision::Deny,
    }
}

/// Whether the client can ask its user with a form.
fn elicits(capabilities: &ClientCapabilities) -> bool {
    capabilities
        .elicitation
        .as_ref()
        .is_some_and(|elicitation| elicitation.form.is_some() || elicitation.url.is_none())
}

/// The question about the waiting `action` of `client`, as its card on the minion says it.
fn question(client: &Client, action: &Action) -> ElicitRequestParams {
    let mut message = format!(
        "Kelpy on {} asks to approve a call of {}:\n\n{}",
        host(),
        client.label,
        action.summary
    );
    if let Some(command) = &action.command {
        message.push_str(&format!("\n\nCommand: {command}"));
    }
    if let Some(change) = &action.change
        && !change.diff.is_empty()
    {
        let diff: String = change.diff.chars().take(4000).collect();
        message.push_str(&format!("\n\nChange:\n{diff}"));
        for note in &change.notes {
            message.push_str(&format!("\n{note}"));
        }
    }
    if let Some(plan) = &action.plan {
        message.push_str(&format!("\n\nPlan: {}", plan.goal));
    }
    if !action.reason.is_empty() {
        message.push_str(&format!("\n\nWhy: {}", action.reason));
    }
    if let Some(risk) = &action.risk {
        message.push_str(&format!("\n\nRisk: {risk}"));
    }
    let choices = EnumSchema::builder(vec![APPROVE.into(), DENY.into()])
        .enum_titles(vec!["Approve".into(), "Deny".into()])
        .map(|choices| choices.title("Decision").build())
        .unwrap_or_else(|_| EnumSchema::builder(vec![APPROVE.into(), DENY.into()]).build());
    let schema = ElicitationSchema::builder()
        .required_enum_schema("decision", choices)
        .build_unchecked();
    ElicitRequestParams::FormElicitationParams {
        meta: None,
        message,
        requested_schema: schema,
    }
}

/// This computer's name, as the question says it.
fn host() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "the minion".to_owned())
}

/// Tells the client a long call is still going, if it asked to be told.
struct Progress {
    peer: rmcp::Peer<RoleServer>,
    token: Option<rmcp::model::ProgressToken>,
    count: AtomicU64,
}

impl Progress {
    fn new(context: &RequestContext<RoleServer>) -> Self {
        Self {
            peer: context.peer.clone(),
            token: context.meta.get_progress_token(),
            count: AtomicU64::new(0),
        }
    }

    async fn tell(&self) {
        let Some(token) = &self.token else { return };
        let count = self.count.fetch_add(1, Ordering::Relaxed) + 1;
        #[allow(clippy::cast_precision_loss)]
        let param = ProgressNotificationParam::new(token.clone(), count as f64)
            .with_message("still going: it may be waiting for approval on the minion");
        let _ = self.peer.notify_progress(param).await;
    }
}

/// The result of a call the client gave up: stopped on the minion.
fn given_up() -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(
        "the call was cancelled: it stopped on the minion",
    )])
}

fn not_carried_out() -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(
        "the call could not be carried out",
    )])
}

fn failed(error: &AgentError) -> CallToolResult {
    let text = match error {
        AgentError::Busy => {
            "the minion's conversation of this client is busy (its owner is writing in it): try again shortly"
                .to_owned()
        }
        other => other.to_string(),
    };
    CallToolResult::error(vec![ContentBlock::text(text)])
}
