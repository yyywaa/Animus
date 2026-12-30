use std::collections::BTreeMap;

use serde_json::Value;

use super::{OAuthSpec, OAuthTokenRecord};

const MAX_EVENT_LINE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum QrEvent {
    Stage {
        stage: String,
        message: Option<String>,
    },
    Qr {
        url: String,
        expires_in: Option<u64>,
    },
    Done {
        access_token: String,
        metadata: BTreeMap<String, String>,
        secrets: BTreeMap<String, String>,
    },
    Error {
        error: String,
    },
}

pub(super) fn parse_qr_event(line: &str) -> Result<Option<QrEvent>, String> {
    let line = line.trim();
    if line.is_empty() {
        return Ok(None);
    }
    if line.len() > MAX_EVENT_LINE_BYTES {
        return Err("QQ login event too large".to_string());
    }
    let value: Value =
        serde_json::from_str(line).map_err(|_| "Invalid QQ login event".to_string())?;
    let kind = value
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| "Invalid QQ login event".to_string())?;
    match kind {
        "stage" => {
            let stage = value
                .get("stage")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Invalid QQ login event".to_string())?
                .to_string();
            let message = value
                .get("message")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            Ok(Some(QrEvent::Stage { stage, message }))
        }
        "qr" => {
            let url = value
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Invalid QQ login event".to_string())?
                .to_string();
            let expires_in = value.get("expires_in").and_then(Value::as_u64);
            Ok(Some(QrEvent::Qr { url, expires_in }))
        }
        "done" => {
            let access_token = value
                .get("access_token")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_default();
            let metadata = parse_string_map(value.get("metadata"))?;
            let secrets = parse_string_map(value.get("secrets"))?;
            Ok(Some(QrEvent::Done {
                access_token,
                metadata,
                secrets,
            }))
        }
        "error" => {
            let error = value
                .get("error")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "Invalid QQ login event".to_string())?
                .to_string();
            Ok(Some(QrEvent::Error { error }))
        }
        _ => Ok(None),
    }
}

fn parse_string_map(value: Option<&Value>) -> Result<BTreeMap<String, String>, String> {
    match value {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|_| "Invalid QQ login event".to_string()),
    }
}

pub(super) fn resolve_qr_fields(
    spec: &OAuthSpec,
    provided: &BTreeMap<String, String>,
    existing: Option<&OAuthTokenRecord>,
) -> Result<BTreeMap<String, String>, String> {
    // A new destination or account must never inherit another signer's credentials.
    let existing = existing.filter(|record| {
        ["uin", "sign_api_url", "sign_mode"].iter().all(|key| {
            provided.get(*key).is_none_or(|value| {
                record.secrets.get(*key).or_else(|| record.metadata.get(*key))
                    .is_some_and(|saved| saved == value.trim())
            })
        })
    });
    let mut resolved = BTreeMap::new();
    for field in &spec.fields {
        let provided_value = provided
            .get(&field.key)
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        let existing_value = existing.and_then(|record| {
            record
                .secrets
                .get(&field.key)
                .or_else(|| record.metadata.get(&field.key))
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
        });
        if let Some(value) = provided_value.or(existing_value) {
            resolved.insert(field.key.clone(), value.to_string());
        }
        if field.required && !resolved.contains_key(&field.key) {
            return Err(format!("Missing required credential field `{}`", field.key));
        }
    }
    Ok(resolved)
}

pub(super) fn token_record_from_done(
    spec: &OAuthSpec,
    event: QrEvent,
) -> Result<OAuthTokenRecord, String> {
    let QrEvent::Done {
        access_token,
        mut metadata,
        secrets,
    } = event
    else {
        return Err("Invalid QQ login event".to_string());
    };
    let access_token = access_token.trim().to_string();
    if access_token.is_empty() {
        return Err("Missing Milky access token".to_string());
    }
    if metadata
        .get("endpoint")
        .map(|s| s.trim().is_empty())
        .unwrap_or(true)
    {
        return Err("Missing Milky endpoint".to_string());
    }
    if !metadata.contains_key("account_hint")
        && let Some(uin) = metadata.get("uin").cloned()
        && !uin.trim().is_empty()
    {
        metadata.insert("account_hint".to_string(), uin);
    }
    Ok(OAuthTokenRecord {
        access_token,
        refresh_token: None,
        id_token: None,
        token_type: "Bearer".to_string(),
        expires_at: None,
        granted_scopes: Vec::new(),
        metadata,
        secrets,
        profile_id: spec.profile_id.clone(),
        is_default: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn empty_token_record() -> OAuthTokenRecord {
        OAuthTokenRecord {
            access_token: String::new(),
            refresh_token: None,
            id_token: None,
            token_type: "Bearer".to_string(),
            expires_at: None,
            granted_scopes: Vec::new(),
            metadata: BTreeMap::new(),
            secrets: BTreeMap::new(),
            profile_id: None,
            is_default: false,
        }
    }

    #[test]
    fn parses_supported_events_and_ignores_unknown_types() {
        assert!(matches!(parse_qr_event(r#"{"type":"stage","stage":"waiting_scan"}"#).unwrap(),
            Some(QrEvent::Stage { stage, .. }) if stage == "waiting_scan"));
        assert!(matches!(parse_qr_event(r#"{"type":"qr","url":"https://example.test/qr"}"#).unwrap(),
            Some(QrEvent::Qr { url, .. }) if url == "https://example.test/qr"));
        assert!(parse_qr_event(r#"{"type":"unknown"}"#).unwrap().is_none());
        assert!(parse_qr_event("not json").is_err());
    }

    #[test]
    fn resolves_fields_with_saved_values_and_overrides() {
        let spec: OAuthSpec = serde_json::from_value(json!({
            "kind": "qr", "provider_label": "QQ", "flow": "qr",
            "fields": [
                {"key": "uin", "label": "QQ 号", "type": "string", "required": true},
                {"key": "sign_token", "label": "签名 Token", "type": "secret", "required": true}
            ]
        })).unwrap();
        let existing = OAuthTokenRecord {
            metadata: [("uin".into(), "10001".into())].into(),
            secrets: [("sign_token".into(), "old".into())].into(),
            ..empty_token_record()
        };
        let resolved = resolve_qr_fields(&spec, &BTreeMap::new(), Some(&existing)).unwrap();
        assert_eq!(resolved["uin"], "10001");
        assert_eq!(resolved["sign_token"], "old");
        for key in ["uin", "sign_api_url", "sign_mode"] {
            let changed = BTreeMap::from([(key.to_string(), "changed".to_string())]);
            assert!(resolve_qr_fields(&spec, &changed, Some(&existing)).is_err(),
                "must never reuse a saved token when {key} changes");
        }
        let overridden = resolve_qr_fields(
            &spec,
            &BTreeMap::from([("sign_token".into(), "new".into())]),
            Some(&existing),
        )
        .unwrap();
        assert_eq!(overridden["sign_token"], "new");
        assert!(resolve_qr_fields(&spec, &BTreeMap::new(), None)
            .unwrap_err()
            .contains("uin"));
    }

    #[test]
    fn builds_record_from_done_and_rejects_incomplete_events() {
        let spec: OAuthSpec = serde_json::from_value(json!({
            "kind": "qr", "provider_label": "QQ", "flow": "qr", "fields": []
        }))
        .unwrap();
        let record = token_record_from_done(
            &spec,
            QrEvent::Done {
                access_token: "milky".into(),
                metadata: [
                    ("endpoint".into(), "http://127.0.0.1:3000".into()),
                    ("uin".into(), "10001".into()),
                ]
                .into(),
                secrets: [("sign_token".into(), "sign".into())].into(),
            },
        )
        .unwrap();
        assert_eq!(record.access_token, "milky");
        assert_eq!(record.metadata["account_hint"], "10001");
        assert!(token_record_from_done(
            &spec,
            QrEvent::Done {
                access_token: String::new(),
                metadata: BTreeMap::new(),
                secrets: BTreeMap::new(),
            }
        )
        .is_err());
    }
}
