use std::fmt;
use std::io;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use animus_crypto::{CryptoError, EventHeader};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::core::{CoreError, EventEnvelope, SyncChannel};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncState {
    Pending,
    Synced,
    Rejected,
}

impl SyncState {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            SyncState::Pending => "pending",
            SyncState::Synced => "synced",
            SyncState::Rejected => "rejected",
        }
    }

    pub(crate) fn parse(raw: &str) -> Result<Self, StorageError> {
        match raw {
            "pending" => Ok(SyncState::Pending),
            "synced" => Ok(SyncState::Synced),
            "rejected" => Ok(SyncState::Rejected),
            other => Err(StorageError::CorruptData(format!(
                "unknown sync_state `{other}`"
            ))),
        }
    }
}

pub(crate) fn channel_as_str(channel: SyncChannel) -> &'static str {
    channel.as_str()
}

pub(crate) fn parse_channel(raw: &str) -> Result<SyncChannel, StorageError> {
    match raw {
        "priority" => Ok(SyncChannel::Priority),
        "stream" => Ok(SyncChannel::Stream),
        other => Err(StorageError::CorruptData(format!(
            "unknown sync channel `{other}`"
        ))),
    }
}

/// Encrypted ledger record as exchanged with Cloudflare D1 or stored in SQLite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedEventRecord {
    pub header: EventHeader,
    pub payload_enc: Vec<u8>,
}

/// Storage-layer wrapper holding sync metadata and encrypted wire form outside `core::EventEnvelope`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEvent {
    pub local_seq: i64,
    pub cloud_seq: Option<u64>,
    pub sync_state: SyncState,
    pub header: EventHeader,
    pub payload_enc: Vec<u8>,
    pub envelope: EventEnvelope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppendOutcome {
    Inserted { local_seq: i64 },
    AlreadyExists,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReencryptReport {
    pub reencrypted_event_ids: Vec<Uuid>,
    pub skipped_policy_event_ids: Vec<Uuid>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingExperienceSummary {
    pub experience_id: Uuid,
    pub character_id: String,
    pub title: Option<String>,
    pub pending_count: usize,
    pub approx_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncedAck {
    pub event_id: Uuid,
    pub cloud_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncBatch {
    pub channel: SyncChannel,
    pub acked: Vec<SyncedAck>,
    pub rejected_event_ids: Vec<Uuid>,
    /// Local conflict events keyed by the pending update they replace.
    pub conflicts: std::collections::BTreeMap<Uuid, EventEnvelope>,
    pub remote_events: Vec<(u64, EncryptedEventRecord)>,
    pub new_cursor: Option<(Uuid, u64)>,
}

#[derive(Debug)]
pub enum StorageError {
    Sqlite(rusqlite::Error),
    Io(io::Error),
    Json(serde_json::Error),
    Core(CoreError),
    Crypto(CryptoError),
    Vault(String),
    MissingDek {
        character_uuid: Uuid,
        dek_version: Option<u32>,
    },
    CorruptData(String),
    ChannelClosed,
}

impl fmt::Display for StorageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StorageError::Sqlite(e) => write!(f, "sqlite error: {e}"),
            StorageError::Io(e) => write!(f, "io error: {e}"),
            StorageError::Json(e) => write!(f, "json serialization error: {e}"),
            StorageError::Core(e) => write!(f, "invalid event: {e}"),
            StorageError::Crypto(e) => write!(f, "crypto error: {e}"),
            StorageError::Vault(msg) => write!(f, "vault error: {msg}"),
            StorageError::MissingDek {
                character_uuid,
                dek_version: Some(v),
            } => write!(f, "missing DEK v{v} for character {character_uuid}"),
            StorageError::MissingDek {
                character_uuid,
                dek_version: None,
            } => write!(f, "no active DEK found for character {character_uuid}"),
            StorageError::CorruptData(msg) => write!(f, "corrupt ledger data: {msg}"),
            StorageError::ChannelClosed => write!(f, "storage worker thread is shut down"),
        }
    }
}

impl std::error::Error for StorageError {}

impl From<rusqlite::Error> for StorageError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(value)
    }
}

impl From<io::Error> for StorageError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<serde_json::Error> for StorageError {
    fn from(value: serde_json::Error) -> Self {
        Self::Json(value)
    }
}

impl From<CoreError> for StorageError {
    fn from(value: CoreError) -> Self {
        Self::Core(value)
    }
}

impl From<CryptoError> for StorageError {
    fn from(value: CryptoError) -> Self {
        Self::Crypto(value)
    }
}

/// One atomic Dreaming commit: memory updates (or a digestion checkpoint)
/// plus an optional waking-self letter pair, validated and written together.
#[derive(Debug, Clone)]
pub struct DreamCommitRequest {
    pub character_uuid: Uuid,
    pub source_experience_id: Option<Uuid>,
    pub device_id: String,
    pub digested_event_ids: Vec<Uuid>,
    pub memory_events: Vec<EventEnvelope>,
    pub letter_summary: Option<String>,
    pub cancel: Arc<AtomicBool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DreamCommitOutcome {
    Committed(Vec<EventEnvelope>),
    AlreadyDigested,
    ConflictOrStale(String),
    Cancelled,
}
