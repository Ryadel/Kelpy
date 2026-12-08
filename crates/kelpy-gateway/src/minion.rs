//! Minion mode: this Kelpy's tools served over MCP to another Kelpy or an MCP client, turned on and off here.
//!
//! | Route | |
//! |---|---|
//! | `GET /api/minion` | Minion mode, if on: port, addresses, token, certificate fingerprint |
//! | `POST /api/minion` | `{ "on": true }` turns it on (closing after 1 h without calls), `{ "on": false }` off |
//! | `GET /api/minion/ca.pem` | the minion's CA, for clients to trust |
//! | `POST /api/minion/token` | a new token, kept for the next starts too; the clients connected are dropped |
//! | `GET /api/minion/modes` | what new clients' conversations start with: `{ "access", "approval" }`, on or off |
//! | `PUT /api/minion/modes` | changes it, for the clients that connect from now on |
//! | `POST /api/minion/clients/{id}/disconnect` | disconnects the client of that connection; refused until Minion mode starts again or the token is renewed |

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use kelpy_core::agent::{Access, Approval};
use kelpy_minion::Switch;
use serde::{Deserialize, Serialize};

use crate::chat::error;

/// Turned on from an interface, Minion mode closes after this long without calls: only Kelpy's own start with
/// `--minion` keeps it for as long as Kelpy runs.
pub const IDLE_CLOSE: Duration = Duration::from_secs(60 * 60);

/// How long turning it off waits for the calls under way.
const STOP_GRACE: Duration = Duration::from_secs(5);

pub fn routes() -> Router<Arc<Switch>> {
    Router::new()
        .route("/api/minion", get(view).post(set))
        .route("/api/minion/ca.pem", get(ca))
        .route("/api/minion/token", axum::routing::post(renew_token))
        .route("/api/minion/modes", get(modes).put(set_modes))
        .route(
            "/api/minion/clients/{id}/disconnect",
            axum::routing::post(disconnect),
        )
}

/// What new clients' conversations start with.
#[derive(Serialize, Deserialize)]
struct StartingModes {
    access: Access,
    approval: Approval,
}

#[derive(Deserialize)]
struct Set {
    on: bool,
}

async fn view(State(switch): State<Arc<Switch>>) -> Response {
    Json(switch.view()).into_response()
}

async fn set(State(switch): State<Arc<Switch>>, Json(set): Json<Set>) -> Response {
    if !set.on {
        switch.disable(STOP_GRACE).await;
        return Json(switch.view()).into_response();
    }
    match switch.enable(Some(IDLE_CLOSE)).await {
        Ok(view) => Json(Some(view)).into_response(),
        Err(failure) => error(
            StatusCode::CONFLICT,
            "minion_not_started",
            format!("Minion mode could not start: {failure}"),
        ),
    }
}

async fn modes(State(switch): State<Arc<Switch>>) -> Response {
    let modes = switch.modes();
    Json(StartingModes {
        access: modes.access,
        approval: modes.approval,
    })
    .into_response()
}

async fn set_modes(
    State(switch): State<Arc<Switch>>,
    Json(modes): Json<StartingModes>,
) -> Response {
    // A client with no access would be served nothing, and a minion serves no plans.
    if modes.access == Access::None || modes.approval == Approval::Plan {
        return error(
            StatusCode::BAD_REQUEST,
            "minion_modes_not_allowed",
            "A minion's clients start with System access Read-only or Full, and Approval mode Ask or Auto".to_owned(),
        );
    }
    switch.set_modes(modes.access, modes.approval).await;
    Json(modes).into_response()
}

async fn disconnect(State(switch): State<Arc<Switch>>, Path(id): Path<u64>) -> Response {
    if switch.disconnect(id).await {
        StatusCode::NO_CONTENT.into_response()
    } else {
        error(
            StatusCode::NOT_FOUND,
            "minion_client_not_found",
            "No client of Minion mode is connected with that number".to_owned(),
        )
    }
}

async fn renew_token(State(switch): State<Arc<Switch>>) -> Response {
    match switch.renew_token().await {
        Ok(view) => Json(view).into_response(),
        Err(failure) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "minion_token_not_renewed",
            format!("The token could not be replaced: {failure}"),
        ),
    }
}

async fn ca(State(switch): State<Arc<Switch>>) -> Response {
    match switch.view().and_then(|view| view.ca_pem) {
        Some(pem) => (
            [
                (header::CONTENT_TYPE, "application/x-pem-file"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"kelpy-minion-ca.pem\"",
                ),
            ],
            pem,
        )
            .into_response(),
        None => error(
            StatusCode::NOT_FOUND,
            "no_minion_ca",
            "Minion mode is off, or uses a certificate of yours".to_owned(),
        ),
    }
}
