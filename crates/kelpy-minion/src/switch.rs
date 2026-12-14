//! Turning Minion mode on and off while Kelpy runs: from `--minion` at the start, or from the interfaces. At most one
//! minion at a time; the interfaces are told each change, including a minion that closed by itself.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kelpy_common::{lock, unix_now};
use kelpy_core::agent::{Access, Agent, Approval, Modes};
use kelpy_core::events::Event;
use kelpy_core::private_file;
use serde::{Deserialize, Serialize};

use crate::accesses::{Grant, Pairing};
use crate::{Busy, Minion, MinionError, MinionOptions, Network};

/// Where the settings chosen in an interface are kept, for the next start.
const SETTINGS_FILE: &str = "minion-settings.json";

/// Turned on from an interface, Minion mode closes after this long without calls, unless chosen otherwise.
pub const IDLE_CLOSE: u64 = 60 * 60;

/// How a minion starts: from the command line, or as last chosen in an interface.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The port; 0 lets the system choose.
    pub port: u16,
    /// On this computer only, over plain HTTP (see [`MinionOptions::local`]).
    pub local: bool,
    /// The owner's certificate chain and key (PEM files), in place of the minion's own CA.
    pub certificate: Option<(PathBuf, PathBuf)>,
    /// Names or addresses clients reach this computer by that it cannot see itself, such as a public address.
    pub names: Vec<String>,
    /// Addresses or networks whose clients are let in without asking, even when their access, or the minion,
    /// confirms each new client.
    pub allowed: Vec<String>,
    /// Turned on from an interface, closes after this many seconds without calls; never if none.
    pub idle_close: Option<u64>,
    /// Asks about each new client, whatever its access.
    pub confirm: bool,
    /// Gives each new client Full trust as it comes in: its calls run without asking, the floor included.
    pub trust_new: bool,
    /// The address clients use, as given to them, such as `http://localhost:5539/mcp` through an SSH tunnel; the
    /// first one known if none.
    pub address: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            port: crate::DEFAULT_PORT,
            local: false,
            certificate: None,
            names: Vec::new(),
            allowed: Vec::new(),
            idle_close: Some(IDLE_CLOSE),
            confirm: false,
            trust_new: false,
            address: None,
        }
    }
}

impl Settings {
    /// The settings as given, checked and tidied: names and networks trimmed, the networks readable, nothing that
    /// does not go with a local minion.
    pub fn checked(mut self) -> Result<Self, String> {
        let tidy = |list: &mut Vec<String>| {
            for item in list.iter_mut() {
                *item = item.trim().to_owned();
            }
            list.retain(|item| !item.is_empty());
        };
        tidy(&mut self.names);
        tidy(&mut self.allowed);
        self.networks()?;
        if let Some((cert, key)) = &self.certificate
            && (cert.as_os_str().is_empty() || key.as_os_str().is_empty())
        {
            return Err("Your certificate needs both its file and its key's".to_owned());
        }
        if self.local && (self.certificate.is_some() || !self.names.is_empty()) {
            return Err(
                "On this computer only, the minion has no certificate: no certificate of yours, no other address"
                    .to_owned(),
            );
        }
        self.address = self
            .address
            .map(|address| address.trim().to_owned())
            .filter(|address| !address.is_empty());
        if let Some(address) = &self.address {
            check_address(address)?;
        }
        Ok(self)
    }

    pub fn networks(&self) -> Result<Vec<Network>, String> {
        self.allowed.iter().map(|network| network.parse()).collect()
    }

    /// The settings last chosen in an interface, kept in `data_dir`.
    pub fn kept(data_dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(data_dir.join(SETTINGS_FILE)).ok()?;
        serde_json::from_str::<Self>(&text).ok()?.checked().ok()
    }

    fn keep(&self, data_dir: &Path) -> Result<(), MinionError> {
        std::fs::create_dir_all(data_dir)?;
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        private_file::write(&data_dir.join(SETTINGS_FILE), text.as_bytes())?;
        Ok(())
    }
}

/// Whether `address` can be given to clients as the one they use: `https://` and a computer, or `http://` to this
/// computer only (`localhost`, `127.0.0.1`, `[::1]`), as through an SSH tunnel; never a token sent in the clear
/// over the network (RFC 6750, section 5.3).
fn check_address(address: &str) -> Result<(), String> {
    let wrong = || {
        format!(
            "The address clients use, {address}, is not one: https:// and the computer's name or address, such as \
             https://server.example:7439/mcp (or http://localhost:<port>/mcp through an SSH tunnel)"
        )
    };
    let (scheme, rest) = address.split_once("://").ok_or_else(wrong)?;
    let scheme = scheme.to_ascii_lowercase();
    if !(scheme == "https" || scheme == "http") || address.chars().any(char::is_whitespace) {
        return Err(wrong());
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(format!(
            "The address clients use, {address}, holds a name or password: give it without"
        ));
    }
    let host = match authority.strip_prefix('[') {
        Some(bracketed) => bracketed
            .split_once(']')
            .map(|(host, _)| host)
            .ok_or_else(wrong)?,
        None => authority.split(':').next().unwrap_or_default(),
    };
    if host.is_empty() {
        return Err(wrong());
    }
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if scheme == "http" && !loopback {
        return Err(format!(
            "The address clients use, {address}, is plain HTTP to another computer: its token would cross the network \
             in the clear. Use https://, or http://localhost:<port>/mcp through an SSH tunnel"
        ));
    }
    Ok(())
}

/// What a minion's start needs.
pub struct SwitchOptions {
    pub settings: Settings,
    pub data_dir: PathBuf,
    /// What a new client's conversation starts with (see [`MinionOptions::modes`]).
    pub modes: Modes,
    pub agent: Arc<Agent>,
    pub busy: Busy,
}

/// Minion mode, as the interfaces show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MinionView {
    pub port: u16,
    /// On this computer only, over plain HTTP, for clients through an SSH tunnel: no certificate.
    pub local: bool,
    /// The accesses: a client that sends one's token as `Authorization: Bearer <token>` is let in, or asked about
    /// when its access, or the minion, confirms each new client.
    pub accesses: Vec<AccessView>,
    /// Each new client is asked about, whatever its access.
    pub confirm: bool,
    /// Each new client gets Full trust as it comes in.
    pub trust_new: bool,
    /// The pairing code waiting to be exchanged for a temporary access, if any.
    pub pairing: Option<PairingView>,
    /// The fingerprint of the minion's CA, or of the owner's certificate; empty when local.
    pub fingerprint: String,
    /// The minion's CA, as PEM, for clients to trust; none with the owner's certificate.
    pub ca_pem: Option<String>,
    /// The addresses to connect to, one for each name or address known.
    pub urls: Vec<String>,
    /// The address given to clients: the one chosen, or the first known.
    pub address: String,
    /// Unix time, in seconds.
    pub since: i64,
    /// Closes after this many seconds without calls, if it does.
    pub idle_close: Option<u64>,
    /// Where clients are let in from without asking, even when confirmed, as addresses or networks.
    pub allowed: Vec<String>,
    /// What a new client's conversation starts with.
    pub access: Access,
    pub approval: Approval,
}

/// An access, as the interfaces show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AccessView {
    pub id: String,
    pub name: String,
    pub token: String,
    /// Unix time, in seconds.
    pub created_at: i64,
    /// Each new client that comes with its token is asked about.
    pub confirm: bool,
    /// Given for a pairing code: gone when Minion mode stops.
    pub temporary: bool,
}

/// A pairing code, as the interfaces show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairingView {
    /// As typed, such as `ABCD-EFGH`.
    pub code: String,
    /// Unix time, in seconds, after which it is no longer exchanged.
    pub expires_at: i64,
}

impl From<Pairing> for PairingView {
    fn from(pairing: Pairing) -> Self {
        Self {
            code: pairing.code,
            expires_at: pairing.expires_at,
        }
    }
}

impl From<Grant> for AccessView {
    fn from(grant: Grant) -> Self {
        Self {
            id: grant.id,
            name: grant.name,
            token: grant.token,
            created_at: grant.created_at,
            confirm: grant.confirm,
            temporary: grant.temporary,
        }
    }
}

pub struct Switch {
    data_dir: PathBuf,
    agent: Arc<Agent>,
    busy: Busy,
    /// The minion serving, if any. A tokio mutex: starting one awaits.
    current: tokio::sync::Mutex<Option<Arc<Minion>>>,
    /// The same, read without waiting, with what the interfaces show of it that does not change.
    shown: Mutex<Option<(Arc<Minion>, MinionView)>>,
    /// How the next start goes, and what new clients start with: from the options, then as the administrator
    /// changes them.
    settings: Mutex<Settings>,
    modes: Mutex<Modes>,
}

impl Switch {
    pub fn new(options: SwitchOptions) -> Arc<Self> {
        Arc::new(Self {
            data_dir: options.data_dir,
            agent: options.agent,
            busy: options.busy,
            current: tokio::sync::Mutex::new(None),
            shown: Mutex::new(None),
            settings: Mutex::new(options.settings),
            modes: Mutex::new(options.modes),
        })
    }

    /// Minion mode now, if on.
    pub fn view(&self) -> Option<MinionView> {
        let shown = lock(&self.shown);
        let (minion, view) = shown.as_ref()?;
        let mut view = view.clone();
        view.accesses = minion
            .accesses()
            .into_iter()
            .map(AccessView::from)
            .collect();
        view.confirm = minion.confirm();
        view.trust_new = minion.trust_new();
        view.pairing = minion.pairing().map(PairingView::from);
        Some(view)
    }

    /// How the next start goes.
    pub fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }

    /// What new clients' conversations start with, on or off.
    pub fn modes(&self) -> Modes {
        *lock(&self.modes)
    }

    /// Changes what new clients' conversations start with, now if on and at the next start: those made keep
    /// theirs. Only the System access and the Approval mode count.
    pub async fn set_modes(&self, access: Access, approval: Approval) {
        let current = self.current.lock().await;
        let modes = Modes {
            access,
            approval,
            ..Modes::default()
        };
        *lock(&self.modes) = modes;
        if let Some(minion) = current.as_ref() {
            minion.set_modes(modes);
        }
        if let Some((_, view)) = lock(&self.shown).as_mut() {
            view.access = access;
            view.approval = approval;
        }
        drop(current);
        self.changed();
    }

    /// Turns Minion mode on with `settings`, kept for the next start too, as chosen in an interface: kept only when
    /// the minion starts with them, so that a start that fails, such as with a certificate's wrong path, leaves those
    /// before as they were. On already, it stays as it is.
    pub async fn enable_with(
        self: &Arc<Self>,
        settings: Settings,
    ) -> Result<MinionView, MinionError> {
        let settings = settings.checked().map_err(MinionError::Access)?;
        let mut current = self.current.lock().await;
        if current.is_some()
            && let Some(view) = self.view()
        {
            return Ok(view);
        }
        let idle = settings.idle_close.map(Duration::from_secs);
        let (minion, view) = self.start(&settings, idle).await?;
        if let Err(error) = settings.keep(&self.data_dir) {
            minion.stop(Duration::from_secs(5)).await;
            return Err(error);
        }
        *lock(&self.settings) = settings;
        self.serve(&mut current, minion, view);
        drop(current);
        self.changed();
        Ok(self.view().expect("just turned on"))
    }

    /// Turns Minion mode on, closing after `idle` without calls if given. On already, it stays as it is.
    pub async fn enable(
        self: &Arc<Self>,
        idle: Option<Duration>,
    ) -> Result<MinionView, MinionError> {
        let mut current = self.current.lock().await;
        if current.is_some()
            && let Some(view) = self.view()
        {
            return Ok(view);
        }
        let (minion, view) = self.start(&self.settings(), idle).await?;
        self.serve(&mut current, minion, view);
        drop(current);
        self.changed();
        Ok(self.view().expect("just turned on"))
    }

    /// A minion started with `settings`, and what the interfaces show of it; not serving through the switch yet.
    async fn start(
        &self,
        settings: &Settings,
        idle: Option<Duration>,
    ) -> Result<(Arc<Minion>, MinionView), MinionError> {
        let allowed = settings.networks().map_err(MinionError::Access)?;
        let minion = Arc::new(
            crate::start(MinionOptions {
                port: settings.port,
                allowed: allowed.clone(),
                data_dir: self.data_dir.clone(),
                certificate: settings.certificate.clone(),
                names: settings.names.clone(),
                local: settings.local,
                modes: self.modes(),
                agent: Arc::clone(&self.agent),
                connections: Arc::clone(self.agent.connections()),
                idle,
                busy: Arc::clone(&self.busy),
                hold: crate::HOLD,
                confirm: settings.confirm,
                trust_new: settings.trust_new,
            })
            .await?,
        );
        let urls: Vec<String> = minion.names.iter().map(|name| minion.url(name)).collect();
        let view = MinionView {
            port: minion.port,
            local: minion.local,
            accesses: Vec::new(),
            confirm: settings.confirm,
            trust_new: settings.trust_new,
            pairing: None,
            fingerprint: minion.fingerprint.clone(),
            ca_pem: minion.ca_pem.clone(),
            address: settings
                .address
                .clone()
                .or_else(|| urls.first().cloned())
                .unwrap_or_default(),
            urls,
            since: unix_now(),
            idle_close: idle.map(|idle| idle.as_secs()),
            allowed: allowed.iter().map(ToString::to_string).collect(),
            access: self.modes().access,
            approval: self.modes().approval,
        };
        Ok((minion, view))
    }

    /// `minion` serving through the switch; when it closes by itself, after a while without calls, off, and the
    /// interfaces told.
    fn serve(
        self: &Arc<Self>,
        current: &mut Option<Arc<Minion>>,
        minion: Arc<Minion>,
        view: MinionView,
    ) {
        *lock(&self.shown) = Some((Arc::clone(&minion), view));
        *current = Some(Arc::clone(&minion));
        let switch = Arc::clone(self);
        let stopped = minion.stopped();
        tokio::spawn(async move {
            stopped.cancelled().await;
            let mut current = switch.current.lock().await;
            if current
                .as_ref()
                .is_some_and(|serving| Arc::ptr_eq(serving, &minion))
            {
                *current = None;
                *lock(&switch.shown) = None;
                drop(current);
                minion.stop(Duration::from_secs(5)).await;
                switch.changed();
            }
        });
    }

    /// The minion serving, or why there is none.
    async fn serving(&self) -> Result<Arc<Minion>, MinionError> {
        self.current
            .lock()
            .await
            .clone()
            .ok_or_else(|| MinionError::Access("Minion mode is off".to_owned()))
    }

    /// A new access named `name`, kept for the next starts too.
    pub async fn add_access(&self, name: &str) -> Result<AccessView, MinionError> {
        let grant = self.serving().await?.add_access(name)?;
        self.changed();
        Ok(grant.into())
    }

    /// Removes the access `id`: its clients are dropped. Tells whether it was there.
    pub async fn remove_access(&self, id: &str) -> Result<bool, MinionError> {
        let removed = self.serving().await?.remove_access(id)?;
        if removed {
            self.changed();
        }
        Ok(removed)
    }

    /// Gives the access `id` a new token: its clients are dropped, and need the new one.
    pub async fn renew_access(&self, id: &str) -> Result<Option<AccessView>, MinionError> {
        let renewed = self.serving().await?.renew_access(id)?;
        if renewed.is_some() {
            self.changed();
        }
        Ok(renewed.map(AccessView::from))
    }

    /// Asks about each new client of the access `id`, or not, from now on. Tells whether the access is there.
    pub async fn set_access_confirm(&self, id: &str, confirm: bool) -> Result<bool, MinionError> {
        let found = self.serving().await?.set_access_confirm(id, confirm)?;
        if found {
            self.changed();
        }
        Ok(found)
    }

    /// A new pairing code, in place of the one before, to exchange once for a temporary access.
    pub async fn new_pairing(&self) -> Result<PairingView, MinionError> {
        let pairing = self.serving().await?.new_pairing();
        self.changed();
        Ok(pairing.into())
    }

    /// Voids the pairing code waiting. Tells whether there was one.
    pub async fn cancel_pairing(&self) -> Result<bool, MinionError> {
        let cancelled = self.serving().await?.cancel_pairing();
        if cancelled {
            self.changed();
        }
        Ok(cancelled)
    }

    /// Gives the client of the connection `connection` Full trust, or takes it back, from `by` (see
    /// [`Minion::set_trusted`]). Tells whether it is connected.
    pub async fn set_trusted(&self, connection: u64, trusted: bool, by: &str) -> bool {
        let current = self.current.lock().await;
        current
            .as_ref()
            .is_some_and(|minion| minion.set_trusted(connection, trusted, by).is_some())
    }

    /// Asks about each new client, whatever its access, or not: now if on, and at the next start.
    pub async fn set_confirm(&self, confirm: bool) -> Result<(), MinionError> {
        let current = self.current.lock().await;
        let mut settings = self.settings();
        settings.confirm = confirm;
        settings.keep(&self.data_dir)?;
        *lock(&self.settings) = settings;
        if let Some(minion) = current.as_ref() {
            minion.set_confirm(confirm);
        }
        drop(current);
        self.changed();
        Ok(())
    }

    /// Gives each new client Full trust as it comes in, or not: now if on, and at the next start. The clients
    /// connected keep theirs.
    pub async fn set_trust_new(&self, trust_new: bool) -> Result<(), MinionError> {
        let current = self.current.lock().await;
        let mut settings = self.settings();
        settings.trust_new = trust_new;
        settings.keep(&self.data_dir)?;
        *lock(&self.settings) = settings;
        if let Some(minion) = current.as_ref() {
            minion.set_trust_new(trust_new);
            self.agent.connections().note(if trust_new {
                "Minion mode: each new client gets Full trust from now on"
            } else {
                "Minion mode: new clients no longer get Full trust"
            });
        }
        drop(current);
        self.changed();
        Ok(())
    }

    /// Disconnects the client of the connection `connection`, as the interfaces list it: it is refused until
    /// Minion mode starts again or its access's token is renewed, and its calls stop, as when the client gives them
    /// up: the one under way and those queued behind it. Tells whether it was connected.
    pub async fn disconnect(&self, connection: u64) -> bool {
        let current = self.current.lock().await;
        current
            .as_ref()
            .is_some_and(|minion| minion.disconnect(connection).is_some())
    }

    /// Turns Minion mode off: the port closes and every client is dropped, within `grace`.
    pub async fn disable(&self, grace: Duration) {
        let minion = self.current.lock().await.take();
        *lock(&self.shown) = None;
        if let Some(minion) = minion {
            minion.stop(grace).await;
            self.changed();
        }
    }

    fn changed(&self) {
        self.agent.events().publish(Event::MinionChanged);
    }
}

/// The settings from the command line, or else as last chosen in an interface: `given` when it differs from the
/// defaults, which is what the command line gives without minion options.
pub fn settings_for(given: Settings, data_dir: &Path) -> Settings {
    let defaults = Settings {
        idle_close: given.idle_close,
        ..Settings::default()
    };
    if given != defaults {
        return given;
    }
    Settings::kept(data_dir).unwrap_or(given)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_settings_chosen_last_count_unless_the_command_line_gives_its_own() {
        let dir = tempfile::tempdir().unwrap();
        let chosen = Settings {
            port: 7440,
            local: true,
            allowed: vec![" 127.0.0.1 ".to_owned(), String::new()],
            idle_close: None,
            address: Some(" http://localhost:5539/mcp ".to_owned()),
            ..Settings::default()
        }
        .checked()
        .unwrap();
        assert_eq!(chosen.allowed, ["127.0.0.1"]);
        assert_eq!(chosen.address.as_deref(), Some("http://localhost:5539/mcp"));
        chosen.keep(dir.path()).unwrap();
        // Without minion options on the command line: as chosen last.
        assert_eq!(settings_for(Settings::default(), dir.path()), chosen);
        // With some: as given.
        let given = Settings {
            port: 7441,
            ..Settings::default()
        };
        assert_eq!(settings_for(given.clone(), dir.path()), given);
        // Nothing chosen yet: the defaults.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(
            settings_for(Settings::default(), empty.path()),
            Settings::default()
        );
    }

    #[test]
    fn settings_that_do_not_go_together_are_refused() {
        let local_with_name = Settings {
            local: true,
            names: vec!["minion.example".to_owned()],
            ..Settings::default()
        };
        assert!(local_with_name.checked().is_err());
        let network = Settings {
            allowed: vec!["not a network".to_owned()],
            ..Settings::default()
        };
        assert!(network.checked().is_err());
        let address = |address: &str| {
            Settings {
                address: Some(address.to_owned()),
                ..Settings::default()
            }
            .checked()
        };
        for wrong in [
            "minion.example:7439",
            "ftp://minion.example/mcp",
            "https:///mcp",
            "https://user:secret@minion.example/mcp",
            "https://minion example/mcp",
            "http://minion.example:7439/mcp",
            "http://192.0.2.7:7439/mcp",
            "http://localhost.example.com/mcp",
            "http://[2001:db8::1]:7439/mcp",
        ] {
            assert!(address(wrong).is_err(), "{wrong}");
        }
        for right in [
            "https://minion.example:7439/mcp",
            "HTTPS://192.0.2.7/mcp",
            "https://[2001:db8::1]:7439/mcp",
            "http://localhost:5539/mcp",
            "http://127.0.0.1:5539/mcp",
            "http://127.1.2.3:5539/mcp",
            "http://[::1]:5539/mcp",
        ] {
            assert!(address(right).is_ok(), "{right}");
        }
        let half_certificate = Settings {
            certificate: Some((PathBuf::from("cert.pem"), PathBuf::new())),
            ..Settings::default()
        };
        assert!(half_certificate.checked().is_err());
    }
}
