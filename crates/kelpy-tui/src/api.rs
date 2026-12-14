//! The runtime's local API, as the terminal UI uses it, through the client the terminal commands use too.

use futures_util::Stream;
use kelpy_client::{Client, ClientError, Method};
use serde_json::json;

use crate::model::{
    Connections, Conversation, Minion, MinionPairing, ProviderInfo, Session, StartingModes,
};

/// A conversation as listed, with whether an action of it waits for approval.
#[derive(serde::Deserialize)]
struct Listed {
    #[serde(flatten)]
    session: Session,
    #[serde(default)]
    waiting: bool,
}

#[derive(serde::Deserialize)]
struct Suggestions {
    enabled: bool,
}

/// A client of one running Kelpy. Clones share its connections.
#[derive(Clone)]
pub struct Api(Client);

impl Api {
    pub fn new(url: String, token: String) -> Result<Self, ClientError> {
        Client::new(url, token).map(Self)
    }

    pub(crate) async fn provider(&self) -> Result<ProviderInfo, ClientError> {
        self.0.provider_info().await
    }

    /// The client itself, for the setup's requests.
    pub(crate) fn client(&self) -> &Client {
        &self.0
    }

    /// Whether the next message is suggested after each answer.
    pub(crate) async fn suggestions(&self) -> Result<bool, ClientError> {
        let setting: Suggestions = self.0.get("/api/suggestions").await?;
        Ok(setting.enabled)
    }

    pub(crate) async fn set_suggestions(&self, enabled: bool) -> Result<bool, ClientError> {
        let setting: Suggestions = self
            .0
            .send(
                Method::PUT,
                "/api/suggestions",
                &json!({ "enabled": enabled }),
            )
            .await?;
        Ok(setting.enabled)
    }

    /// The conversations, and those with an action waiting for approval.
    pub(crate) async fn sessions(&self) -> Result<(Vec<Session>, Vec<i64>), ClientError> {
        let listed: Vec<Listed> = self.0.get("/api/sessions").await?;
        let waiting = listed
            .iter()
            .filter(|listed| listed.waiting)
            .map(|listed| listed.session.id)
            .collect();
        Ok((
            listed.into_iter().map(|listed| listed.session).collect(),
            waiting,
        ))
    }

    pub(crate) async fn conversation(&self, id: i64) -> Result<Conversation, ClientError> {
        self.0.get(&format!("/api/sessions/{id}/messages")).await
    }

    /// Creates a conversation with these modes, for its first message.
    pub(crate) async fn create_session(
        &self,
        modes: &serde_json::Value,
    ) -> Result<Session, ClientError> {
        self.0.send(Method::POST, "/api/sessions", modes).await
    }

    /// Changes a conversation's title or modes: `{"access": "full"}`.
    pub(crate) async fn update_session(
        &self,
        id: i64,
        change: &serde_json::Value,
    ) -> Result<Session, ClientError> {
        self.0
            .send(Method::PATCH, &format!("/api/sessions/{id}"), change)
            .await
    }

    pub(crate) async fn decide(
        &self,
        session: i64,
        action: i64,
        approve: bool,
        always: bool,
    ) -> Result<(), ClientError> {
        let mut decision = json!({ "decision": if approve { "approve" } else { "deny" } });
        if always {
            // The action's kind of risk is approved for every later command of the conversation too.
            decision["always"] = json!(true);
        }
        let path = format!("/api/sessions/{session}/actions/{action}");
        self.0.act(Method::POST, &path, Some(&decision)).await
    }

    pub(crate) async fn connections(&self) -> Result<Connections, ClientError> {
        self.0.get("/api/connections").await
    }

    /// Allows or refuses a remote connection, from the terminal UI.
    pub(crate) async fn decide_connection(&self, id: u64, allow: bool) -> Result<(), ClientError> {
        let path = format!(
            "/api/connections/{id}/{}",
            if allow { "allow" } else { "deny" }
        );
        let body = json!({ "interface": "terminal" });
        self.0.act(Method::POST, &path, Some(&body)).await
    }

    /// Minion mode, if on.
    pub(crate) async fn minion(&self) -> Result<Option<Minion>, ClientError> {
        self.0.get("/api/minion").await
    }

    /// Turns Minion mode on or off: on, it is what it is now.
    pub(crate) async fn set_minion(&self, on: bool) -> Result<Option<Minion>, ClientError> {
        self.0
            .send(Method::POST, "/api/minion", &json!({ "on": on }))
            .await
    }

    /// A new token for the minion's access `id`, kept for the next starts too: its clients are dropped.
    pub(crate) async fn renew_minion_access(&self, id: &str) -> Result<(), ClientError> {
        let path = format!("/api/minion/accesses/{id}/token");
        self.0.act(Method::POST, &path, None::<&()>).await
    }

    /// Removes the minion's access `id`: its clients are dropped.
    pub(crate) async fn remove_minion_access(&self, id: &str) -> Result<(), ClientError> {
        let path = format!("/api/minion/accesses/{id}");
        self.0.act(Method::DELETE, &path, None::<&()>).await
    }

    /// Whether each new client of the minion's access `id` is asked about.
    pub(crate) async fn set_minion_access_confirm(
        &self,
        id: &str,
        confirm: bool,
    ) -> Result<(), ClientError> {
        let path = format!("/api/minion/accesses/{id}/confirm");
        let body = json!({ "confirm": confirm });
        self.0.act(Method::PUT, &path, Some(&body)).await
    }

    /// A new pairing code, in place of the one before: a client exchanges it once for a temporary access.
    pub(crate) async fn new_minion_pairing(&self) -> Result<MinionPairing, ClientError> {
        self.0
            .send(Method::POST, "/api/minion/pairing", &json!({}))
            .await
    }

    /// Voids the pairing code waiting.
    pub(crate) async fn cancel_minion_pairing(&self) -> Result<(), ClientError> {
        self.0
            .act(Method::DELETE, "/api/minion/pairing", None::<&()>)
            .await
    }

    /// Whether each new client of the minion is asked about, whatever its access.
    pub(crate) async fn set_minion_confirm(&self, confirm: bool) -> Result<(), ClientError> {
        let body = json!({ "confirm": confirm });
        self.0
            .act(Method::PUT, "/api/minion/confirm", Some(&body))
            .await
    }

    pub(crate) async fn set_minion_trust_new(&self, trust_new: bool) -> Result<(), ClientError> {
        let body = json!({ "trust_new": trust_new });
        self.0
            .act(Method::PUT, "/api/minion/trust-new", Some(&body))
            .await
    }

    /// What Minion mode's new clients' conversations start with, on or off.
    pub(crate) async fn minion_modes(&self) -> Result<StartingModes, ClientError> {
        self.0.get("/api/minion/modes").await
    }

    /// Changes what Minion mode's new clients' conversations start with: those made keep theirs.
    pub(crate) async fn set_minion_modes(
        &self,
        access: kelpy_core::agent::Access,
        approval: kelpy_core::agent::Approval,
    ) -> Result<StartingModes, ClientError> {
        self.0
            .send(
                Method::PUT,
                "/api/minion/modes",
                &json!({ "access": access, "approval": approval }),
            )
            .await
    }

    /// Drops the minion's client `id`, as listed among the open connections: it cannot connect again until Minion
    /// mode starts again or its access's token is renewed.
    pub(crate) async fn disconnect_client(&self, id: u64) -> Result<(), ClientError> {
        let path = format!("/api/minion/clients/{id}/disconnect");
        self.0.act(Method::POST, &path, None::<&()>).await
    }

    /// Gives the minion's client `id`, as listed among the open connections, Full trust or takes it back: while it
    /// has it, its calls run without asking, the floor included.
    pub(crate) async fn set_minion_client_trust(
        &self,
        id: u64,
        trusted: bool,
    ) -> Result<(), ClientError> {
        let path = format!("/api/minion/clients/{id}/trust");
        let body = json!({ "trusted": trusted, "interface": "terminal" });
        self.0.act(Method::PUT, &path, Some(&body)).await
    }

    pub(crate) async fn cancel(&self, session: i64) -> Result<(), ClientError> {
        let path = format!("/api/sessions/{session}/cancel");
        self.0.act(Method::POST, &path, None::<&()>).await
    }

    /// Sends a message: the answer follows as a stream of events.
    pub(crate) async fn send(
        &self,
        session: i64,
        content: &str,
    ) -> Result<impl Stream<Item = Result<String, ClientError>> + use<>, ClientError> {
        let path = format!("/api/sessions/{session}/messages");
        let body = json!({ "content": content });
        self.0.events(Method::POST, &path, Some(&body)).await
    }

    /// Follows the answer being written in `session`, from where it is.
    pub(crate) async fn follow(
        &self,
        session: i64,
    ) -> Result<impl Stream<Item = Result<String, ClientError>> + use<>, ClientError> {
        let path = format!("/api/sessions/{session}/answer");
        self.0.events(Method::GET, &path, None::<&()>).await
    }

    /// The runtime's event channel.
    pub(crate) async fn subscribe(
        &self,
    ) -> Result<impl Stream<Item = Result<String, ClientError>> + use<>, ClientError> {
        self.0.events(Method::GET, "/api/events", None::<&()>).await
    }
}
