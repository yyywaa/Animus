//! Embedded Iroh P2P transport (`animus/rpc/2`) with 3-message PQ-AKE,
//! `SessionCipher` frame encryption, trusted user book, and bilateral territory trust.

pub mod identity;
pub mod join;
pub mod node;
pub mod protocol;
pub mod router;
pub mod territory;
pub mod users;

pub use animus_crypto::PeerScope;
pub use identity::{
    P2pNodeIdentity, bootstrap_owner_trust, load_device_delegation, load_or_create_node_identity,
    load_or_create_secret_key, save_device_delegation_atomic,
};
pub use join::{run_adopt_delegation_cli, run_join_cli};
pub use node::{CallerIdentity, ClientRpcHandler, IncomingNotification, P2pNode};
pub use protocol::{
    ANIMUS_PAIR_ALPN, ANIMUS_RPC_ALPN, MAX_RPC_BYTES, PairRequest, PairResponse, RpcRequest,
    RpcResponse, ServerHandshakeMessage, participants_update_signing_bytes,
    policy_update_signing_bytes, read_frame, read_frame_opt, write_frame,
};
pub use router::{
    CORE_P2P_PLUGIN_ID, IrohRemoteRouter, attach_p2p_routing, register_plugin_discover_tool,
};
pub use territory::{
    AuthResult, CharacterTarget, ConfirmedPairingBundle, KnownDeviceRecord, PairingCandidate,
    TerritoryInboundRule, TerritoryPolicyStore,
};
pub use users::{TrustedUserRecord, TrustedUserStore};
