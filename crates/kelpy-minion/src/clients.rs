//! The clients of a minion. Each one is told apart by its address, the program it says it is (the name and version
//! it gives over MCP, or else its `User-Agent`) and the access whose token it sent. Let in by its access, it is
//! asked about once on the minion's interfaces only when that access, or the minion, confirms each new client, and
//! then not from an address allowed when Kelpy started.
//! Allowed, it stays allowed until the minion stops or the administrator disconnects it; refused or disconnected, it
//! stays refused until the minion starts again or its access's token is renewed. Its calls show in a conversation of
//! its own, made at its first call, one call at a time.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kelpy_common::lock;
use kelpy_core::connections::{ConnectionKind, Connections, Open, Request};
use tokio::sync::watch;

use crate::handler::Pending;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

/// How long a request waits for the decision on its client before it is turned away: the question stays open, and
/// the client connects again once allowed. Shorter than clients' own connection timeouts.
pub const ADMIT_WAIT: Duration = Duration::from_secs(25);

/// The most characters of the program a client says it is.
const MAX_AGENT: usize = 60;

/// An allowed client.
pub struct Client {
    /// How it is named on the minion: the program and where it connects from.
    pub label: String,
    /// Its conversation once made; held while one of its calls runs, so that they run one at a time.
    pub conversation: Arc<tokio::sync::Mutex<Option<i64>>>,
    /// Its calls whose question about an approval went back to it, by number, until it answers.
    pub pending: Mutex<HashMap<u64, Pending>>,
    /// Cancelled when it is disconnected or its token renewed: each of its calls stops with it, running, waiting
    /// for approval or queued behind another (see [`Client::call_stop`]).
    revoked: CancellationToken,
    /// Its connection's number, as the interfaces list it.
    connection: u64,
    /// Listed as connected while held: given up when the administrator disconnects it, even while one of its
    /// requests still holds the client.
    open: Mutex<Option<Open>>,
    /// Full trust, in memory only: read as each of its calls is decided, gone with the client.
    pub trusted: Arc<AtomicBool>,
}

impl Client {
    /// What stops one of its calls: cancelled when the client gives the call up, and when the client is revoked.
    pub fn call_stop(&self) -> CancellationToken {
        self.revoked.child_token()
    }

    /// Its conversation, as the interfaces list it with its connection.
    pub fn attach(&self, session_id: i64) {
        if let Some(open) = lock(&self.open).as_ref() {
            open.set_session(session_id);
        }
    }
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct Key {
    pub address: IpAddr,
    pub agent: String,
    /// The id of the access it came in by.
    pub via: String,
}

/// How a client came in, as the interfaces show it.
pub struct Via {
    /// The id of the access.
    pub id: String,
    /// "the access Office PC".
    pub shown: String,
    /// Let in without asking: neither its access nor the minion confirms each new client.
    pub trusted: bool,
}

enum Entry {
    Waiting(watch::Receiver<()>),
    Allowed(Arc<Client>),
    Refused,
}

/// Why a client was turned away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// Refused on the minion, or nobody decided in time.
    Denied,
    /// Nobody decided yet: it may connect again.
    Waiting,
    /// The token it came with was renewed meanwhile.
    Renewed,
}

pub struct Clients {
    connections: Arc<Connections>,
    /// Where clients connect from without asking.
    allowed: Vec<Network>,
    entries: Mutex<Entries>,
    tasks: TaskTracker,
    stop: CancellationToken,
}

/// The clients known with the accesses' tokens as they are: a decision is kept only for the token it was asked with.
#[derive(Default)]
struct Entries {
    known: HashMap<Key, Entry>,
    /// Which token of each access the clients are for: one more at each renewal or removal.
    generations: HashMap<String, u64>,
    /// Ends the questions of an access still waiting when its token is renewed or it is removed.
    renewed: HashMap<String, CancellationToken>,
}

impl Entries {
    fn generation(&self, via: &str) -> u64 {
        self.generations.get(via).copied().unwrap_or(0)
    }
}

impl Clients {
    pub fn new(
        connections: Arc<Connections>,
        allowed: Vec<Network>,
        tasks: TaskTracker,
        stop: CancellationToken,
    ) -> Self {
        Self {
            connections,
            allowed,
            entries: Mutex::default(),
            tasks,
            stop,
        }
    }

    /// Which token of the access `via` the clients are known for: read together with the token (see
    /// [`Clients::admit`]).
    pub fn generation(&self, via: &str) -> u64 {
        lock(&self.entries).generation(via)
    }

    /// The client at `address` that says it is `agent` (as [`named`] or [`shown`] give it), come in `via` an access,
    /// once allowed: let in at once when `via` is trusted or its address allowed, otherwise asked
    /// about on the minion the first time, waiting up to [`ADMIT_WAIT`] for the decision. `generation` is
    /// [`Clients::generation`] as it was when the request's token was found right: with an access renewed or
    /// removed since, the request is refused.
    pub async fn admit(
        self: &Arc<Self>,
        address: IpAddr,
        agent: String,
        via: &Via,
        generation: u64,
    ) -> Result<Arc<Client>, Refused> {
        let key = Key {
            address,
            agent,
            via: via.id.clone(),
        };
        let mut decided = {
            let mut entries = lock(&self.entries);
            if entries.generation(&via.id) != generation {
                return Err(Refused::Renewed);
            }
            let renewed = entries.renewed.entry(via.id.clone()).or_default().clone();
            let entries = &mut entries.known;
            match entries.get(&key) {
                Some(Entry::Allowed(client)) => return Ok(Arc::clone(client)),
                Some(Entry::Refused) => return Err(Refused::Denied),
                Some(Entry::Waiting(decided)) => decided.clone(),
                None if via.trusted
                    || self.allowed.iter().any(|network| network.contains(address)) =>
                {
                    let how = if via.trusted {
                        via.shown.clone()
                    } else {
                        "--minion-allow".to_owned()
                    };
                    let open = self.connections.allow(request(&key, &via.shown), &how);
                    let client = client(&key, open);
                    entries.insert(key, Entry::Allowed(Arc::clone(&client)));
                    return Ok(client);
                }
                None => {
                    let (tell, decided) = watch::channel(());
                    entries.insert(key.clone(), Entry::Waiting(decided.clone()));
                    self.ask(key.clone(), via.shown.clone(), tell, generation, renewed);
                    decided
                }
            }
        };
        let _ = tokio::time::timeout(ADMIT_WAIT, decided.changed()).await;
        let entries = lock(&self.entries);
        if entries.generation(&via.id) != generation {
            return Err(Refused::Renewed);
        }
        match entries.known.get(&key) {
            Some(Entry::Allowed(client)) => Ok(Arc::clone(client)),
            Some(Entry::Refused) => Err(Refused::Denied),
            _ => Err(Refused::Waiting),
        }
    }

    /// Asks about `key` on the minion's interfaces, in a task of its own: the decision outlives the request, not
    /// the token it was asked with (`generation`, until `renewed`).
    fn ask(
        self: &Arc<Self>,
        key: Key,
        shown: String,
        tell: watch::Sender<()>,
        generation: u64,
        renewed: CancellationToken,
    ) {
        let clients = Arc::clone(self);
        self.tasks.spawn(async move {
            let decided = tokio::select! {
                () = clients.stop.cancelled() => None,
                () = renewed.cancelled() => return,
                decided = clients.connections.ask(request(&key, &shown)) => decided,
            };
            let entry = match decided {
                Some(open) => Entry::Allowed(client(&key, open)),
                None => Entry::Refused,
            };
            let mut entries = lock(&clients.entries);
            // Decided just as the token was renewed: the client is asked about again with the new one.
            if entries.generation(&key.via) == generation {
                entries.known.insert(key, entry);
                drop(entries);
                let _ = tell.send(());
            }
        });
    }

    /// Disconnects the allowed client whose connection is `connection`: no longer listed as connected, its calls
    /// stopped, and refused from now on, even from an address allowed without asking, until the minion starts again
    /// or the token is renewed. Returns its label, if it was connected.
    pub fn disconnect(&self, connection: u64) -> Option<String> {
        let mut entries = lock(&self.entries);
        let (key, client) = entries.known.iter().find_map(|(key, entry)| match entry {
            Entry::Allowed(client) if client.connection == connection => {
                Some((key.clone(), Arc::clone(client)))
            }
            _ => None,
        })?;
        entries.known.insert(key, Entry::Refused);
        drop(entries);
        client.trusted.store(false, Ordering::SeqCst);
        client.revoked.cancel();
        lock(&client.open).take();
        Some(client.label.clone())
    }

    /// Gives the allowed client whose connection is `connection` Full trust, or takes it back, from `by`, such as
    /// `in the Web UI`: its calls decided from now on, those queued included, follow it. Returns its label, if it is
    /// connected.
    pub fn set_trusted(&self, connection: u64, trusted: bool, by: &str) -> Option<String> {
        let entries = lock(&self.entries);
        let client = entries.known.values().find_map(|entry| match entry {
            Entry::Allowed(client) if client.connection == connection => Some(Arc::clone(client)),
            _ => None,
        })?;
        drop(entries);
        let open = lock(&client.open);
        // Disconnected meanwhile: nothing to trust.
        let open = open.as_ref()?;
        client.trusted.store(trusted, Ordering::SeqCst);
        open.set_trusted(trusted, by);
        Some(client.label.clone())
    }

    /// Forgets the clients come in by the access `via`, for its token renewed or the access removed: they are no
    /// longer listed as connected, their calls stop, their questions still waiting end, and a request that came with
    /// the old token is refused.
    pub fn clear(&self, via: &str) {
        let mut entries = lock(&self.entries);
        *entries.generations.entry(via.to_owned()).or_default() += 1;
        entries.known.retain(|key, entry| {
            if key.via != via {
                return true;
            }
            if let Entry::Allowed(client) = entry {
                client.trusted.store(false, Ordering::SeqCst);
                client.revoked.cancel();
                lock(&client.open).take();
            }
            false
        });
        if let Some(renewed) = entries.renewed.remove(via) {
            renewed.cancel();
        }
    }

    /// Forgets every client, for the minion stopping.
    pub fn clear_all(&self) {
        let mut entries = lock(&self.entries);
        for (key, entry) in entries.known.drain().collect::<Vec<_>>() {
            if let Entry::Allowed(client) = entry {
                client.trusted.store(false, Ordering::SeqCst);
                client.revoked.cancel();
            }
            *entries.generations.entry(key.via).or_default() += 1;
        }
        for (_, renewed) in entries.renewed.drain() {
            renewed.cancel();
        }
    }
}

/// What a client asks, as the minion's interfaces show it: come in by `shown`, an access.
fn request(key: &Key, shown: &str) -> Request {
    Request {
        kind: ConnectionKind::Minion,
        address: key.address.to_string(),
        user: key.agent.clone(),
        key: format!("MCP client with {shown}"),
        fingerprint: String::new(),
    }
}

/// The client `key`, allowed.
fn client(key: &Key, open: Open) -> Arc<Client> {
    Arc::new(Client {
        label: format!("{} at {}", key.agent, key.address),
        conversation: Arc::default(),
        pending: Mutex::default(),
        revoked: CancellationToken::new(),
        connection: open.id(),
        open: Mutex::new(Some(open)),
        trusted: Arc::default(),
    })
}

/// An address, or a network as `address/prefix`, whose clients connect without asking (`--minion-allow`): they
/// still send the token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Network {
    address: IpAddr,
    prefix: u8,
}

impl Network {
    pub fn contains(&self, address: IpAddr) -> bool {
        match (self.address, address.to_canonical()) {
            (IpAddr::V4(network), IpAddr::V4(address)) => {
                let mask = u32::MAX
                    .checked_shl(32 - u32::from(self.prefix))
                    .unwrap_or(0);
                u32::from(network) & mask == u32::from(address) & mask
            }
            (IpAddr::V6(network), IpAddr::V6(address)) => {
                let mask = u128::MAX
                    .checked_shl(128 - u32::from(self.prefix))
                    .unwrap_or(0);
                u128::from(network) & mask == u128::from(address) & mask
            }
            _ => false,
        }
    }
}

impl std::str::FromStr for Network {
    type Err = String;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (address, prefix) = text
            .trim()
            .split_once('/')
            .map_or((text.trim(), None), |(address, prefix)| {
                (address, Some(prefix))
            });
        let address = address
            .parse::<IpAddr>()
            .map_err(|_| {
                format!(
                    "{text} is not an address such as 192.0.2.7, nor a network such as 192.0.2.0/24"
                )
            })?
            .to_canonical();
        let most = if address.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            None => most,
            Some(prefix) => prefix
                .parse::<u8>()
                .ok()
                .filter(|&prefix| prefix <= most)
                .ok_or_else(|| format!("{text}: the network's prefix goes from 0 to {most}"))?,
        };
        Ok(Self { address, prefix })
    }
}

impl std::fmt::Display for Network {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let most = if self.address.is_ipv4() { 32 } else { 128 };
        if self.prefix == most {
            write!(formatter, "{}", self.address)
        } else {
            write!(formatter, "{}/{}", self.address, self.prefix)
        }
    }
}

/// The program a client says it is in its `User-Agent`, as it can be shown: its first word (such as
/// `claude-code/2.1.300`), control characters as `?`, cut.
pub fn shown(agent: &str) -> String {
    let first = agent.split_whitespace().next().unwrap_or_default();
    if first.is_empty() {
        "an MCP client".to_owned()
    } else {
        cleaned(first)
    }
}

/// The program a client says it is over MCP, as `name/version` (such as `mcp-inspector/2.17.0`), if `body` gives
/// it: in `initialize` up to protocol 2025-11-25, in each request's `_meta` from 2026-07-28. Node.js clients, among
/// others, send only `node` as their `User-Agent`.
pub fn named(body: &[u8]) -> Option<String> {
    let sent: serde_json::Value = serde_json::from_slice(body).ok()?;
    let messages = match sent {
        serde_json::Value::Array(messages) => messages,
        message => vec![message],
    };
    messages.iter().find_map(|message| {
        let params = message.get("params")?;
        let info = params.get("clientInfo").or_else(|| {
            params
                .get("_meta")?
                .get("io.modelcontextprotocol/clientInfo")
        })?;
        let name = info.get("name")?.as_str()?.trim();
        if name.is_empty() {
            return None;
        }
        Some(
            match info.get("version").and_then(|version| version.as_str()) {
                Some(version) if !version.trim().is_empty() => {
                    cleaned(&format!("{name}/{}", version.trim()))
                }
                _ => cleaned(name),
            },
        )
    })
}

/// `text` as it can be shown: control characters as `?`, cut.
fn cleaned(text: &str) -> String {
    let mut shown: String = text
        .chars()
        .take(MAX_AGENT)
        .map(|char| if char.is_control() { '?' } else { char })
        .collect();
    if text.chars().nth(MAX_AGENT).is_some() {
        shown.push('…');
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_allowed_network_holds_its_addresses_only() {
        let network: Network = "192.0.2.0/24".parse().unwrap();
        assert!(network.contains("192.0.2.200".parse().unwrap()));
        assert!(network.contains("::ffff:192.0.2.1".parse().unwrap()));
        assert!(!network.contains("192.0.3.1".parse().unwrap()));
        assert!(!network.contains("2001:db8::1".parse().unwrap()));
        let one: Network = "10.0.0.5".parse().unwrap();
        assert!(
            one.contains("10.0.0.5".parse().unwrap()) && !one.contains("10.0.0.6".parse().unwrap())
        );
        let all: Network = "0.0.0.0/0".parse().unwrap();
        assert!(all.contains("203.0.113.9".parse().unwrap()));
        let six: Network = "2001:db8::/32".parse().unwrap();
        assert!(six.contains("2001:db8:1::5".parse().unwrap()));
        assert_eq!(network.to_string(), "192.0.2.0/24");
        assert_eq!(one.to_string(), "10.0.0.5");
        assert!("192.0.2.0/33".parse::<Network>().is_err());
        assert!("server.example".parse::<Network>().is_err());
    }

    #[test]
    fn a_client_is_named_by_the_first_word_of_its_agent() {
        assert_eq!(
            shown("claude-code/2.1.300 (external, cli)"),
            "claude-code/2.1.300"
        );
        assert_eq!(shown(""), "an MCP client");
        assert_eq!(shown("a\u{1b}b"), "a?b");
        assert_eq!(shown(&"x".repeat(100)).chars().count(), MAX_AGENT + 1);
    }

    #[test]
    fn a_client_is_named_by_what_it_says_over_mcp() {
        let initialize = br#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-11-25",
            "capabilities":{},"clientInfo":{"name":"mcp-inspector","version":"2.17.0"}}}"#;
        assert_eq!(named(initialize).as_deref(), Some("mcp-inspector/2.17.0"));
        let modern = br#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{"_meta":{
            "io.modelcontextprotocol/clientInfo":{"name":"Claude Code","version":" "}}}}"#;
        assert_eq!(named(modern).as_deref(), Some("Claude Code"));
        let batch = br#"[{"jsonrpc":"2.0","method":"notifications/initialized"},
            {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"a\u001bb","version":"1"}}}]"#;
        assert_eq!(named(batch).as_deref(), Some("a?b/1"));
        assert_eq!(
            named(br#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#),
            None
        );
        assert_eq!(named(br#"{"params":{"clientInfo":{"name":" "}}}"#), None);
        assert_eq!(named(b""), None);
    }
}
