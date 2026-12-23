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

    pub(super) async fn fetch_ledger(&self, store: &StoreHandle, cid: Uuid, cut: u64) -> Result<(), String> {
        let signed: Signed = self
            .ledger_request(cid, "/api/v1/ledger/snapshot", None)
            .await?
            .json()
            .await
            .map_err(|e| e.to_string())?;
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
