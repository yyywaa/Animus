#![forbid(unsafe_code)]

// Lets crate-internal unit tests share the integration-test fixtures (`tests/common`).
extern crate self as animus_node;

pub mod core;
pub mod network;
pub mod runtime;
pub mod storage;

/// Temporary mechanical bridge for non-core modules still passing string
/// `character_id` before Tasks 3–7 migrate storage/runtime/network to `Uuid`.
pub(crate) fn legacy_character_uuid(id: &str) -> uuid::Uuid {
    uuid::Uuid::parse_str(id).unwrap_or_else(|_| {
        let mut bytes = [0u8; 16];
        for (idx, b) in id.as_bytes().iter().enumerate() {
            bytes[idx % 16] ^= *b;
        }
        bytes[15] |= 1;
        uuid::Uuid::from_bytes(bytes)
    })
}
