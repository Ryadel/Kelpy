//! The MCP server of a minion: Kelpy's tools, each call carried out in the conversation of the client that made it,
//! under the same rules as the model's own calls. An action that waits for approval is asked about on the minion
//! and, when the client can ask its user (elicitation), there too: the first answer counts. With protocol 2026-07-28
//! the question goes back as the call's result (`input_required`), and the client calls again with the answer;
//! before it, the minion asks the client while the call waits. A call not finished within the hold ([`crate::HOLD`]),
//! waiting for approval or running, answers "not finished yet" with a ticket, and goes on: the client gets its result
//! with `await_call`, so that a client giving calls up after its own timeout loses none, and a late approval still
//! counts. A call the client gives up before that (cancelled, as with Esc, or its request gone) stops on the minion
//! as an answer stopped there would: an action waiting is not carried out, one running is stopped.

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
use tokio::sync::{oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::clients::Client;
use crate::uploads::{self, Staged};

/// What the server tells clients about itself where nothing more can be read: when they connect, they are told
/// this computer, how to work and Kelpy's memory index ([`Agent::minion_guide`]).
const INSTRUCTIONS: &str = "A Kelpy minion: Kelpy's tools on this computer (its system, services, packages, files, \
logs, network, and changes to them). Each call is carried out by Kelpy on this computer, under its rules, and shows \
there in a conversation of this client, whose modes the person at this computer sets: a call may wait for their \
approval, or yours when your client can ask you. Give each call a short reason: it is read before approving. Kelpy's \
memory of this computer: read_memory with page MEMORY lists its pages (server is what Kelpy changed here); remember \
adds a fact, signed with this client's name. A call not finished within about 20 seconds answers \"Not finished yet\" \
with a ticket: call await_call with it until it gives the call's result, and never make the call again. To put a \
file of any kind here, binary included, PUT it to the minion's /upload, then place it with upload_file, as its \
description says: never write a file's content in a call.";

/// The tool a client gets the result of a call not finished yet with, by its ticket.
const AWAIT_CALL: &str = "await_call";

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

/// A call whose request answered before it ended (its question went back to the client, or the hold ran out): its
/// result, once it has one.
pub struct Pending {
    /// When the client last asked about it: kept a while after.
    since: Instant,
    result: Outcome,
    /// Stops the call, should the client give it up while it answers the question.
    stop: CancellationToken,
    standing: Standing,
    /// Its question went back by this ticket (`await_call`): the ticket given again, the answer was lost.
    questioned: bool,
}

/// Where a call stands as to its approval, shared by its requests and the task that follows it once its request
/// answered: its action once it waits, and whether the client was asked about it.
type Standing = Arc<Mutex<Stand>>;

#[derive(Default)]
struct Stand {
    action: Option<Action>,
    asked: bool,
}

/// A call's result: `None` until it ends. Each request that waits for it reads it, and none takes it from another.
type Outcome = watch::Receiver<Option<CallToolResult>>;

/// What the client sends back with its answer: which call, sealed by the minion.
#[derive(Serialize, Deserialize)]
struct Ticket {
    pending: u64,
    session_id: i64,
    action_id: i64,
}

/// What a call not finished yet gives back, for `await_call`: which call, sealed by the minion.
#[derive(Serialize, Deserialize)]
struct Held {
    held: u64,
}

#[derive(Clone)]
pub struct Handler {
    pub agent: Arc<Agent>,
    /// Seals the tickets, with a key of this start.
    pub seal: Arc<RequestStateCodec>,
    /// What a new client's conversation starts with: the System access and Approval mode chosen for new
    /// clients, changed by the administrator while the minion serves.
    pub modes: Arc<Mutex<Modes>>,
    /// How long a call keeps its request before it answers that it is not finished yet ([`crate::HOLD`]).
    pub hold: Duration,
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
        let mut tools: Vec<Tool> = self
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
        tools.push(uploads::tool());
        tools.push(await_call_tool());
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
        if request.name == AWAIT_CALL {
            return Ok(self
                .await_call(&client, request.arguments.as_ref(), &context)
                .await);
        }
        let name = request.name.to_string();
        // An upload is named by its id: the minion gives the file it staged, its size and SHA-256.
        let (arguments, upload) = if name == kelpy_tools::UPLOAD_FILE {
            match uploads::arguments(&client, request.arguments.as_ref()) {
                Ok((arguments, upload)) => (arguments, Some(upload)),
                Err(problem) => {
                    return Ok(CallToolResult::error(vec![ContentBlock::text(problem)]).into());
                }
            }
        } else {
            let arguments = request
                .arguments
                .map(|arguments| serde_json::Value::Object(arguments).to_string())
                .unwrap_or_else(|| "{}".to_owned());
            (arguments, None)
        };
        // Dropped with this request, the guard stops the call: the client gave it up. Revoked, the client's calls
        // stop too.
        let stop = client.call_stop();
        let giving_up = stop.clone().drop_guard();
        let (mut result, waited) =
            self.start(Arc::clone(&client), (name, arguments, upload), stop.clone());
        let returns_questions = context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28);
        let asks = context.client_capabilities().as_ref().is_some_and(elicits);
        let progress = Progress::new(&context);
        let mut waited = Some(waited);
        let standing = Standing::default();
        let held = tokio::time::sleep(self.hold);
        tokio::pin!(held);
        let mut tick = tokio::time::interval(PROGRESS_EVERY);
        tick.tick().await;
        loop {
            tokio::select! {
                ended = outcome(&mut result) => {
                    giving_up.disarm();
                    return Ok(ended.into());
                }
                () = context.ct.cancelled() => return Ok(given_up().into()),
                action = async { waited.as_mut().expect("guarded").await }, if waited.is_some() => {
                    waited = None;
                    let Ok(action) = action else { continue };
                    lock(&standing).action = Some(action.clone());
                    if !asks {
                        // Approved or not on the minion only.
                        continue;
                    }
                    if returns_questions {
                        // The call goes on while the client answers, and stops if it gives the answer up.
                        return Ok(self.question(&client, &action, result, giving_up.disarm(), standing));
                    }
                    lock(&standing).asked = true;
                    self.ask(context.peer.clone(), &client, action, result.clone());
                }
                // Not finished in time: the call goes on, and the client awaits it with the ticket. Still queued
                // behind an earlier call, its approval is followed from now on: before 2026-07-28 the client is asked
                // when it waits, from it `await_call` asks.
                () = &mut held => {
                    if let Some(waited) = waited.take() {
                        let ask_now = asks && !returns_questions;
                        self.follow(&context, &client, waited, &standing, result.clone(), ask_now);
                    }
                    return Ok(self.hold(&client, result, giving_up.disarm(), standing).into());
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
    /// wait for approval, its action. The `upload` an `upload_file` call places is used once the call is carried
    /// out, placed or not, and given back to the client should it not be.
    fn start(
        &self,
        client: Arc<Client>,
        (name, arguments, mut upload): (String, String, Option<(String, Staged)>),
        stop: CancellationToken,
    ) -> (Outcome, oneshot::Receiver<Action>) {
        let (give_result, result) = watch::channel(None);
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
                if let Some((id, staged)) = upload {
                    client.uploads.give_back(id, staged);
                }
                give_result.send_replace(Some(given_up()));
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
                        Arc::clone(&client.trusted),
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
                        let mut text = called.text;
                        // Used: placed, which removed it, or refused for good.
                        if let Some((_, staged)) = upload.take()
                            && tokio::fs::remove_file(&staged.path).await.is_ok()
                            && called.is_error
                        {
                            text.push_str(&uploads::used(staged.size));
                        }
                        let content = vec![ContentBlock::text(text)];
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
            // Not carried out, as when the conversation was busy: the client may call again with it.
            if let Some((id, staged)) = upload {
                client.uploads.give_back(id, staged);
            }
            give_result.send_replace(Some(ended.unwrap_or_else(not_carried_out)));
        });
        (result, waited)
    }

    /// Sends the question about `action` back to the client as the call's result, keeping the call's `result` for its
    /// answer.
    fn question(
        &self,
        client: &Client,
        action: &Action,
        result: Outcome,
        stop: CancellationToken,
        standing: Standing,
    ) -> CallToolResponse {
        lock(&standing).asked = true;
        let pending = next_pending();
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
        remember(
            client,
            pending,
            Pending {
                since: Instant::now(),
                result,
                stop,
                standing,
                questioned: false,
            },
        );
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
            decision(action, answer.get("content"))
        });
        if let Some(decided) = answered {
            self.decide_ids(ticket.session_id, ticket.action_id, decided)
                .await;
        }
        let progress = Progress::new(context);
        let giving_up = pending.stop.drop_guard();
        let mut result = pending.result;
        let held = tokio::time::sleep(self.hold);
        tokio::pin!(held);
        let mut tick = tokio::time::interval(PROGRESS_EVERY);
        tick.tick().await;
        loop {
            tokio::select! {
                ended = outcome(&mut result) => {
                    giving_up.disarm();
                    return ended;
                }
                () = context.ct.cancelled() => return given_up(),
                () = &mut held => {
                    return self.hold(client, result, giving_up.disarm(), pending.standing);
                }
                _ = tick.tick() => progress.tell().await,
            }
        }
    }

    /// Asks the client's user about the waiting `action`, in a task of its own: the question outlives the call's
    /// request, should the hold run out first, and ends with the call (decided on the minion, or stopped).
    fn ask(
        &self,
        peer: rmcp::Peer<RoleServer>,
        client: &Client,
        action: Action,
        mut result: Outcome,
    ) {
        let params = question(client, &action);
        let handler = self.clone();
        tokio::spawn(async move {
            tokio::select! {
                answer = peer.create_elicitation_with_timeout(params, Some(ANSWER_WAIT)) => {
                    // Not asked, no answer, or the question dismissed: the minion decides.
                    if let Some(decided) = answer
                        .ok()
                        .and_then(|answer| decision(answer.action, answer.content.as_ref()))
                    {
                        handler.decide(&action, decided).await;
                    }
                }
                _ = outcome(&mut result) => {}
            }
        });
    }

    /// Follows a call whose request answered before its action waited (it was queued behind an earlier call of the
    /// client, or still being prepared): once it waits, `standing` knows it, and with `ask_now` the client's user is
    /// asked, as they would have been while the request lasted.
    fn follow(
        &self,
        context: &RequestContext<RoleServer>,
        client: &Arc<Client>,
        waited: oneshot::Receiver<Action>,
        standing: &Standing,
        mut result: Outcome,
        ask_now: bool,
    ) {
        let (handler, peer, client, standing) = (
            self.clone(),
            context.peer.clone(),
            Arc::clone(client),
            Arc::clone(standing),
        );
        tokio::spawn(async move {
            tokio::select! {
                action = waited => {
                    let Ok(action) = action else { return };
                    {
                        let mut standing = lock(&standing);
                        standing.action = Some(action.clone());
                        standing.asked = ask_now;
                    }
                    if ask_now {
                        handler.ask(peer, &client, action, result);
                    }
                }
                _ = outcome(&mut result) => {}
            }
        });
    }

    /// Answers that the call is not finished yet, keeping its `result` for `await_call`: from now on it goes on
    /// whatever the client does, but for its disconnection (`stop` is no longer tied to a request).
    fn hold(
        &self,
        client: &Client,
        result: Outcome,
        stop: CancellationToken,
        standing: Standing,
    ) -> CallToolResult {
        let held = next_pending();
        let Some(ticket) = self.ticket(client, held) else {
            return CallToolResult::error(vec![ContentBlock::text(
                "the call is not finished, and no ticket could be made to await it: it goes on on the minion, \
                 where its result shows",
            )]);
        };
        let stands = self.stands(&standing);
        remember(
            client,
            held,
            Pending {
                since: Instant::now(),
                result,
                stop,
                standing,
                questioned: false,
            },
        );
        not_finished(&ticket, &stands, self.hold)
    }

    /// Where a call not finished stands, for the client: waiting for approval, approved and running, or not yet
    /// started (queued behind an earlier call of the client) or running something that asks nothing.
    fn stands(&self, standing: &Standing) -> String {
        let standing = lock(standing);
        match &standing.action {
            Some(action) if self.agent.waiting().contains(&action.session_id) => format!(
                "It waits for approval on {}, in Kelpy there{}.",
                host(),
                if standing.asked {
                    ", or from your user, who was asked"
                } else {
                    ""
                }
            ),
            Some(_) => format!("It was decided on {} and still runs.", host()),
            None => format!(
                "It runs on {}, or waits for an earlier call of yours to end.",
                host()
            ),
        }
    }

    /// A ticket for the call `held` of `client`, sealed: good for [`ANSWER_WAIT`], and a new one at each wait.
    fn ticket(&self, client: &Client, held: u64) -> Option<String> {
        let options = SealOptions::new()
            .associated_data(client.label.as_bytes())
            .ttl(ANSWER_WAIT);
        self.seal.seal_json_with(&Held { held }, &options).ok()
    }

    /// `await_call`: the result of the client's call whose ticket it gives, awaited for the hold; not finished by
    /// then, a new ticket. A client on 2026-07-28 that can ask its user, and was not asked yet about the call's
    /// action now waiting, gets the question instead, as the call itself would have given it. Giving this request up
    /// stops nothing.
    async fn await_call(
        &self,
        client: &Client,
        arguments: Option<&serde_json::Map<String, serde_json::Value>>,
        context: &RequestContext<RoleServer>,
    ) -> CallToolResponse {
        let Some(ticket) = arguments
            .and_then(|arguments| arguments.get("ticket"))
            .and_then(serde_json::Value::as_str)
        else {
            return CallToolResult::error(vec![ContentBlock::text(format!(
                "{AWAIT_CALL} takes the ticket a call answered with when it was not finished yet"
            ))])
            .into();
        };
        let Ok(Held { held }) = self
            .seal
            .open_json_with::<Held>(ticket.trim(), client.label.as_bytes())
        else {
            return CallToolResult::error(vec![ContentBlock::text(
                "this ticket is not for a call of this client, or it is too old: the call's result shows on the \
                 minion, in this client's conversation",
            )])
            .into();
        };
        let found = lock(&client.pending).get_mut(&held).map(|pending| {
            pending.since = Instant::now();
            (pending.result.clone(), Arc::clone(&pending.standing))
        });
        let Some((mut result, standing)) = found else {
            return CallToolResult::error(vec![ContentBlock::text(
                "this call's result was given already, or kept too long: it shows on the minion, in this client's \
                 conversation",
            )])
            .into();
        };
        let returns_questions = context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
            && context.client_capabilities().as_ref().is_some_and(elicits);
        if returns_questions && let Some(asked) = self.ask_back(client, held, &standing) {
            return asked;
        }
        let progress = Progress::new(context);
        let held_for = tokio::time::sleep(self.hold);
        tokio::pin!(held_for);
        let mut tick = tokio::time::interval(PROGRESS_EVERY);
        tick.tick().await;
        loop {
            tokio::select! {
                ended = outcome(&mut result) => {
                    lock(&client.pending).remove(&held);
                    return ended.into();
                }
                () = context.ct.cancelled() => break,
                () = &mut held_for => break,
                _ = tick.tick() => progress.tell().await,
            }
        }
        if returns_questions && let Some(asked) = self.ask_back(client, held, &standing) {
            return asked;
        }
        match self.ticket(client, held) {
            Some(ticket) => not_finished(&ticket, &self.stands(&standing), self.hold).into(),
            None => CallToolResult::error(vec![ContentBlock::text(
                "the call is not finished, and no new ticket could be made: it goes on on the minion, where its \
                 result shows",
            )])
            .into(),
        }
    }

    /// The question about the held call `held`, should its action wait without the client having been asked, or
    /// should its question have gone back by this ticket already: the client gives it again when that answer was lost.
    /// The call then awaits the answer as [`Handler::question`] has it, and by its ticket still.
    fn ask_back(
        &self,
        client: &Client,
        held: u64,
        standing: &Standing,
    ) -> Option<CallToolResponse> {
        let (result, stop, standing) = {
            let mut pending = lock(&client.pending);
            let pending = pending.get_mut(&held)?;
            let stand = lock(standing);
            let waits = stand
                .action
                .as_ref()
                .is_some_and(|action| self.agent.waiting().contains(&action.session_id));
            if !waits || (stand.asked && !pending.questioned) {
                return None;
            }
            pending.questioned = true;
            (
                pending.result.clone(),
                pending.stop.clone(),
                Arc::clone(&pending.standing),
            )
        };
        let action = lock(&standing).action.clone()?;
        Some(self.question(client, &action, result, stop, standing))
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

/// The decision in an answer: an approval accepted approves; anything else accepted, or the question declined,
/// denies. The question dismissed (cancel) decides nothing: the action still waits on the minion, as it may when the
/// client closes a question whose call answered meanwhile.
fn decision(action: ElicitationAction, content: Option<&serde_json::Value>) -> Option<Decision> {
    let chosen = content
        .and_then(|content| content.get("decision"))
        .and_then(serde_json::Value::as_str);
    match (action, chosen) {
        (ElicitationAction::Accept, Some(APPROVE)) => Some(Decision::Approve),
        (ElicitationAction::Cancel, _) => None,
        _ => Some(Decision::Deny),
    }
}

/// A number for a call whose request answered before it ended.
fn next_pending() -> u64 {
    static PENDING: AtomicU64 = AtomicU64::new(0);
    PENDING.fetch_add(1, Ordering::Relaxed) + 1
}

/// Keeps `pending` as the call `number` of `client`, forgetting those nobody asked about for long.
fn remember(client: &Client, number: u64, pending: Pending) {
    let mut pending_calls = lock(&client.pending);
    pending_calls.retain(|_, pending: &mut Pending| pending.since.elapsed() < ANSWER_WAIT * 2);
    pending_calls.insert(number, pending);
}

/// The call's result, once it has one.
async fn outcome(result: &mut Outcome) -> CallToolResult {
    match result.wait_for(Option::is_some).await {
        Ok(ended) => ended.clone().unwrap_or_else(not_carried_out),
        Err(_) => not_carried_out(),
    }
}

/// What a call not finished within the hold answers: where it is, and the ticket to await it with.
fn not_finished(ticket: &str, stands: &str, hold: Duration) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(format!(
        "Not finished yet. {stands} Do not make the call again: call {AWAIT_CALL} with this ticket to wait for its \
         result (up to {} s each time; call it again for as long as it answers \"Not finished yet\").\n\nticket: \
         {ticket}",
        hold.as_secs().max(1)
    ))])
}

/// `await_call`, as clients see it.
fn await_call_tool() -> Tool {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "ticket": {
                "type": "string",
                "description": "The ticket the call answered with."
            }
        },
        "required": ["ticket"]
    });
    let serde_json::Value::Object(schema) = schema else {
        unreachable!("an object")
    };
    Tool::new(
        AWAIT_CALL,
        "Waits for the result of one of your calls that answered \"Not finished yet\" (it waits for approval on \
         this computer, or still runs), given the ticket it answered with. Returns the call's result, or \"Not \
         finished yet\" again with a new ticket: call again with that one. Never make the call itself again.",
        Arc::new(schema),
    )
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
