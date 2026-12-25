-- Owners of independent channel / owner-phone encrypted streams. These streams
-- are authorized by an owner's full_territory DeviceDelegation rather than a
-- per-device character_auth_claims.sync_device_ids whitelist.
CREATE TABLE IF NOT EXISTS phone_channel_owners (
    channel_uuid  TEXT PRIMARY KEY,
    owner_user_id TEXT NOT NULL,
    created_at    INTEGER NOT NULL
);
