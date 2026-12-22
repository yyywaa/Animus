//! Encrypted local SQLCipher event ledger, local key vault, owned-device bundle
//! transfer, encrypted sync wire adapters, and encrypted online snapshot backups.

pub mod archive;
mod backup;
pub mod handle;
pub mod paths;
mod schema;
pub mod sqlite;
pub mod sync;
pub mod types;
pub mod vault;

pub use handle::StoreHandle;
pub use paths::{DataPaths, resolve_root_from_env};
pub use sqlite::{SqliteStore, event_header_for_envelope, payload_event_type};
pub use sync::{
    CloudSyncClient, EncryptedEventWire, LeaseGuard, LeaseStatus, SyncRoundReport,
};
pub use types::{
    AppendOutcome, DreamCommitOutcome, DreamCommitRequest, EncryptedEventRecord,
    PendingExperienceSummary, ReencryptReport, StorageError, StoredEvent, SyncBatch, SyncState,
    SyncedAck,
};
pub use vault::{
    BundledCharacterDek, ENV_VAULT_KEY_FILE, ENV_VAULT_KEY_HEX, ImportedBundleSummary,
    KEYCHAIN_SERVICE, KekProvider, KeyFileBackend, LocalVault, OsKeychainBackend,
    OwnedDeviceBundle, VaultUnlockMode, WrappedUserKey,
};
