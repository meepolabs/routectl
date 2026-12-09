//! A conversation key derived from a request's opening, for clients that
//! send no conversation id of their own.
//!
//! The key is the lowercase hex HMAC-SHA-256, under a per-install secret
//! salt, of a versioned stream: the system prompt with its billing block
//! dropped, then the first user message with its cache annotations
//! removed. Nothing else enters it (model, tools, sampling, extras and
//! every later message change between the turns of one conversation), so
//! every turn of a conversation derives the same key. A change to what is
//! hashed or how is a new stream version, rotating every key once.
//!
//! The salt is 32 random bytes in `<config-dir>/conversation_key_salt`,
//! read once at startup: adopted when valid (narrowed to owner-only when
//! others can read it), minted owner-only when missing, re-minted when
//! malformed. A symlink or anything but a regular file at that path is
//! unreadable, never replaced; on a platform with no open that refuses a
//! link the salt is never read at all. When it can be neither read nor
//! written there is no salt and nothing is derived; the opening is never
//! hashed unsalted. No prompt text and no salt byte is ever logged.

use std::fs::{File, Metadata};
use std::io::{self, Read, Write as _};
use std::path::Path;

use hmac::{Hmac, KeyInit, Mac};
use rand::TryRng;
use rand::rngs::SysRng;
use routectl_core::{ChatRequest, Message, Role, SystemContent};
use sha2::Sha256;

use super::anthropic::context_anchor::digest::{HashSink, system_value, write_normalized_message};

/// Filename under the config dir holding the salt.
const SALT_FILE: &str = "conversation_key_salt";

const SALT_LEN: usize = 32;

/// Bumped whenever the hashed representation changes.
const STREAM_VERSION: &[u8] = b"conversation-key/v1\n";

type KeyMac = Hmac<Sha256>;

/// The per-install secret keying every derived conversation key.
pub struct ConversationKeySalt([u8; SALT_LEN]);

impl std::fmt::Debug for ConversationKeySalt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ConversationKeySalt(<redacted>)")
    }
}

/// The conversation key of `req`, or `None` when it has no user message
/// (or, never in practice, its opening cannot be serialized).
pub fn derive_conversation_key(salt: &ConversationKeySalt, req: &ChatRequest) -> Option<String> {
    let first_user = req.messages.iter().find(|m| matches!(m.role, Role::User))?;
    let mac = <KeyMac as KeyInit>::new_from_slice(&salt.0).ok()?;
    let mut sink = HashSink::new(mac);
    sink.feed(STREAM_VERSION);
    write_opening(&mut sink, req.system.as_ref(), first_user).ok()?;
    let tag = sink.into_hasher().finalize().into_bytes();
    Some(lower_hex(&tag))
}

fn lower_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    out
}

/// Each field is streamed, then followed by its byte length as a fixed
/// 8-byte big-endian suffix. Reading the stream from the end recovers
/// every field boundary, so no two field splits share a stream.
fn write_opening(
    sink: &mut HashSink<KeyMac>,
    system: Option<&SystemContent>,
    first_user: &Message,
) -> serde_json::Result<()> {
    let system = system.map(system_value).transpose()?.flatten();
    delimited(sink, |sink| serde_json::to_writer(sink, &system))?;
    delimited(sink, |sink| write_normalized_message(sink, first_user))
}

fn delimited(
    sink: &mut HashSink<KeyMac>,
    write: impl FnOnce(&mut HashSink<KeyMac>) -> serde_json::Result<()>,
) -> serde_json::Result<()> {
    let start = sink.byte_count();
    write(sink)?;
    let len = sink.byte_count() - start;
    sink.write_all(&len.to_be_bytes())
        .map_err(serde_json::Error::io)
}

/// Load the salt under routectl's config dir, minting it when needed.
/// `None`, with one WARN, when no config dir resolves or the file can be
/// neither read nor written.
pub fn load_conversation_key_salt() -> Option<ConversationKeySalt> {
    let Some(config_dir) = routectl_core::config_dir::config_dir() else {
        tracing::warn!(
            reason = "no config folder",
            "conversation key salt unavailable; derived conversation keys are off this run",
        );
        return None;
    };
    load_conversation_key_salt_in(&config_dir)
}

/// [`load_conversation_key_salt`] over an explicit config dir.
pub fn load_conversation_key_salt_in(config_dir: &Path) -> Option<ConversationKeySalt> {
    load_with_writer(config_dir, routectl_auth::atomic_write::write_0600_atomic)
}

type SaltWriter = fn(&Path, &[u8]) -> Result<(), String>;

fn load_with_writer(config_dir: &Path, write: SaltWriter) -> Option<ConversationKeySalt> {
    let path = config_dir.join(SALT_FILE);
    let found = match read_salt_file(&path) {
        Ok(found) => found,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return mint(&path, write).map_or_else(
                |reason| {
                    warn_unavailable(&reason);
                    None
                },
                Some,
            );
        }
        Err(e) => {
            tracing::warn!(
                error_kind = ?e.kind(),
                error = %e,
                "conversation key salt unreadable; derived conversation keys are off this run",
            );
            return None;
        }
    };
    match <[u8; SALT_LEN]>::try_from(found.bytes.as_slice()) {
        Ok(salt) => {
            narrow_to_owner_only(&found.file, &found.metadata);
            Some(ConversationKeySalt(salt))
        }
        Err(_) => remint_malformed(&path, found.metadata.len(), write),
    }
}

/// An open salt file and at most one byte more than a salt from it.
struct SaltFile {
    file: File,
    metadata: Metadata,
    bytes: Vec<u8>,
}

/// Open without following a final symlink and without blocking on a FIFO,
/// then refuse anything that is not a regular file.
fn read_salt_file(path: &Path) -> io::Result<SaltFile> {
    let file = open_no_follow(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "salt path is not a regular file",
        ));
    }
    let bytes = read_bounded(&file)?;
    Ok(SaltFile {
        file,
        metadata,
        bytes,
    })
}

#[cfg(unix)]
fn open_no_follow(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;

    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
}

/// Opens a reparse point (symlink, junction) itself rather than its
/// target, then refuses it, so a link is never read through.
#[cfg(windows)]
fn open_no_follow(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "salt path is a reparse point",
        ));
    }
    Ok(file)
}

/// No way to open without following a link is known here, so the salt is
/// never read: derivation stays off rather than trusting a linked file.
#[cfg(not(any(unix, windows)))]
fn open_no_follow(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "no link-refusing open on this platform",
    ))
}

/// Reads one byte past a salt at most, enough to tell a long file from a
/// valid one without reading all of it.
fn read_bounded(reader: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(SALT_LEN + 1);
    reader.take(SALT_LEN as u64 + 1).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Best effort: an adopted salt others can read is narrowed to 0600.
#[cfg(unix)]
fn narrow_to_owner_only(file: &File, metadata: &Metadata) {
    use std::os::unix::fs::PermissionsExt;

    let found_mode = metadata.permissions().mode() & 0o777;
    let others_can_access = found_mode & 0o077 != 0;
    if !others_can_access {
        return;
    }
    let found_mode = format!("{found_mode:o}");
    match file.set_permissions(std::fs::Permissions::from_mode(0o600)) {
        Ok(()) => tracing::warn!(
            found_mode,
            "conversation key salt was open to other users; narrowed it to owner-only",
        ),
        Err(e) => tracing::warn!(
            found_mode,
            error_kind = ?e.kind(),
            "conversation key salt is open to other users and could not be narrowed",
        ),
    }
}

#[cfg(not(unix))]
const fn narrow_to_owner_only(_file: &File, _metadata: &Metadata) {}

fn remint_malformed(path: &Path, found_len: u64, write: SaltWriter) -> Option<ConversationKeySalt> {
    match mint(path, write) {
        Ok(salt) => {
            tracing::warn!(
                found_len,
                expected_len = SALT_LEN,
                "conversation key salt malformed; minted a new one, so every derived key changes once",
            );
            Some(salt)
        }
        Err(reason) => {
            tracing::warn!(
                found_len,
                expected_len = SALT_LEN,
                reason = %reason,
                "conversation key salt malformed and could not be replaced; derived conversation keys are off this run",
            );
            None
        }
    }
}

fn warn_unavailable(reason: &str) {
    tracing::warn!(
        reason = %reason,
        "conversation key salt could not be written; derived conversation keys are off this run",
    );
}

/// Fresh random salt, persisted atomically as an owner-only file.
fn mint(path: &Path, write: SaltWriter) -> Result<ConversationKeySalt, String> {
    let mut salt = [0u8; SALT_LEN];
    SysRng
        .try_fill_bytes(&mut salt)
        .map_err(|e| format!("random source: {e}"))?;
    write(path, &salt)?;
    Ok(ConversationKeySalt(salt))
}

#[cfg(test)]
#[path = "conversation_key_tests.rs"]
mod tests;
