use super::*;
use crate::storage::sqlite::ledger::{Package, Signed};

impl CloudSyncClient {
    async fn ledger_request(
        &self,
        cid: Uuid,
        path: &str,
        body: Option<Vec<u8>>,
    ) -> Result<reqwest::Response, String> {
        let url = format!("{}{path}", self.base_url);
        let req = if let Some(data) = body {
            let req = self
                .http
                .post(url)
                .header("content-type", "application/json")
                .body(data.clone());
            self.apply_auth_headers(req, "POST", path, Some(cid), &data)?
        } else {
            self.apply_auth_headers(self.http.get(url), "GET", path, Some(cid), &[])?
        };
        req.send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.to_string())
    }
    pub(crate) async fn upload_ledger(&self, p: &Package) -> Result<(), String> {
        let cid = p.signed.manifest.character_uuid;
        for (part, data) in [("archive", &p.archive), ("snapshot", &p.snapshot)] {
            let mut body = serde_json::to_value(&p.signed).map_err(|e| e.to_string())?;
            body["data"] = B64.encode(data).into();
            self.ledger_request(
                cid,
                &format!("/api/v1/ledger/compact?part={part}"),
                Some(serde_json::to_vec(&body).map_err(|e| e.to_string())?),
            )
            .await?;
        }
        self.ledger_request(
            cid,
            "/api/v1/ledger/compact",
            Some(serde_json::to_vec(&p.signed).map_err(|e| e.to_string())?),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn drain_ledger(
        &self,
        store: &StoreHandle,
        signed: &Signed,
    ) -> Result<bool, String> {
        let cid = signed.manifest.character_uuid;
        for _ in 0..3 {
            let result: serde_json::Value = self
                .ledger_request(
                    cid,
                    "/api/v1/ledger/compact?part=delete",
                    Some(serde_json::to_vec(signed).map_err(|e| e.to_string())?),
                )
                .await?
                .json()
                .await
                .map_err(|e| e.to_string())?;
            if let Some(size) = result["size_after"].as_u64() {
                store
                    .d1_bytes
                    .store(size, std::sync::atomic::Ordering::Relaxed);
            }
            if result["more"] == false {
                return Ok(true);
            }
            if result["deleted"] == 0 {
                return Ok(false);
            }
        }
        Ok(false)
    }

    pub(crate) async fn resume_ledger(
        &self,
        store: &StoreHandle,
        cid: Uuid,
    ) -> Result<bool, String> {
        let cut = store.ledger_cutoff(cid).await.map_err(|e| e.to_string())?;
        if cut == 0 {
            return Ok(true);
        }
        let signed: Signed = self
            .ledger_request(cid, "/api/v1/ledger/snapshot", None)
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        if signed.manifest.character_uuid != cid || signed.manifest.cutoff_cloud_seq != cut {
            return Err("sync the latest ledger before compacting".into());
        }
        let vault = store.vault().await.map_err(|e| e.to_string())?;
        {
            let v = vault.read().map_err(|_| "vault lock")?;
            let k = v.user_signing_key().ok_or("owner required")?;
            signed
                .manifest
                .verify(k.verify_key(), &signed.owner_sig)
                .map_err(|e| e.to_string())?;
        }
        self.drain_ledger(store, &signed).await
    }
    pub(super) async fn fetch_ledger(
        &self,
        store: &StoreHandle,
        cid: Uuid,
        cut: u64,
    ) -> Result<(), String> {
        let signed: Signed = self
            .ledger_request(cid, "/api/v1/ledger/snapshot", None)
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
        let user = animus_crypto::compute_user_id(&signed.owner_pk);
        if self
            .pqc_auth
            .as_ref()
            .is_none_or(|auth| auth.delegation.user_id != user)
        {
            return Err("snapshot owner is not the delegated user".into());
        }
        if signed.manifest.character_uuid != cid || signed.manifest.cutoff_cloud_seq != cut {
            return Err("snapshot changed during sync".into());
        }
        let snapshot = self
            .ledger_request(cid, "/api/v1/ledger/snapshot?part=snapshot", None)
            .await?
            .bytes()
            .await
            .map_err(|e| e.to_string())?
            .to_vec();
        let archive = self
            .ledger_request(cid, "/api/v1/ledger/snapshot?part=archive", None)
            .await?
            .bytes()
            .await
            .map_err(|e| e.to_string())?
            .to_vec();
        store
            .adopt_ledger(
                Package {
                    signed,
                    snapshot,
                    archive,
                },
                false,
            )
            .await
            .map_err(|e| e.to_string())
    }
}
