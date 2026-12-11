//! Turning Minion mode on and off while Kelpy runs: from `--minion` at the start, or from the interfaces. At most one
//! minion at a time; the interfaces are told each change, including a minion that closed by itself.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kelpy_common::{lock, unix_now};
use kelpy_core::agent::{Access, Agent, Approval, Modes};
use kelpy_core::events::Event;
use serde::Serialize;

use crate::{Busy, Minion, MinionError, MinionOptions, Network};

/// What a minion's start needs that does not change between starts.
pub struct SwitchOptions {
    /// The port; 0 lets the system choose.
    pub port: u16,
    /// Where clients connect from without asking.
    pub allowed: Vec<Network>,
    pub data_dir: PathBuf,
    pub certificate: Option<(PathBuf, PathBuf)>,
    pub names: Vec<String>,
    /// On this computer only, over plain HTTP (see [`MinionOptions::local`]).
    pub local: bool,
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
    /// What clients send as `Authorization: Bearer <token>`.
    pub token: String,
    /// The fingerprint of the minion's CA, or of the owner's certificate; empty when local.
    pub fingerprint: String,
    /// The minion's CA, as PEM, for clients to trust; none with the owner's certificate.
    pub ca_pem: Option<String>,
    /// The addresses to connect to, one for each name or address known.
    pub urls: Vec<String>,
    /// Unix time, in seconds.
    pub since: i64,
    /// Closes after this many seconds without calls, if it does.
    pub idle_close: Option<u64>,
    /// Where clients connect from without asking, as addresses or networks.
    pub allowed: Vec<String>,
    /// What a new client's conversation starts with.
    pub access: Access,
    pub approval: Approval,
}

pub struct Switch {
    options: SwitchOptions,
    /// The minion serving, if any, with what the interfaces show of it. A tokio mutex: starting one awaits.
    current: tokio::sync::Mutex<Option<Arc<Minion>>>,
    shown: Mutex<Option<MinionView>>,
    /// What new clients start with: from the options, then as the administrator changes it.
    modes: Mutex<Modes>,
}

impl Switch {
    pub fn new(options: SwitchOptions) -> Arc<Self> {
        Arc::new(Self {
            modes: Mutex::new(options.modes),
            options,
            current: tokio::sync::Mutex::new(None),
            shown: Mutex::new(None),
        })
    }

    /// Minion mode now, if on.
    pub fn view(&self) -> Option<MinionView> {
        lock(&self.shown).clone()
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
        if let Some(view) = lock(&self.shown).as_mut() {
            view.access = access;
            view.approval = approval;
        }
        drop(current);
        self.changed();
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
        let options = &self.options;
        let minion = Arc::new(
            crate::start(MinionOptions {
                port: options.port,
                allowed: options.allowed.clone(),
                data_dir: options.data_dir.clone(),
                certificate: options.certificate.clone(),
                names: options.names.clone(),
                local: options.local,
                modes: self.modes(),
                agent: Arc::clone(&options.agent),
                connections: Arc::clone(options.agent.connections()),
                idle,
                busy: Arc::clone(&options.busy),
                hold: crate::HOLD,
            })
            .await?,
        );
        let view = MinionView {
            port: minion.port,
            local: minion.local,
            token: minion.token(),
            fingerprint: minion.fingerprint.clone(),
            ca_pem: minion.ca_pem.clone(),
            urls: minion.names.iter().map(|name| minion.url(name)).collect(),
            since: unix_now(),
            idle_close: idle.map(|idle| idle.as_secs()),
            allowed: options.allowed.iter().map(ToString::to_string).collect(),
            access: self.modes().access,
            approval: self.modes().approval,
        };
        *lock(&self.shown) = Some(view.clone());
        *current = Some(Arc::clone(&minion));
        drop(current);
        self.changed();
        // Closed by itself after a while without calls: off, and the interfaces told.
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
        Ok(view)
    }

    /// Replaces the token with a new one, kept for the next starts: the clients connected are dropped. Off, the next
    /// start uses the new one.
    pub async fn renew_token(&self) -> Result<Option<MinionView>, MinionError> {
        let current = self.current.lock().await;
        let Some(minion) = current.as_ref() else {
            crate::new_token(&self.options.data_dir)?;
            return Ok(None);
        };
        let token = minion.renew_token()?;
        let view = lock(&self.shown).as_mut().map(|view| {
            view.token = token;
            view.clone()
        });
        drop(current);
        self.changed();
        Ok(view)
    }

    /// Disconnects the client of the connection `connection`, as the interfaces list it: it is refused until
    /// Minion mode starts again or the token is renewed, and its calls stop, as when the client gives them up: the
    /// one under way and those queued behind it. Tells whether it was connected.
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
        self.options.agent.events().publish(Event::MinionChanged);
    }
}
