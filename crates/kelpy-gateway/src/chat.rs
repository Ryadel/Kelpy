//! The conversation API: provider settings, conversations, and answers streamed as Server-Sent Events.
//!
//! | Route | |
//! |---|---|
//! | `GET /api/provider`, `PUT /api/provider` | provider settings; the API key is accepted but never returned |
//! | `POST /api/provider/models` | the models a service offers, for the setup; takes the key being entered |
//! | `GET /api/suggestions`, `PUT /api/suggestions` | whether the next message is suggested after each answer |
//! | `GET /api/sessions`, `POST /api/sessions` | list (each with whether an answer is being written), create |
//! | `PATCH /api/sessions/{id}`, `DELETE /api/sessions/{id}` | change the title, explanations, access or approval mode; delete |
//! | `GET /api/sessions/{id}/messages` | the messages with their actions, and whether an answer is being written |
//! | `POST /api/sessions/{id}/messages` | send a message; the answer streams back as SSE, or, while one is being written, the message waits for it: a single `queued` event |
//! | `GET /api/sessions/{id}/answer` | follow the answer being written, from where it is, and those going on after it, as SSE |
//! | `DELETE /api/sessions/{id}/queue/{queued}` | take back a message waiting for the answer: returns it |
//! | `POST /api/sessions/{id}/cancel` | stop the answer being written; the messages waiting for it go back |
//! | `POST /api/sessions/{id}/actions/{action}` | approve or deny an action waiting for a decision |
//! | `POST /api/sessions/{id}/actions/{action}/stop` | stop an action running; the answer goes on |
//! | `POST /api/sessions/{id}/actions/{action}/restore` | put a file back from the backup of a change: `preview` shows it, `fingerprint` runs what was shown |
//! | `GET /api/sessions/{id}/report` | the handover report, in Markdown |
//! | `GET /api/sessions/{id}/export` | the operations that succeeded, as JSON |
//! | `GET /api/differences`, `POST /api/differences/check` | changes made outside Kelpy; check again now |
//! | `POST /api/differences/{id}/accept` | keep what was found |
//! | `POST /api/sessions/{id}/differences/{difference}/put-back` | put Kelpy's version back: `preview` shows it, `fingerprint` runs what was shown |

use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream;
use kelpy_core::agent::{
    Access, Action, Agent, AgentError, AnswerEvents, Approval, ChatEvent, ContextUse, ModelQuery,
    Modes, ProviderUpdate, QueuedMessage, Sent,
};
use kelpy_core::providers::ProviderError;
use kelpy_core::storage::{Message, Session, StoreError};
use serde::{Deserialize, Serialize};

use crate::Activity;
use crate::chatgpt::chatgpt_failure;
use crate::copilot::copilot_failure;

#[derive(Clone)]
pub struct ChatState {
    pub agent: Arc<Agent>,
    pub activity: Arc<Activity>,
}

pub fn routes() -> Router<ChatState> {
    Router::new()
        .route("/api/provider", get(provider).put(configure_provider))
        .route("/api/provider/models", post(provider_models))
        .route("/api/suggestions", get(suggestions).put(set_suggestions))
        .route("/api/sessions", get(sessions).post(create_session))
        .route(
            "/api/sessions/{id}",
            axum::routing::patch(update_session).delete(delete_session),
        )
        .route(
            "/api/sessions/{id}/messages",
            get(messages).post(send_message),
        )
        .route("/api/sessions/{id}/answer", get(follow_answer))
        .route(
            "/api/sessions/{id}/queue/{queued}",
            axum::routing::delete(unqueue),
        )
        .route("/api/sessions/{id}/cancel", post(cancel))
        .route("/api/sessions/{id}/actions/{action}", post(decide))
        .route(
            "/api/sessions/{id}/actions/{action}/stop",
            post(stop_action),
        )
        .route("/api/sessions/{id}/actions/{action}/restore", post(restore))
        .route("/api/sessions/{id}/report", get(report))
        .route("/api/sessions/{id}/export", get(export))
        .route("/api/differences", get(differences))
        .route("/api/differences/check", post(check_differences))
        .route("/api/differences/{id}/accept", post(accept_difference))
        .route(
            "/api/sessions/{id}/differences/{difference}/put-back",
            post(put_back),
        )
}

async fn provider(State(state): State<ChatState>) -> Response {
    Json(state.agent.provider_info()).into_response()
}

async fn configure_provider(
    State(state): State<ChatState>,
    Json(update): Json<ProviderUpdate>,
) -> Response {
    match state.agent.configure_provider(update) {
        Ok(info) => Json(info).into_response(),
        Err(error) => failure(&error),
    }
}

/// Whether the administrator's next message is suggested after each answer.
#[derive(Serialize, Deserialize)]
struct Suggestions {
    enabled: bool,
}

async fn suggestions(State(state): State<ChatState>) -> Response {
    Json(Suggestions {
        enabled: state.agent.suggestions(),
    })
    .into_response()
}

async fn set_suggestions(
    State(state): State<ChatState>,
    Json(Suggestions { enabled }): Json<Suggestions>,
) -> Response {
    match state.agent.set_suggestions(enabled) {
        Ok(()) => Json(Suggestions { enabled }).into_response(),
        Err(error) => failure(&error),
    }
}

/// A POST, not a GET: the request may carry the API key being entered.
async fn provider_models(
    State(state): State<ChatState>,
    Json(query): Json<ModelQuery>,
) -> Response {
    match state.agent.models(query).await {
        Ok(list) => Json(list).into_response(),
        Err(error) => failure(&error),
    }
}

/// A conversation as listed: with whether an answer is being written in it, and whether an action of it waits for
/// approval.
#[derive(Serialize)]
struct Listed {
    #[serde(flatten)]
    session: Session,
    running: bool,
    waiting: bool,
}

async fn sessions(State(state): State<ChatState>) -> Response {
    match state.agent.sessions().await {
        Ok(sessions) => {
            let waiting = state.agent.waiting();
            let listed: Vec<Listed> = sessions
                .into_iter()
                .map(|session| Listed {
                    running: state.agent.is_running(session.id),
                    waiting: waiting.binary_search(&session.id).is_ok(),
                    session,
                })
                .collect();
            Json(listed).into_response()
        }
        Err(error) => failure(&error),
    }
}

/// The modes are chosen before the first message, so that they apply to the first answer.
#[derive(Deserialize, Default)]
struct NewSession {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    explanations: bool,
    #[serde(default)]
    access: Access,
    #[serde(default)]
    approval: Approval,
}

/// The body is optional: empty means an untitled conversation with the default modes.
async fn create_session(State(state): State<ChatState>, body: axum::body::Bytes) -> Response {
    let request: NewSession = if body.iter().all(u8::is_ascii_whitespace) {
        NewSession::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(request) => request,
            Err(parse) => return error(StatusCode::BAD_REQUEST, "invalid", parse.to_string()),
        }
    };
    match state
        .agent
        .create_session(
            request.title.as_deref(),
            Modes {
                explanations: request.explanations,
                access: request.access,
                approval: request.approval,
            },
        )
        .await
    {
        Ok(session) => (StatusCode::CREATED, Json(session)).into_response(),
        Err(error) => failure(&error),
    }
}

/// The fields to change; at least one.
#[derive(Deserialize)]
struct SessionChange {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    explanations: Option<bool>,
    #[serde(default)]
    access: Option<Access>,
    #[serde(default)]
    approval: Option<Approval>,
    /// A kind of risk the conversation no longer always approves, such as `deletes`.
    #[serde(default)]
    revoke_always: Option<String>,
}

async fn update_session(
    State(state): State<ChatState>,
    Path(id): Path<i64>,
    Json(change): Json<SessionChange>,
) -> Response {
    let mut session = None;
    if let Some(title) = &change.title {
        match state.agent.rename_session(id, title).await {
            Ok(renamed) => session = Some(renamed),
            Err(error) => return failure(&error),
        }
    }
    if let Some(explanations) = change.explanations {
        match state.agent.set_explanations(id, explanations).await {
            Ok(changed) => session = Some(changed),
            Err(error) => return failure(&error),
        }
    }
    if let Some(access) = change.access {
        match state.agent.set_access(id, access).await {
            Ok(changed) => session = Some(changed),
            Err(error) => return failure(&error),
        }
    }
    if let Some(approval) = change.approval {
        match state.agent.set_approval(id, approval).await {
            Ok(changed) => session = Some(changed),
            Err(error) => return failure(&error),
        }
    }
    if let Some(risk) = &change.revoke_always {
        match state.agent.revoke_always(id, risk).await {
            Ok(changed) => session = Some(changed),
            Err(error) => return failure(&error),
        }
    }
    match session {
        Some(session) => Json(session).into_response(),
        None => error(
            StatusCode::BAD_REQUEST,
            "invalid",
            "nothing to change".into(),
        ),
    }
}

async fn delete_session(State(state): State<ChatState>, Path(id): Path<i64>) -> Response {
    match state.agent.delete_session(id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => failure(&error),
    }
}

#[derive(Serialize)]
struct Conversation {
    messages: Vec<Message>,
    /// The operations the administrator asked for, such as putting a file back: in the Command log, not in answers.
    administrator_actions: Vec<Action>,
    /// An answer is being written: its latest saved text is in `messages`, and it will complete on its own.
    running: bool,
    /// The messages waiting for the answer being written, oldest first.
    queued: Vec<QueuedMessage>,
    /// The last message the summary given to the model covers, if the older messages are summarised.
    summarised_through: Option<i64>,
    /// What the latest answer took of the model's context window.
    context: Option<ContextUse>,
}

async fn messages(State(state): State<ChatState>, Path(id): Path<i64>) -> Response {
    let conversation = async {
        let messages = state.agent.messages(id).await?;
        Ok::<_, AgentError>(Conversation {
            context: state.agent.context_use(&messages).await,
            messages,
            administrator_actions: state.agent.administrator_actions(id).await?,
            running: state.agent.is_running(id),
            queued: state.agent.queued(id),
            summarised_through: state.agent.summarised_through(id).await?,
        })
    };
    match conversation.await {
        Ok(conversation) => Json(conversation).into_response(),
        Err(error) => failure(&error),
    }
}

#[derive(Deserialize)]
struct Send {
    content: String,
    /// Uploaded images shown with the message, by name.
    #[serde(default)]
    images: Vec<String>,
}

/// Starts the answer and streams its events, or queues the message for the answer being written and says so in a
/// single `queued` event. Closing the stream does not stop the answer: it is saved anyway.
async fn send_message(
    State(state): State<ChatState>,
    Path(id): Path<i64>,
    Json(request): Json<Send>,
) -> Response {
    match state
        .agent
        .send_with_images(id, &request.content, &request.images, state.activity.busy())
        .await
    {
        Ok(Sent::Started(answer)) => stream_answer(answer),
        Ok(Sent::Queued(message)) => queued(message),
        Err(error) => failure(&error),
    }
}

/// What a message queued is told: `{"type": "queued", "message": {...}}`, alone in its stream.
fn queued(message: QueuedMessage) -> Response {
    #[derive(Serialize)]
    #[serde(tag = "type", rename = "queued")]
    struct Queued {
        message: QueuedMessage,
    }
    let data = serde_json::to_string(&Queued { message }).unwrap_or_default();
    let event = Event::default().event("queued").data(data);
    Sse::new(stream::iter([Ok::<_, Infallible>(event)])).into_response()
}

async fn unqueue(State(state): State<ChatState>, Path((id, queued)): Path<(i64, u64)>) -> Response {
    match state.agent.unqueue(id, queued) {
        Ok(message) => Json(message).into_response(),
        Err(error) => failure(&error),
    }
}

/// Streams the answer being written, for an interface that did not start it or reconnected.
async fn follow_answer(State(state): State<ChatState>, Path(id): Path<i64>) -> Response {
    match state.agent.follow(id) {
        Some(answer) => stream_answer(answer),
        None => not_running(),
    }
}

fn stream_answer(answer: AnswerEvents) -> Response {
    let events = stream::unfold(answer, |mut answer| async move {
        let event = answer.next().await?;
        let name = match &event {
            ChatEvent::User { .. } => "user",
            ChatEvent::Started { .. } => "started",
            ChatEvent::Delta { .. } => "delta",
            ChatEvent::Action { .. } => "action",
            ChatEvent::Done { .. } => "done",
        };
        let data = serde_json::to_string(&event).unwrap_or_default();
        Some((
            Ok::<_, Infallible>(Event::default().event(name).data(data)),
            answer,
        ))
    });
    Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response()
}

fn not_running() -> Response {
    error(
        StatusCode::NOT_FOUND,
        "not_running",
        "no answer is being written".into(),
    )
}

async fn cancel(State(state): State<ChatState>, Path(id): Path<i64>) -> Response {
    if state.agent.cancel(id) {
        StatusCode::NO_CONTENT.into_response()
    } else {
        not_running()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Approve,
    Deny,
}

#[derive(Deserialize)]
struct Decision {
    decision: Verdict,
    /// With an approval: the Approval mode to switch the conversation to, in which it would not have asked.
    #[serde(default)]
    switch_to: Option<Approval>,
    /// With an approval: approve the action's kind of risk for every later command of the conversation.
    #[serde(default)]
    always: bool,
}

async fn decide(
    State(state): State<ChatState>,
    Path((id, action)): Path<(i64, i64)>,
    Json(decision): Json<Decision>,
) -> Response {
    let approve = matches!(decision.decision, Verdict::Approve);
    match state
        .agent
        .decide(id, action, approve, decision.switch_to, decision.always)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => failure(&error),
    }
}

async fn stop_action(
    State(state): State<ChatState>,
    Path((id, action)): Path<(i64, i64)>,
) -> Response {
    match state.agent.stop_action(id, action) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => failure(&error),
    }
}

/// An operation of the administrator: shown first with `preview`, then run with the `fingerprint` the preview gave.
#[derive(Deserialize)]
struct Operation {
    #[serde(default)]
    preview: bool,
    fingerprint: Option<String>,
}

/// What the operation is asked to do: `None` to show it, else the fingerprint of the change shown, to run it. Fails
/// with why the body is not one of the two.
fn operation(body: &[u8]) -> Result<Option<String>, String> {
    let operation: Operation = serde_json::from_slice(body).map_err(|parse| parse.to_string())?;
    match (operation.preview, operation.fingerprint) {
        (true, None) => Ok(None),
        (false, Some(fingerprint)) => Ok(Some(fingerprint)),
        _ => Err("send either `preview`, or the `fingerprint` of the change shown".into()),
    }
}

async fn restore(
    State(state): State<ChatState>,
    Path((id, action)): Path<(i64, i64)>,
    body: axum::body::Bytes,
) -> Response {
    let confirmed = match operation(&body) {
        Ok(confirmed) => confirmed,
        Err(why) => return error(StatusCode::BAD_REQUEST, "invalid", why),
    };
    // Kelpy does not stop for inactivity while it changes a file.
    let _busy = state.activity.busy();
    match state.agent.restore(id, action, confirmed).await {
        Ok(operated) => Json(operated).into_response(),
        Err(error) => failure(&error),
    }
}

async fn put_back(
    State(state): State<ChatState>,
    Path((id, difference)): Path<(i64, i64)>,
    body: axum::body::Bytes,
) -> Response {
    let confirmed = match operation(&body) {
        Ok(confirmed) => confirmed,
        Err(why) => return error(StatusCode::BAD_REQUEST, "invalid", why),
    };
    let _busy = state.activity.busy();
    match state.agent.put_back(id, difference, confirmed).await {
        Ok(operated) => Json(operated).into_response(),
        Err(error) => failure(&error),
    }
}

async fn report(State(state): State<ChatState>, Path(id): Path<i64>) -> Response {
    match state.agent.report(id).await {
        Ok(report) => (
            [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
            report,
        )
            .into_response(),
        Err(error) => failure(&error),
    }
}

async fn export(State(state): State<ChatState>, Path(id): Path<i64>) -> Response {
    match state.agent.export(id).await {
        Ok(export) => Json(export).into_response(),
        Err(error) => failure(&error),
    }
}

async fn differences(State(state): State<ChatState>) -> Response {
    match state.agent.differences().await {
        Ok(differences) => Json(differences).into_response(),
        Err(error) => failure(&error),
    }
}

/// Checks the server now, then lists the differences.
async fn check_differences(State(state): State<ChatState>) -> Response {
    let _busy = state.activity.busy();
    if let Err(error) = state.agent.check_server().await {
        return failure(&error);
    }
    differences(State(state)).await
}

async fn accept_difference(State(state): State<ChatState>, Path(id): Path<i64>) -> Response {
    match state.agent.accept_difference(id).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(error) => failure(&error),
    }
}

#[derive(Serialize)]
struct ErrorBody {
    /// Stable, for the interfaces: `not_configured`, `missing_key`, `missing_base_url`, `busy`, `stopping`,
    /// `deleting`, `not_found`, `not_running`, `not_waiting`, `not_queued`, `invalid`, `internal`, and those of
    /// [`chatgpt_failure`] and [`copilot_failure`].
    code: &'static str,
    error: String,
}

fn failure(failure: &AgentError) -> Response {
    let (status, code) = match failure {
        AgentError::NotConfigured => (StatusCode::CONFLICT, "not_configured"),
        AgentError::Provider(ProviderError::MissingKey { .. }) => {
            (StatusCode::CONFLICT, "missing_key")
        }
        AgentError::Provider(ProviderError::MissingBaseUrl) => {
            (StatusCode::BAD_REQUEST, "missing_base_url")
        }
        AgentError::Busy => (StatusCode::CONFLICT, "busy"),
        AgentError::Stopped => (StatusCode::CONFLICT, "stopped"),
        AgentError::Stopping => (StatusCode::SERVICE_UNAVAILABLE, "stopping"),
        AgentError::Deleting => (StatusCode::CONFLICT, "deleting"),
        AgentError::NotWaiting => (StatusCode::CONFLICT, "not_waiting"),
        AgentError::NotRunning => (StatusCode::CONFLICT, "not_running"),
        AgentError::NotQueued => (StatusCode::CONFLICT, "not_queued"),
        AgentError::EmptyMessage | AgentError::Invalid(_) => (StatusCode::BAD_REQUEST, "invalid"),
        AgentError::Store(
            StoreError::SessionNotFound(_)
            | StoreError::ActionNotFound(_)
            | StoreError::DifferenceNotFound(_),
        ) => (StatusCode::NOT_FOUND, "not_found"),
        AgentError::ChatGpt(failure) => return chatgpt_failure(failure),
        AgentError::Copilot(failure) => return copilot_failure(failure),
        AgentError::Vault(_) => (StatusCode::CONFLICT, "vault_state"),
        AgentError::Provider(_)
        | AgentError::Store(_)
        | AgentError::Config(_)
        | AgentError::NotStarted => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    };
    error(status, code, failure.to_string())
}

pub(crate) fn error(status: StatusCode, code: &'static str, message: String) -> Response {
    (
        status,
        Json(ErrorBody {
            code,
            error: message,
        }),
    )
        .into_response()
}
