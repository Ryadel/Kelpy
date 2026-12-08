//! Signing in with GitHub Copilot from an interface.
//!
//! | Route | |
//! |---|---|
//! | `GET /api/copilot` | the GitHub login signed in, on which GitHub, and how |
//! | `POST /api/copilot/code` | signs in (`client`, `domain`, `keep`); streams the code to approve, then the outcome, as SSE |
//! | `GET /api/copilot/plan` | the plan and this month's allowance |
//! | `GET /api/copilot/models` | the plan's models, with their prices |
//! | `POST /api/copilot/sign-out` | ends the session; `{forgotten}`: removed from disk |
//!
//! A sign-in lasts as long as its stream: closing the stream abandons it.

use std::convert::Infallible;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{StreamExt, stream};
use kelpy_core::chatgpt::Lifetime;
use kelpy_core::copilot::CopilotError;
use kelpy_core::providers::copilot::{Client, SignInError};
use serde::{Deserialize, Serialize};

use crate::chat::error;
use crate::chatgpt::{ChatGptState, qr_code};

pub fn routes() -> Router<ChatGptState> {
    Router::new()
        .route("/api/copilot", get(status))
        .route("/api/copilot/code", post(code))
        .route("/api/copilot/plan", get(plan))
        .route("/api/copilot/models", get(models))
        .route("/api/copilot/sign-out", post(sign_out))
}

async fn status(State(state): State<ChatGptState>) -> Response {
    Json(state.agent.copilot().status()).into_response()
}

/// An event of a sign-in.
#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum CodeEvent {
    /// The code to approve, the address where, and a QR code of that address as an SVG image.
    Code {
        verification_url: String,
        user_code: String,
        /// Seconds the code can be approved.
        expires_in: u64,
        qr: String,
    },
    SignedIn {
        login: String,
    },
    Failed {
        code: &'static str,
        error: String,
    },
}

#[derive(Deserialize)]
struct SignIn {
    client: Client,
    /// `github.com`, or a GitHub Enterprise tenant such as `acme.ghe.com`.
    #[serde(default)]
    domain: String,
    /// Save the sign-in on this computer, across restarts; off unless the user turned it on.
    #[serde(default)]
    keep: bool,
}

async fn code(State(state): State<ChatGptState>, Json(request): Json<SignIn>) -> Response {
    let lifetime = if request.keep {
        Lifetime::Kept
    } else {
        Lifetime::Run
    };
    let sign_in = match state
        .agent
        .copilot()
        .start_code(request.client, &request.domain, lifetime)
        .await
    {
        Ok(sign_in) => sign_in,
        Err(failure) => return copilot_failure(&failure),
    };
    let issued = sign_in.code();
    let first = CodeEvent::Code {
        qr: qr_code(&issued.verification_uri),
        verification_url: issued.verification_uri.clone(),
        user_code: issued.user_code.clone(),
        expires_in: issued.lifetime.as_secs(),
    };
    // Someone is signing in: Kelpy is not idle until the sign-in ends.
    let busy = state.activity.busy();
    let agent = state.agent;
    let outcome = async move {
        let _busy = busy;
        match agent.copilot().finish_code(sign_in).await {
            Ok(login) => CodeEvent::SignedIn { login },
            Err(failure) => CodeEvent::Failed {
                code: classify(&failure).1,
                error: failure.to_string(),
            },
        }
    };
    let events = stream::once(async { first })
        .chain(stream::once(outcome))
        .map(|event| {
            let data = serde_json::to_string(&event).unwrap_or_default();
            Ok::<_, Infallible>(Event::default().data(data))
        });
    Sse::new(events)
        .keep_alive(KeepAlive::default())
        .into_response()
}

async fn plan(State(state): State<ChatGptState>) -> Response {
    match state.agent.copilot().plan().await {
        Ok(plan) => Json(plan).into_response(),
        Err(failure) => copilot_failure(&failure),
    }
}

async fn models(State(state): State<ChatGptState>) -> Response {
    match state.agent.copilot().models().await {
        Ok(models) => Json(models).into_response(),
        Err(failure) => copilot_failure(&failure),
    }
}

async fn sign_out(State(state): State<ChatGptState>) -> Response {
    Json(state.agent.copilot().sign_out()).into_response()
}

pub fn copilot_failure(failure: &CopilotError) -> Response {
    let (status, code) = classify(failure);
    error(status, code, failure.to_string())
}

/// `not_signed_in` when a new sign-in is needed, `no_copilot` for an account without a plan Kelpy can use,
/// `unknown_model` for a model the plan does not offer, `invalid` for an address that is not GitHub's,
/// `sign_in_failed` when a sign-in did not complete, `provider` when GitHub could not be reached or answered
/// unexpectedly.
fn classify(failure: &CopilotError) -> (StatusCode, &'static str) {
    match failure {
        CopilotError::NotSignedIn | CopilotError::SignIn(SignInError::Ended) => {
            (StatusCode::CONFLICT, "not_signed_in")
        }
        CopilotError::SignIn(SignInError::NoCopilot) => (StatusCode::BAD_REQUEST, "no_copilot"),
        CopilotError::UnknownModel(_) => (StatusCode::BAD_REQUEST, "unknown_model"),
        CopilotError::InvalidDomain => (StatusCode::BAD_REQUEST, "invalid"),
        CopilotError::SignIn(SignInError::Provider(_)) => (StatusCode::BAD_GATEWAY, "provider"),
        CopilotError::Save(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal"),
        CopilotError::Abandoned | CopilotError::SignIn(_) => {
            (StatusCode::BAD_REQUEST, "sign_in_failed")
        }
    }
}
