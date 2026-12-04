//! Minion mode: this Kelpy's tools served over MCP to another Kelpy or an MCP client, turned on and off here.
//!
//! | Route | |
//! |---|---|
//! | `GET /api/minion` | Minion mode, if on: port, addresses, token, certificate fingerprint |
//! | `POST /api/minion` | `{ "on": true }` turns it on (closing after 1 h without calls), `{ "on": false }` off |
//! | `GET /api/minion/ca.pem` | the minion's CA, for clients to trust |
//! | `POST /api/minion/token` | a new token, kept for the next starts too; the clients connected are dropped |

use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use kelpy_minion::Switch;
use serde::Deserialize;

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
