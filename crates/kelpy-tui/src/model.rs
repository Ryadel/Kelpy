//! What the terminal UI reads from the runtime's API. Conversations, messages and actions are the runtime's own
//! types, as it sends them, so that nothing it sends is lost on the way: a conversation's revision, every detail of
//! an action to approve. The envelopes of the streams are the terminal UI's, as it follows only some events.

pub use kelpy_client::setup::ProviderInfo;
pub use kelpy_core::agent::QueuedMessage;
pub use kelpy_core::storage::{
    Action, ActionState, Always, AlwaysApproved, Message, Role, Session, Status,
};
use serde::Deserialize;

/// A conversation's messages, whether an answer is being written, the messages waiting for it, and what the latest
/// answer took of the model's context window.
#[derive(Debug, Clone, Deserialize)]
pub struct Conversation {
    pub messages: Vec<Message>,
    pub running: bool,
    #[serde(default)]
    pub queued: Vec<QueuedMessage>,
    #[serde(default)]
    pub context: Option<ContextUse>,
}

/// How much of the model's context window an answer's request took, in tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct ContextUse {
    pub used: u64,
    pub window: u64,
}

/// What an answer's stream carries; a message sent while an answer is written gets only `Queued`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatEvent {
    Queued {
        message: QueuedMessage,
    },
    User {
        message: Message,
    },
    Started {
        message: Message,
    },
    Delta {
        text: String,
    },
    Action {
        action: Box<Action>,
    },
    Done {
        message: Message,
        error: Option<String>,
        #[serde(default)]
        context: Option<ContextUse>,
    },
}

/// What the runtime's event channel carries, as far as the terminal UI follows it.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RuntimeEvent {
    SessionCreated {
        session: Session,
    },
    SessionChanged {
        session: Session,
    },
    SessionDeleted {
        id: i64,
    },
    AnswerStarted {
        session_id: i64,
    },
    AnswerEnded {
        session_id: i64,
        #[serde(default)]
        context: Option<ContextUse>,
    },
    /// The messages waiting for the answer in a conversation: those waiting now, and those back to the administrator.
    QueueChanged {
        session_id: i64,
        queued: Vec<QueuedMessage>,
        returned: Vec<QueuedMessage>,
    },
    /// The administrator's likely next message, written after the answer `after`.
    Suggestion {
        session_id: i64,
        after: i64,
        text: String,
    },
    SuggestionsChanged {
        enabled: bool,
    },
    ProviderChanged,
    ConnectionsChanged,
    /// Minion mode was turned on or off, or closed by itself.
    MinionChanged,
    /// The conversations with an action waiting for approval, now.
    ApprovalsWaiting {
        sessions: Vec<i64>,
    },
    Resync,
    Stopping,
    /// Changes the terminal UI does not show, such as the secrets or the administrator's own operations.
    #[serde(other)]
    Other,
}

/// A remote connection waiting for the administrator's decision.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Connection {
    pub id: u64,
    /// `ssh`, or `minion` for a client of Minion mode.
    #[serde(default)]
    pub kind: String,
    pub address: String,
    pub user: String,
    pub key: String,
    /// A minion's client: its conversation, once made at its first call.
    #[serde(default)]
    pub session_id: Option<i64>,
    /// A minion's client with Full trust: its calls run without asking, the floor included, until it disconnects.
    #[serde(default)]
    pub trusted: bool,
    /// A minion's client: the programs it said it is, by name, in the order seen; more than one means several share
    /// its access from its address.
    #[serde(default)]
    pub programs: Vec<String>,
    /// A minion's client that called by hand at least once, with curl or a script rather than its MCP client.
    #[serde(default)]
    pub by_hand: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Connections {
    pub waiting: Vec<Connection>,
    /// Those allowed and still open: Minion mode's console lists its clients.
    #[serde(default)]
    pub open: Vec<Connection>,
}

/// What a minion's new clients' conversations start with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct StartingModes {
    pub access: kelpy_core::agent::Access,
    pub approval: kelpy_core::agent::Approval,
}

/// Minion mode, while on: where clients connect, with what, and how they trust the certificate.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Minion {
    pub port: u16,
    /// On this computer only, over plain HTTP (`--minion-local`): no certificate.
    #[serde(default)]
    pub local: bool,
    /// The accesses: a client that sends one's token is let in, or asked about when its access, or the minion,
    /// confirms each new client.
    #[serde(default)]
    pub accesses: Vec<MinionAccess>,
    /// Each new client is asked about, whatever its access.
    #[serde(default)]
    pub confirm: bool,
    /// Each new client gets Full trust as it comes in.
    #[serde(default)]
    pub trust_new: bool,
    pub fingerprint: String,
    /// The minion's CA, as PEM; none with a certificate of the owner's.
    #[serde(default)]
    pub ca_pem: Option<String>,
    pub urls: Vec<String>,
    /// The address given to clients: the one chosen, or the first known; empty from a runtime that did not say.
    #[serde(default)]
    pub address: String,
    /// When it was turned on, Unix time in seconds.
    #[serde(default)]
    pub since: i64,
    /// Closes after this many seconds without calls, if it does.
    #[serde(default)]
    pub idle_close: Option<u64>,
    /// Where clients connect from without asking.
    #[serde(default)]
    pub allowed: Vec<String>,
    /// What a new client's conversation starts with.
    #[serde(default)]
    pub access: kelpy_core::agent::Access,
    #[serde(default)]
    pub approval: kelpy_core::agent::Approval,
    /// The pairing code waiting to be exchanged, if any.
    #[serde(default)]
    pub pairing: Option<MinionPairing>,
}

/// A pairing code: a client exchanges it once at the minion for a temporary access.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MinionPairing {
    /// As `ABCD-EFGH`.
    pub code: String,
    /// Unix time, in seconds.
    pub expires_at: i64,
}

impl Minion {
    /// The address given to clients: the one the runtime says, else the first known.
    pub fn client_address(&self) -> Option<&str> {
        Some(self.address.as_str())
            .filter(|address| !address.is_empty())
            .or_else(|| self.urls.first().map(String::as_str))
    }
}

/// An access to a minion: a name, and the token its clients send.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct MinionAccess {
    pub id: String,
    pub name: String,
    pub token: String,
    /// Unix time, in seconds.
    #[serde(default)]
    pub created_at: i64,
    /// Each new client that comes with its token is asked about.
    #[serde(default)]
    pub confirm: bool,
    /// Given for a pairing code: gone when Minion mode stops.
    #[serde(default)]
    pub temporary: bool,
}

/// The provider as the terminal UI shows it: its name and model, and what keeps it from answering, if anything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderState {
    /// `Groq (llama-3.3-70b)`; empty until read.
    pub label: String,
    pub problem: Option<String>,
    /// Whether a provider is chosen at all.
    pub configured: bool,
}

impl ProviderState {
    /// What to say instead of sending a message, when Kelpy would refuse it.
    pub fn refusal(&self) -> Option<String> {
        let problem = self.problem.as_deref()?;
        Some(if self.configured {
            format!("{}: {problem}.", self.label)
        } else {
            format!(
                "No AI provider configured yet: {}.",
                problem.replace('`', "'")
            )
        })
    }
}

/// The provider as the terminal UI shows it, from what the runtime says of it.
pub fn provider_state(info: &ProviderInfo) -> ProviderState {
    let Some(configured) = &info.configured else {
        return ProviderState {
            label: "No AI provider".into(),
            problem: Some("press Ctrl+P to set one up".into()),
            configured: false,
        };
    };
    let service = info
        .configured_service()
        .map_or(configured.kind.as_str(), |service| service.name.as_str());
    let problem = match info.needs.as_deref() {
        Some("sign_in") => Some("not signed in: Ctrl+P signs in"),
        Some("key") => Some("no API key: Ctrl+P enters it"),
        _ => None,
    };
    ProviderState {
        label: format!("{service} ({})", configured.model),
        problem: problem.map(str::to_owned),
        configured: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_events_and_fields_are_ignored() {
        let event: RuntimeEvent = serde_json::from_str(r#"{"type":"secrets_changed"}"#).unwrap();
        assert!(matches!(event, RuntimeEvent::Other));
        let event: RuntimeEvent = serde_json::from_str(
            r#"{"type":"answer_started","session_id":4,"user":{},"answer":{}}"#,
        )
        .unwrap();
        assert!(matches!(
            event,
            RuntimeEvent::AnswerStarted { session_id: 4 }
        ));
    }

    #[test]
    fn a_pairing_code_temporary_accesses_and_full_trust_are_read() {
        let minion: Minion = serde_json::from_str(
            r#"{"port":7439,"fingerprint":"AB","urls":[],"pairing":{"code":"ABCD-EFGH","expires_at":60},
                "accesses":[{"id":"p1","name":"Paired client","token":"t","temporary":true},
                            {"id":"a1","name":"Default","token":"u"}]}"#,
        )
        .unwrap();
        assert_eq!(
            minion.pairing,
            Some(MinionPairing {
                code: "ABCD-EFGH".into(),
                expires_at: 60,
            })
        );
        assert!(minion.accesses[0].temporary && !minion.accesses[1].temporary);
        let connections: Connections = serde_json::from_str(
            r#"{"waiting":[],"open":[{"id":1,"kind":"minion","address":"a","user":"u","key":"","trusted":true},
                                     {"id":2,"kind":"minion","address":"a","user":"u","key":""}]}"#,
        )
        .unwrap();
        assert!(connections.open[0].trusted && !connections.open[1].trusted);
    }

    #[test]
    fn a_message_kelpy_would_refuse_is_held_back_with_what_is_missing() {
        let ready = ProviderState {
            label: "Groq (llama)".into(),
            problem: None,
            configured: true,
        };
        assert_eq!(ready.refusal(), None);
        let keyless = ProviderState {
            problem: Some("no API key: Ctrl+P enters it".into()),
            ..ready
        };
        assert_eq!(
            keyless.refusal().as_deref(),
            Some("Groq (llama): no API key: Ctrl+P enters it.")
        );
    }

    #[test]
    fn the_provider_is_named_with_its_state() {
        let info: ProviderInfo = serde_json::from_str(
            r#"{"configured":{"kind":"openai_compatible","service":"groq","model":"llama"},"needs":"key",
                "services":[{"id":"groq","name":"Groq","way":"free","kind":"openai_compatible","base_url":null,
                "description":"","key_page":null,"steps":[],"models":[]}]}"#,
        )
        .unwrap();
        assert_eq!(
            provider_state(&info),
            ProviderState {
                label: "Groq (llama)".into(),
                problem: Some("no API key: Ctrl+P enters it".into()),
                configured: true,
            }
        );
        let none: ProviderInfo =
            serde_json::from_str(r#"{"configured":null,"needs":null}"#).unwrap();
        assert_eq!(
            provider_state(&none).refusal().as_deref(),
            Some("No AI provider configured yet: press Ctrl+P to set one up.")
        );
    }
}
