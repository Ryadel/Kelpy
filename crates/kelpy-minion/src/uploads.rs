//! Files a client uploads to the minion, for `upload_file` to place: any kind of file, binary included. A model would
//! have to write a file's bytes as text in a call, so they come over plain HTTP instead (`PUT` at
//! [`crate::UPLOAD_PATH`], behind the token as MCP is), and the call only names the upload.
//!
//! An upload is streamed to a file of its own in the minion's `minion-uploads` folder, readable by Kelpy's account
//! only, its SHA-256 computed as it arrives. It belongs to the client that sent it, known as for MCP by its address
//! and access: another client cannot place it. It is kept [`KEPT`], used once by `upload_file`, and removed when its
//! client is disconnected or its access renewed or removed. The folder is emptied when the minion starts and stops.
//!
//! Room is reserved before a byte is received: a place among the client's [`MAX_WAITING`], and the bytes the request
//! announces (or [`MAX_UPLOAD`] when it does not) within the client's [`CLIENT_HELD`] and every client's [`MAX_HELD`].
//! The reservation goes with the upload, received, waiting or being placed, and is given back only once it is gone:
//! uploads received at once cannot hold more than that between them.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use http::StatusCode;
use kelpy_common::{lock, unix_now, utc};
use kelpy_core::connections::Connections;
use kelpy_core::files::MAX_UPLOAD;
use kelpy_tools::upload::{STAGING, UPLOAD_FILE, shown_size};
use rmcp::model::Tool;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

use crate::clients::Client;

/// How long an upload waits to be placed, in seconds.
pub const KEPT: i64 = 60 * 60;

/// The most uploads one client may have waiting, being received or being placed.
pub const MAX_WAITING: usize = 16;

/// The most bytes one client's uploads may hold at once.
pub const CLIENT_HELD: u64 = 4 << 30;

/// The most bytes every client's uploads may hold at once on the minion.
pub const MAX_HELD: u64 = 8 << 30;

/// How much of an upload is gathered before it is written.
const BUFFER: usize = 1 << 20;

/// A file uploaded, waiting to be placed.
#[derive(Debug, Clone)]
pub struct Staged {
    pub path: PathBuf,
    pub size: u64,
    /// In lowercase hex.
    pub sha256: String,
    /// In Unix seconds.
    pub expires_at: i64,
    /// Its room, given back once the last clone of it is gone: held, never read.
    #[allow(dead_code)]
    pub reserved: Arc<Reserved>,
}

/// Uploads, and the bytes they hold.
#[derive(Debug, Default)]
struct Held {
    uploads: usize,
    bytes: u64,
}

/// The room every client's uploads hold on the minion.
#[derive(Debug, Default, Clone)]
pub struct Budget(Arc<Mutex<Held>>);

/// The room of one upload, among those of its client and of the minion: given back when dropped.
#[derive(Debug)]
pub struct Reserved {
    client: Arc<Mutex<Held>>,
    minion: Budget,
    bytes: Mutex<u64>,
}

impl Reserved {
    /// Reserves only `size` bytes from now on, the upload received being no larger.
    fn shrink(&self, size: u64) {
        let mut bytes = lock(&self.bytes);
        let freed = bytes.saturating_sub(size);
        *bytes -= freed;
        lock(&self.client).bytes -= freed;
        lock(&self.minion.0).bytes -= freed;
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        let bytes = *lock(&self.bytes);
        {
            let mut client = lock(&self.client);
            client.uploads -= 1;
            client.bytes -= bytes;
        }
        lock(&self.minion.0).bytes -= bytes;
    }
}

/// The uploads of one client, by id.
#[derive(Default)]
pub struct Uploads {
    waiting: Mutex<Waiting>,
    /// What its uploads hold, waiting, being received or being placed.
    held: Arc<Mutex<Held>>,
}

#[derive(Default)]
struct Waiting {
    staged: HashMap<String, Staged>,
    /// The client is gone: nothing more is kept for it.
    closed: bool,
}

impl Waiting {
    /// Removes the uploads expired.
    fn prune(&mut self) {
        let now = unix_now();
        self.staged.retain(|_, staged| {
            let kept = staged.expires_at > now;
            if !kept {
                remove(&staged.path);
            }
            kept
        });
    }
}

/// Why an upload is not kept.
#[derive(Debug, PartialEq, Eq)]
pub enum NotKept {
    /// The client has [`MAX_WAITING`] uploads already.
    Full,
    /// The client's uploads would hold more than [`CLIENT_HELD`] bytes.
    ClientHeld,
    /// Every client's uploads would hold more than [`MAX_HELD`] bytes.
    MinionHeld,
    /// The client was disconnected, or its access renewed or removed.
    Gone,
}

impl Uploads {
    /// Reserves room for one more upload of at most `bytes`, among the client's and the `minion`'s.
    pub fn reserve(&self, minion: &Budget, bytes: u64) -> Result<Reserved, NotKept> {
        let mut waiting = lock(&self.waiting);
        waiting.prune();
        if waiting.closed {
            return Err(NotKept::Gone);
        }
        let mut client = lock(&self.held);
        if client.uploads >= MAX_WAITING {
            return Err(NotKept::Full);
        }
        if client.bytes + bytes > CLIENT_HELD {
            return Err(NotKept::ClientHeld);
        }
        let mut held = lock(&minion.0);
        if held.bytes + bytes > MAX_HELD {
            return Err(NotKept::MinionHeld);
        }
        held.bytes += bytes;
        client.uploads += 1;
        client.bytes += bytes;
        Ok(Reserved {
            client: Arc::clone(&self.held),
            minion: minion.clone(),
            bytes: Mutex::new(bytes),
        })
    }

    /// Keeps `staged` as the upload `id`; not kept, its file is removed.
    pub fn keep(&self, id: String, staged: Staged) -> Result<(), NotKept> {
        let mut waiting = lock(&self.waiting);
        waiting.prune();
        if waiting.closed {
            remove(&staged.path);
            return Err(NotKept::Gone);
        }
        waiting.staged.insert(id, staged);
        Ok(())
    }

    /// Takes the upload `id` to place it, unless it expired.
    pub fn take(&self, id: &str) -> Option<Staged> {
        let mut waiting = lock(&self.waiting);
        waiting.prune();
        waiting.staged.remove(id)
    }

    /// Puts back the upload `id`, taken for a call that could not be carried out; not kept, its file is removed.
    pub fn give_back(&self, id: String, staged: Staged) {
        let mut waiting = lock(&self.waiting);
        if waiting.closed {
            remove(&staged.path);
        } else {
            waiting.staged.insert(id, staged);
        }
    }

    /// Removes the uploads expired.
    pub fn prune(&self) {
        lock(&self.waiting).prune();
    }

    /// Removes every upload, for the client gone: none is kept for it from now on.
    pub fn clear(&self) {
        let mut waiting = lock(&self.waiting);
        waiting.closed = true;
        for (_, staged) in waiting.staged.drain() {
            remove(&staged.path);
        }
    }
}

/// Removes a staged file, if it is still there.
fn remove(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// The folder uploads wait in, in the minion's `data_dir`.
pub fn folder(data_dir: &Path) -> PathBuf {
    data_dir.join(STAGING)
}

/// Removes the folder `folder` and every upload in it, if it is there.
pub fn empty(folder: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

/// Creates the folder `folder`, readable by Kelpy's account only, if it is missing.
fn prepare(folder: &Path) -> io::Result<()> {
    if folder.is_dir() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(folder)?;
    kelpy_core::private_file::restrict_dir(folder)
}

/// Receives an upload of `client` from `body` into `folder`, within the room of the `minion`'s uploads, noting it in
/// `logs/remote.log`, and answers with its id, size, SHA-256 and expiry, or with what went wrong. `length` is the
/// size the request announced, if it did: the upload is no larger.
pub async fn receive(
    (folder, minion): (&Path, &Budget),
    client: &Client,
    connections: &Connections,
    length: Option<u64>,
    body: axum::body::Body,
) -> Response {
    if length.is_some_and(|length| length > MAX_UPLOAD) {
        return too_large();
    }
    let limit = length.unwrap_or(MAX_UPLOAD);
    let reserved = match client.uploads.reserve(minion, limit) {
        Ok(reserved) => reserved,
        Err(refused) => return not_kept(&refused),
    };
    let mut id = [0u8; 16];
    getrandom::fill(&mut id).expect("the system's random source works");
    let id: String = id.iter().map(|byte| format!("{byte:02x}")).collect();
    let path = folder.join(&id);
    let received = async {
        prepare(folder).map_err(Failed::Io)?;
        let mut options = tokio::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = options.open(&path).await.map_err(Failed::Io)?;
        let mut file = tokio::io::BufWriter::with_capacity(BUFFER, file);
        let (mut size, mut hash) = (0u64, Sha256::new());
        let mut body = body.into_data_stream();
        // Disconnected, or its access renewed or removed, meanwhile: what is under way stops, and its room is given
        // back at once.
        let revoked = client.call_stop();
        loop {
            let chunk = tokio::select! {
                biased;
                () = revoked.cancelled() => return Err(Failed::Revoked),
                chunk = body.next() => chunk,
            };
            let Some(chunk) = chunk else {
                break;
            };
            let chunk = chunk.map_err(|error| Failed::Interrupted(error.to_string()))?;
            size += chunk.len() as u64;
            if size > limit {
                return Err(Failed::TooLarge);
            }
            hash.update(&chunk);
            file.write_all(&chunk).await.map_err(Failed::Io)?;
        }
        file.flush().await.map_err(Failed::Io)?;
        file.into_inner().sync_all().await.map_err(Failed::Io)?;
        let sha256: String = hash
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Ok((size, sha256))
    }
    .await;
    let (size, sha256) = match received {
        Ok(received) => received,
        Err(failed) => {
            remove(&path);
            connections.note(&format!(
                "minion: an upload of {} was refused: {}",
                client.label,
                failed.noted()
            ));
            return failed.into_response();
        }
    };
    reserved.shrink(size);
    let expires_at = unix_now() + KEPT;
    let staged = Staged {
        path,
        size,
        sha256: sha256.clone(),
        expires_at,
        reserved: Arc::new(reserved),
    };
    if let Err(refused) = client.uploads.keep(id.clone(), staged) {
        return not_kept(&refused);
    }
    connections.note(&format!(
        "minion: {} uploaded {size} bytes, SHA-256 {sha256}, as the upload {id}, kept until {}",
        client.label,
        utc(expires_at)
    ));
    axum::Json(serde_json::json!({
        "upload": id,
        "size": size,
        "sha256": sha256,
        "expires_at": expires_at,
    }))
    .into_response()
}

/// Why an upload could not be received.
enum Failed {
    TooLarge,
    Interrupted(String),
    /// The client was disconnected, or its access renewed or removed, while it was received.
    Revoked,
    Io(io::Error),
}

impl Failed {
    /// As noted in `logs/remote.log`.
    fn noted(&self) -> String {
        match self {
            Self::TooLarge => format!("over {} GiB", MAX_UPLOAD >> 30),
            Self::Interrupted(error) => format!("interrupted: {error}"),
            Self::Revoked => {
                "the client was disconnected, or its access renewed or removed".to_owned()
            }
            Self::Io(error) => error.to_string(),
        }
    }

    fn into_response(self) -> Response {
        match self {
            Self::TooLarge => too_large(),
            Self::Interrupted(error) => (
                StatusCode::BAD_REQUEST,
                format!("The upload was interrupted ({error}): send the file again."),
            )
                .into_response(),
            Self::Revoked => not_kept(&NotKept::Gone),
            Self::Io(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded
                ) =>
            {
                (
                    StatusCode::INSUFFICIENT_STORAGE,
                    "The minion's disk is full: the upload was not kept. Ask the administrator there to free some \
                     space, then send the file again.",
                )
                    .into_response()
            }
            Self::Io(error) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("The minion could not keep the upload: {error}."),
            )
                .into_response(),
        }
    }
}

fn too_large() -> Response {
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        format!(
            "The file is over {} GiB, the most an upload may have: copy it another way.",
            MAX_UPLOAD >> 30
        ),
    )
        .into_response()
}

fn not_kept(refused: &NotKept) -> Response {
    match refused {
        NotKept::Full => (
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "This client has {MAX_WAITING} uploads waiting or under way, the most kept: place them with \
                 {UPLOAD_FILE}, or wait until they expire, {} minutes after each upload.",
                KEPT / 60
            ),
        )
            .into_response(),
        NotKept::ClientHeld => (
            StatusCode::TOO_MANY_REQUESTS,
            format!(
                "This client's uploads waiting or under way would hold over {} GiB, the most kept for one client \
                 (a request without Content-Length counts as {} GiB until it ends): place them with {UPLOAD_FILE}, \
                 or wait until they expire, {} minutes after each upload.",
                CLIENT_HELD >> 30,
                MAX_UPLOAD >> 30,
                KEPT / 60
            ),
        )
            .into_response(),
        NotKept::MinionHeld => (
            StatusCode::INSUFFICIENT_STORAGE,
            format!(
                "The uploads waiting on the minion, from every client, would hold over {} GiB, the most it keeps: \
                 try again once some are placed or expired.",
                MAX_HELD >> 30
            ),
        )
            .into_response(),
        NotKept::Gone => (
            StatusCode::FORBIDDEN,
            "This client was disconnected on the minion, or the token of its access renewed: the upload was not kept.",
        )
            .into_response(),
    }
}

/// The arguments of an `upload_file` call of `client` as the minion carries it out: the client's `reason` and
/// `path`, with the file it staged as `upload`, its size and SHA-256, whatever the client sent for them. Takes the
/// upload, which is then used; returns it with them. The error, for the client, says what to do.
pub fn arguments(
    client: &Client,
    sent: Option<&Map<String, Value>>,
) -> Result<(String, (String, Staged)), String> {
    let text = |field: &str| {
        sent.and_then(|sent| sent.get(field))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
    };
    let (Some(id), Some(path)) = (text("upload"), text("path")) else {
        return Err(format!(
            "{UPLOAD_FILE} takes `upload`, the id the PUT of the file to the minion's /upload answered with, and \
             `path`, the absolute path the file goes to"
        ));
    };
    let Some(staged) = client.uploads.take(id) else {
        return Err(format!(
            "No upload {id} waits for this client: it was placed already, it expired ({} minutes after the upload), \
             or another client sent it (an upload belongs to the client that sent it, by its address and token). \
             Upload the file again with a PUT to the minion's /upload, from the computer your MCP client runs on and \
             with the same token, then call {UPLOAD_FILE} with the new id.",
            KEPT / 60
        ));
    };
    let mut arguments = Map::new();
    arguments.insert(
        "reason".to_owned(),
        Value::String(text("reason").unwrap_or_default().to_owned()),
    );
    arguments.insert("path".to_owned(), Value::String(path.to_owned()));
    arguments.insert(
        "staged".to_owned(),
        Value::String(staged.path.to_string_lossy().into_owned()),
    );
    arguments.insert("size".to_owned(), Value::from(staged.size));
    arguments.insert("sha256".to_owned(), Value::String(staged.sha256.clone()));
    Ok((
        Value::Object(arguments).to_string(),
        (id.to_owned(), staged),
    ))
}

/// `upload_file`, as clients see it.
pub fn tool() -> Tool {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "reason": {
                "type": "string",
                "description": "Why you need this, in one short sentence in the user's language: the administrator \
                                reads it before approving.",
            },
            "upload": {
                "type": "string",
                "description": "The upload's id, as the PUT to the minion's /upload answered with it.",
            },
            "path": {
                "type": "string",
                "description": "The absolute path the file goes to on this computer. Its folder must exist.",
            },
        },
        "required": ["reason", "upload", "path"],
        "additionalProperties": false,
    });
    let Value::Object(schema) = schema else {
        unreachable!("an object")
    };
    Tool::new(
        UPLOAD_FILE,
        format!(
            "Puts a file of any kind on this computer, binary included, in two steps: never write a file's content \
             in a call. 1. Upload it with a PUT to the minion's upload address, its MCP address with /upload in \
             place of /mcp, sending the token your MCP connection sends, read from its variable by the shell and \
             never printed: curl --fail -T <local file> -H \"Authorization: Bearer $<the variable your user set for \
             this minion's token>\" https://<minion>:<port>/upload (add --cacert ~/kelpy-minion-ca.pem when the \
             minion uses its own CA, and --ssl-no-revoke on Windows). It answers JSON with the upload's id \
             (`upload`), its `size` and `sha256`. 2. Call {UPLOAD_FILE} with that id and the absolute path the file \
             goes to. It is approved like write_file: an existing file is replaced whole, keeps its permissions \
             and, up to 20 MiB, is backed up first; replacing one that may hold secrets, or a larger one, which \
             cannot be undone, always asks. An upload is at most {} GiB, kept {} minutes, used once (upload the \
             file again to try again); at most {MAX_WAITING} uploads and {} GiB wait or are under way for a client \
             (one without Content-Length counts as {} GiB until it ends). Only the client that sent it can place \
             it: upload from the computer your MCP client runs on, with the same token.",
            MAX_UPLOAD >> 30,
            KEPT / 60,
            CLIENT_HELD >> 30,
            MAX_UPLOAD >> 30,
        ),
        std::sync::Arc::new(schema),
    )
}

/// What an `upload_file` call that was not carried out says, after its result: its upload was used.
pub fn used(size: u64) -> String {
    format!(
        "\n\nThis upload ({}) was used: upload the file again before calling {UPLOAD_FILE} again.",
        shown_size(size)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn staged(reserved: Reserved) -> Staged {
        Staged {
            path: PathBuf::from("nowhere"),
            size: 1,
            sha256: String::new(),
            expires_at: unix_now() + KEPT,
            reserved: Arc::new(reserved),
        }
    }

    #[test]
    fn room_is_reserved_before_an_upload_comes_and_given_back_once_it_is_gone() {
        let minion = Budget::default();
        let (office, laptop, other) = (Uploads::default(), Uploads::default(), Uploads::default());

        // Two uploads under way, of 2 GiB each as announced, fill the client's room before a byte is kept.
        let first = office.reserve(&minion, MAX_UPLOAD).unwrap();
        let second = office.reserve(&minion, MAX_UPLOAD).unwrap();
        assert_eq!(office.reserve(&minion, 1).unwrap_err(), NotKept::ClientHeld);
        // Another client's room is its own, within the minion's.
        let third = laptop.reserve(&minion, MAX_UPLOAD).unwrap();
        let fourth = laptop.reserve(&minion, MAX_UPLOAD).unwrap();
        assert_eq!(other.reserve(&minion, 1).unwrap_err(), NotKept::MinionHeld);

        // Received smaller than announced, an upload holds only what it is.
        first.shrink(1);
        let fifth = other.reserve(&minion, MAX_UPLOAD - 1).unwrap();
        // Waiting, taken to be placed, then used: its room comes back only then.
        office.keep("a".into(), staged(second)).unwrap();
        let taken = office.take("a").unwrap();
        assert_eq!(
            office.reserve(&minion, MAX_UPLOAD).unwrap_err(),
            NotKept::ClientHeld
        );
        drop(taken);
        let sixth = office.reserve(&minion, MAX_UPLOAD - 1).unwrap();

        // At most MAX_WAITING, being received or waiting.
        drop((third, fourth, fifth, sixth, first));
        let small: Vec<_> = (0..MAX_WAITING)
            .map(|_| office.reserve(&minion, 1).unwrap())
            .collect();
        assert_eq!(office.reserve(&minion, 1).unwrap_err(), NotKept::Full);
        drop(small);
        assert_eq!(lock(&minion.0).bytes, 0);
        assert_eq!(lock(&office.held).uploads, 0);
        // Gone, the client keeps nothing more.
        office.clear();
        assert_eq!(office.reserve(&minion, 1).unwrap_err(), NotKept::Gone);
    }
}
