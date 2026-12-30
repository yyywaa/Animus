//! Cache transports only, never authenticated stream state or authorization decisions.
use super::*;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use tokio::sync::Mutex;

type Slot = Arc<Mutex<Option<Connection>>>;

#[derive(Default)]
pub(super) struct Connections {
    peers: Mutex<HashMap<(EndpointId, EndpointId), Slot>>,
}

impl Connections {
    pub(super) async fn open(
        &self,
        ep: &Endpoint,
        store: &BridgeIdentityStore,
        addr: EndpointAddr,
    ) -> Result<(Connection, SendStream, RecvStream, SessionCipher, bool), String> {
        let slot = {
            let mut peers = self.peers.lock().await;
            peers.retain(|_, slot| {
                Arc::strong_count(slot) > 1
                    || slot.try_lock().map_or(true, |c| {
                        c.as_ref().is_some_and(|conn| conn.close_reason().is_none())
                    })
            });
            if peers.len() >= 16 && !peers.contains_key(&(ep.id(), addr.id)) {
                // Do not evict live streams when the cache is full.
                Slot::default()
            } else {
                peers.entry((ep.id(), addr.id)).or_default().clone()
            }
        };
        let mut cached = slot.lock().await;
        if let Some(conn) = cached.clone().filter(|c| c.close_reason().is_none()) {
            drop(cached);
            match run_client_pq_ake(&conn, store).await {
                Ok((send, recv, cipher, _, own)) => return Ok((conn, send, recv, cipher, own)),
                Err(e) if conn.close_reason().is_none() => return Err(e),
                Err(_) => {}
            }
            // Failure before writing the application request is safe to redial.
            cached = slot.lock().await;
            if let Some(new) = cached.clone().filter(|c| c.close_reason().is_none()) {
                drop(cached);
                let (send, recv, cipher, _, own) = run_client_pq_ake(&new, store).await?;
                return Ok((new, send, recv, cipher, own));
            }
        }
        let conn = tokio::time::timeout(HANDSHAKE_TIMEOUT, ep.connect(addr, ANIMUS_RPC_ALPN))
            .await
            .map_err(|_| "connect timed out")?
            .map_err(|e| format!("connect failed: {e:#}"))?;
        let (send, recv, cipher, multiplex, own) = run_client_pq_ake(&conn, store).await?;
        if multiplex {
            *cached = Some(conn.clone());
        }
        Ok((conn, send, recv, cipher, own))
    }
}
