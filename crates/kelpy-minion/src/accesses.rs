//! Who may use a minion. An *access* is a name the administrator gives with a token of its own, kept between starts:
//! a client that sends it is let in, as an SSH key in `authorized_keys`, unless the access, or the minion, asks to
//! confirm each new client. The access made from the token of the versions before confirms, as those versions did,
//! until the administrator changes it.
//!
//! A *pairing code* lets a client in without an access made for it beforehand: shown in Kelpy's console, read out
//! to the client's user, and exchanged once at the minion's [`crate::PAIR_PATH`] for a *temporary* access, with a
//! token of its own, listed and revocable as any other, and gone when the minion stops. The code itself is never a
//! token; a few wrong tries void it.

use std::path::Path;
use std::time::Duration;

use kelpy_common::unix_now;
use kelpy_core::private_file;
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;

use crate::MinionError;

/// Where the accesses are kept, readable by the owner only.
const ACCESSES_FILE: &str = "minion-accesses.json";

/// Where the token was kept before accesses had names: it becomes the access [`DEFAULT_NAME`].
const OLD_TOKEN_FILE: &str = "minion-token";

/// The name of the access made from the token of the versions before.
pub const DEFAULT_NAME: &str = "Default";

/// The most accesses kept.
pub const MAX_ACCESSES: usize = 64;

/// The longest name of an access, in characters.
pub const MAX_NAME: usize = 60;

/// How long a pairing code can be exchanged.
pub const PAIRING_TIME: Duration = Duration::from_secs(10 * 60);

/// The wrong codes tried before the pairing code is voided.
pub const PAIRING_TRIES: u32 = 5;

/// The characters of a pairing code: 32, none mistaken for another (no I, O, 0 or 1).
const CODE_CHARACTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// The characters of a pairing code, 5 bits each: 40 bits, with [`PAIRING_TRIES`] tries.
const CODE_LENGTH: usize = 8;

/// An access: a name and its token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
    pub id: String,
    pub name: String,
    pub token: String,
    /// Unix time, in seconds.
    pub created_at: i64,
    /// Each new client that comes with its token is asked about on the minion's interfaces, once per start.
    #[serde(default)]
    pub confirm: bool,
    /// Given for a pairing code: never kept, gone when the minion stops.
    #[serde(skip)]
    pub temporary: bool,
}

/// A pairing code waiting to be exchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pairing {
    /// As shown, such as `ABCD-EFGH`.
    pub code: String,
    /// Unix time, in seconds, after which it is no longer exchanged.
    pub expires_at: i64,
    /// The wrong codes tried so far.
    pub tries: u32,
}

impl Pairing {
    /// A new pairing code, for [`PAIRING_TIME`].
    pub fn new() -> Self {
        let code: String = random::<CODE_LENGTH>()
            .iter()
            .map(|byte| char::from(CODE_CHARACTERS[usize::from(byte % 32)]))
            .collect();
        Self {
            code: format!("{}-{}", &code[..4], &code[4..]),
            expires_at: unix_now() + i64::try_from(PAIRING_TIME.as_secs()).unwrap_or(i64::MAX),
            tries: 0,
        }
    }

    /// Whether it can still be exchanged.
    pub fn open(&self) -> bool {
        unix_now() < self.expires_at && self.tries < PAIRING_TRIES
    }

    /// Whether `sent` is this code, as a person may type it: any case, with or without its dash and spaces;
    /// compared in constant time.
    pub fn matches(&self, sent: &str) -> bool {
        let normal = |code: &str| -> String {
            code.chars()
                .filter(|char| char.is_ascii_alphanumeric())
                .map(|char| char.to_ascii_uppercase())
                .collect()
        };
        bool::from(normal(&self.code).as_bytes().ct_eq(normal(sent).as_bytes()))
    }
}

impl Default for Pairing {
    fn default() -> Self {
        Self::new()
    }
}

/// The accesses kept in `data_dir`. With none kept yet, the token of the versions before, or a new one, becomes the
/// access [`DEFAULT_NAME`], so that the clients configured with it keep working.
pub fn load(data_dir: &Path) -> Result<Vec<Grant>, MinionError> {
    if let Ok(kept) = std::fs::read_to_string(data_dir.join(ACCESSES_FILE))
        && let Ok(grants) = serde_json::from_str::<Vec<Grant>>(&kept)
    {
        return Ok(grants
            .into_iter()
            .filter(|grant| is_token(&grant.token))
            .collect());
    }
    let token = std::fs::read_to_string(data_dir.join(OLD_TOKEN_FILE))
        .ok()
        .map(|kept| kept.trim().to_owned())
        .filter(|kept| is_token(kept))
        .unwrap_or_else(new_token);
    let grants = vec![Grant {
        id: new_id(),
        name: DEFAULT_NAME.to_owned(),
        token,
        created_at: unix_now(),
        // As before: the clients of the shared token were each asked about.
        confirm: true,
        temporary: false,
    }];
    save(data_dir, &grants)?;
    Ok(grants)
}

/// Keeps `grants` in `data_dir`, in place of those before; the temporary ones are never kept.
pub fn save(data_dir: &Path, grants: &[Grant]) -> Result<(), MinionError> {
    std::fs::create_dir_all(data_dir)?;
    let kept: Vec<&Grant> = grants.iter().filter(|grant| !grant.temporary).collect();
    let text = serde_json::to_string_pretty(&kept).map_err(std::io::Error::other)?;
    private_file::write(&data_dir.join(ACCESSES_FILE), text.as_bytes())?;
    Ok(())
}

/// A new access named `name`, with a token of its own. The name is trimmed, cut, and its control characters dropped.
pub fn grant(name: &str) -> Result<Grant, String> {
    let name: String = name
        .trim()
        .chars()
        .filter(|char| !char.is_control())
        .take(MAX_NAME)
        .collect();
    if name.is_empty() {
        return Err(
            "An access needs a name, such as the computer and the client it is for".to_owned(),
        );
    }
    Ok(Grant {
        id: new_id(),
        name,
        token: new_token(),
        created_at: unix_now(),
        confirm: false,
        temporary: false,
    })
}

/// A temporary access for a pairing code, named after what the client says it is, or `Paired client`.
pub fn paired(name: &str) -> Grant {
    let mut grant =
        grant(name).unwrap_or_else(|_| grant("Paired client").expect("the name is not empty"));
    grant.temporary = true;
    grant
}

/// The access whose token is `sent`, compared in constant time.
pub fn find<'a>(grants: &'a [Grant], sent: &str) -> Option<&'a Grant> {
    grants
        .iter()
        .find(|grant| bool::from(grant.token.as_bytes().ct_eq(sent.as_bytes())))
}

/// A new token: 32 random bytes as hex.
pub fn new_token() -> String {
    hex(&random::<32>())
}

/// Whether `text` is a token as [`new_token`] makes them.
pub fn is_token(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn new_id() -> String {
    hex(&random::<6>())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0_u8; N];
    getrandom::fill(&mut bytes).expect("the system's random source works");
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_token_of_the_versions_before_becomes_the_default_access() {
        let dir = tempfile::tempdir().unwrap();
        let old = "ab".repeat(32);
        std::fs::write(dir.path().join(OLD_TOKEN_FILE), format!("{old}\n")).unwrap();
        let grants = load(dir.path()).unwrap();
        assert_eq!(grants.len(), 1);
        assert_eq!(
            (grants[0].name.as_str(), grants[0].token.as_str()),
            (DEFAULT_NAME, old.as_str())
        );
        assert!(grants[0].confirm, "its clients are asked about, as before");
        // Kept: the same at the next start, with those added.
        let mut more = grants.clone();
        more.push(grant("  Office PC – Claude Code\u{7} ").unwrap());
        save(dir.path(), &more).unwrap();
        let again = load(dir.path()).unwrap();
        assert_eq!(again, more);
        assert_eq!(again[1].name, "Office PC – Claude Code");
        assert!(!again[1].confirm, "a new access lets its clients in");
        assert!(is_token(&again[1].token) && again[1].token != old);
        assert_eq!(
            find(&again, &again[1].token).map(|grant| grant.id.as_str()),
            Some(again[1].id.as_str())
        );
        assert!(find(&again, &"cd".repeat(32)).is_none());
        assert!(grant(" \t").is_err());

        // A temporary access is never kept.
        let mut with_paired = again.clone();
        with_paired.push(paired("codex on the laptop"));
        save(dir.path(), &with_paired).unwrap();
        assert_eq!(load(dir.path()).unwrap(), again);
        assert_eq!(paired(" ").name, "Paired client");
    }

    #[test]
    fn a_pairing_code_is_read_as_typed_and_voided_by_wrong_tries_or_time() {
        let mut pairing = Pairing::new();
        assert_eq!(pairing.code.len(), 9);
        assert!(
            pairing
                .code
                .chars()
                .all(|char| char == '-' || CODE_CHARACTERS.contains(&(char as u8)))
        );
        assert!(pairing.open());
        let typed = format!(" {} ", pairing.code.replace('-', "").to_lowercase());
        assert!(pairing.matches(&typed) && pairing.matches(&pairing.code.clone()));
        assert!(!pairing.matches("ABCD-EFGX") && !pairing.matches(""));
        pairing.tries = PAIRING_TRIES;
        assert!(!pairing.open());
        let mut late = Pairing::new();
        late.expires_at = unix_now() - 1;
        assert!(!late.open());
    }
}
