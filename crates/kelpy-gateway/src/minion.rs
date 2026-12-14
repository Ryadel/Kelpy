//! Minion mode: this Kelpy's tools served over MCP to another Kelpy or an MCP client, turned on and off here.
//!
//! | Route | |
//! |---|---|
//! | `GET /api/minion` | Minion mode, if on: port, addresses, accesses with their tokens, certificate fingerprint, the address clients use |
//! | `POST /api/minion` | `{ "on": true, "settings"? }` turns it on, with the settings given kept for the next start; `{ "on": false }` off |
//! | `GET /api/minion/settings` | how the next start goes: port, connection, addresses, networks, closing, the address clients use |
//! | `GET /api/minion/ca.pem` | the minion's CA, for clients to trust |
//! | `POST /api/minion/accesses` | `{ "name" }`: a new access with a token of its own, kept for the next starts |
//! | `DELETE /api/minion/accesses/{id}` | removes an access: its clients are dropped |
//! | `POST /api/minion/accesses/{id}/token` | a new token for an access: its clients are dropped |
//! | `PUT /api/minion/accesses/{id}/confirm` | `{ "confirm" }`: ask about each new client of that access, or not |
//! | `PUT /api/minion/confirm` | `{ "confirm" }`: ask about each new client whatever its access, now and at the next start |
//! | `PUT /api/minion/trust-new` | `{ "trust_new" }`: give each new client Full trust as it comes in, now and at the next start |
//! | `GET /api/minion/modes` | what new clients' conversations start with: `{ "access", "approval" }`, on or off |
//! | `PUT /api/minion/modes` | changes it, for the clients that connect from now on |
//! | `POST /api/minion/pairing` | a new pairing code, in place of the one before, to exchange once for a temporary access |
//! | `DELETE /api/minion/pairing` | voids the pairing code waiting |
//! | `PUT /api/minion/clients/{id}/trust` | `{ "trusted", "interface"? }`: Full trust for the client of that connection, or not |
//! | `POST /api/minion/clients/{id}/disconnect` | disconnects the client of that connection; refused until Minion mode starts again or its access's token is renewed |

use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use kelpy_core::agent::{Access, Approval};
use kelpy_minion::{MinionError, Settings, Switch};
use serde::{Deserialize, Serialize};

use crate::chat::error;
use crate::connections::Interface;

/// How long turning it off waits for the calls under way.
const STOP_GRACE: Duration = Duration::from_secs(5);

pub fn routes() -> Router<Arc<Switch>> {
    Router::new()
        .route("/api/minion", get(view).post(set))
        .route("/api/minion/settings", get(settings))
        .route("/api/minion/ca.pem", get(ca))
        .route("/api/minion/accesses", post(add_access))
        .route("/api/minion/accesses/{id}", delete(remove_access))
        .route("/api/minion/accesses/{id}/token", post(renew_access))
        .route("/api/minion/accesses/{id}/confirm", put(set_access_confirm))
        .route("/api/minion/confirm", put(set_confirm))
        .route("/api/minion/trust-new", put(set_trust_new))
        .route("/api/minion/modes", get(modes).put(set_modes))
        .route(
            "/api/minion/pairing",
            post(new_pairing).delete(cancel_pairing),
        )
        .route("/api/minion/clients/{id}/trust", put(set_trusted))
        .route("/api/minion/clients/{id}/disconnect", post(disconnect))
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
    /// How it starts, kept for the next start; as last chosen if none.
    #[serde(default)]
    settings: Option<Settings>,
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

#[derive(Deserialize)]
struct Confirm {
    confirm: bool,
}

#[derive(Deserialize)]
struct Trust {
    trusted: bool,
    /// Where it is set, for the log.
    #[serde(default)]
    interface: Interface,
}

async fn view(State(switch): State<Arc<Switch>>) -> Response {
    Json(switch.view()).into_response()
}

async fn set(State(switch): State<Arc<Switch>>, Json(set): Json<Set>) -> Response {
    if !set.on {
        switch.disable(STOP_GRACE).await;
        return Json(switch.view()).into_response();
    }
    let settings = set.settings.unwrap_or_else(|| switch.settings());
    match switch.enable_with(settings).await {
        Ok(view) => Json(Some(view)).into_response(),
        Err(MinionError::Access(problem)) => error(
            StatusCode::BAD_REQUEST,
            "minion_settings_not_valid",
            problem,
        ),
        Err(failure) => error(
            StatusCode::CONFLICT,
            "minion_not_started",
            format!("Minion mode could not start: {failure}"),
        ),
    }
}

async fn settings(State(switch): State<Arc<Switch>>) -> Response {
    Json(switch.settings()).into_response()
}

/// An error of an access: Minion mode off, or what was asked not right.
fn access_error(failure: MinionError) -> Response {
    match failure {
        MinionError::Access(problem) => {
            error(StatusCode::CONFLICT, "minion_access_refused", problem)
        }
        failure => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "minion_access_not_saved",
            format!("The minion's accesses could not be saved: {failure}"),
        ),
    }
}

fn no_access() -> Response {
    error(
        StatusCode::NOT_FOUND,
        "minion_access_not_found",
        "The minion has no such access".to_owned(),
    )
}

async fn add_access(State(switch): State<Arc<Switch>>, Json(named): Json<Named>) -> Response {
    match switch.add_access(&named.name).await {
        Ok(access) => (StatusCode::CREATED, Json(access)).into_response(),
        Err(failure) => access_error(failure),
    }
}

async fn remove_access(State(switch): State<Arc<Switch>>, Path(id): Path<String>) -> Response {
    match switch.remove_access(&id).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => no_access(),
        Err(failure) => access_error(failure),
    }
}

async fn renew_access(State(switch): State<Arc<Switch>>, Path(id): Path<String>) -> Response {
    match switch.renew_access(&id).await {
        Ok(Some(access)) => Json(access).into_response(),
        Ok(None) => no_access(),
        Err(failure) => access_error(failure),
    }
}

async fn set_access_confirm(
    State(switch): State<Arc<Switch>>,
    Path(id): Path<String>,
    Json(set): Json<Confirm>,
) -> Response {
    match switch.set_access_confirm(&id, set.confirm).await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => no_access(),
        Err(failure) => access_error(failure),
    }
}

async fn set_confirm(State(switch): State<Arc<Switch>>, Json(set): Json<Confirm>) -> Response {
    match switch.set_confirm(set.confirm).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => access_error(failure),
    }
}

#[derive(Deserialize)]
struct TrustNew {
    trust_new: bool,
}

async fn set_trust_new(State(switch): State<Arc<Switch>>, Json(set): Json<TrustNew>) -> Response {
    match switch.set_trust_new(set.trust_new).await {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(failure) => access_error(failure),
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

async fn new_pairing(State(switch): State<Arc<Switch>>) -> Response {
    match switch.new_pairing().await {
        Ok(pairing) => (StatusCode::CREATED, Json(pairing)).into_response(),
        Err(failure) => access_error(failure),
    }
}

async fn cancel_pairing(State(switch): State<Arc<Switch>>) -> Response {
    match switch.cancel_pairing().await {
        Ok(true) => StatusCode::NO_CONTENT.into_response(),
        Ok(false) => error(
            StatusCode::NOT_FOUND,
            "minion_pairing_not_found",
            "No pairing code is waiting".to_owned(),
        ),
        Err(failure) => access_error(failure),
    }
}

async fn set_trusted(
    State(switch): State<Arc<Switch>>,
    Path(id): Path<u64>,
    Json(trust): Json<Trust>,
) -> Response {
    if switch
        .set_trusted(id, trust.trusted, trust.interface.by())
        .await
    {
        StatusCode::NO_CONTENT.into_response()
    } else {
        error(
            StatusCode::NOT_FOUND,
            "minion_client_not_found",
            "No client of Minion mode is connected with that number".to_owned(),
        )
    }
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
