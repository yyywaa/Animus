-- Animus Cloudflare D1 v2 end-to-end encrypted ghost ledger, per-slot optimistic
-- concurrency, plaintext owner-signed authorization claims, and exclusive task leases.
-- Zero plaintext conversation, memory, or policy body payloads may enter D1.

DROP TABLE IF EXISTS cloud_events;
DROP TABLE IF EXISTS memory_revisions;
DROP TABLE IF EXISTS resolved_conflicts;
DROP TABLE IF EXISTS task_leases;

CREATE TABLE IF NOT EXISTS cloud_events (
    cloud_seq            INTEGER PRIMARY KEY AUTOINCREMENT,
    event_id             TEXT    NOT NULL UNIQUE,
    character_uuid       TEXT    NOT NULL,
    channel              TEXT    NOT NULL CHECK (channel IN ('priority', 'stream')),
    event_type           TEXT    NOT NULL,
    experience_id        TEXT,
    slot_key             TEXT,
    base_revision        INTEGER,
    resolves_conflict_id TEXT,
    occurred_at          INTEGER NOT NULL,
    source_device_id     TEXT    NOT NULL,
    dek_version          INTEGER NOT NULL,
    payload_enc          BLOB    NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_cloud_events_char_channel_seq
    ON cloud_events (character_uuid, channel, cloud_seq);

CREATE INDEX IF NOT EXISTS idx_cloud_events_char_seq
    ON cloud_events (character_uuid, cloud_seq);

CREATE INDEX IF NOT EXISTS idx_cloud_events_exp_stream
    ON cloud_events (character_uuid, experience_id, channel, cloud_seq);

CREATE TABLE IF NOT EXISTS memory_revisions (
    character_uuid   TEXT    NOT NULL,
    slot_key         TEXT    NOT NULL,
    current_revision INTEGER NOT NULL,
    PRIMARY KEY (character_uuid, slot_key)
);

CREATE TABLE IF NOT EXISTS character_policy_revisions (
    character_uuid   TEXT    PRIMARY KEY,
    current_revision INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS character_owners (
    character_uuid        TEXT    PRIMARY KEY,
    owner_user_id         TEXT    NOT NULL,
    owner_public_key_json TEXT    NOT NULL,
    updated_at            INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS character_auth_claims (
    character_uuid     TEXT    PRIMARY KEY,
    policy_revision    INTEGER NOT NULL,
    active_dek_version INTEGER NOT NULL,
    owner_user_id      TEXT    NOT NULL,
    sync_device_ids    TEXT    NOT NULL,
    claim_json         TEXT    NOT NULL,
    issued_at          INTEGER NOT NULL,
    expires_at         INTEGER,
    updated_at         INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS device_delegations (
    user_id            TEXT    NOT NULL,
    device_id          TEXT    NOT NULL,
    tier               TEXT    NOT NULL,
    device_sig_pk_json TEXT    NOT NULL,
    delegation_json    TEXT    NOT NULL,
    issued_at          INTEGER NOT NULL,
    expires_at         INTEGER,
    updated_at         INTEGER NOT NULL,
    PRIMARY KEY (user_id, device_id)
);

-- Guarantees every conflict_id can be legitimately resolved at most once.
CREATE TABLE IF NOT EXISTS resolved_conflicts (
    conflict_event_id    TEXT    PRIMARY KEY,
    resolved_by_event_id TEXT    NOT NULL,
    resolved_at          INTEGER NOT NULL
);

-- Lightweight expiring leases for globally exclusive background tasks (Dreaming / Heartbeat).
CREATE TABLE IF NOT EXISTS task_leases (
    lease_key        TEXT    PRIMARY KEY,
    character_uuid   TEXT    NOT NULL,
    holder_device_id TEXT    NOT NULL,
    expires_at       INTEGER NOT NULL
);
