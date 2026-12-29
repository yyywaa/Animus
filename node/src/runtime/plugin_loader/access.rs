//! Principals are character UUIDs. Account names and local credential keys are
//! deliberately not used to identify the subject of a grant.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Subject {
    Account(String),
    Device(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Grants(pub BTreeMap<Uuid, BTreeSet<String>>);

impl Grants {
    pub fn allows(&self, actor: Uuid, operation: &str) -> bool {
        self.0.get(&actor).is_some_and(|ops| ops.contains(operation))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: String,
    pub label: String,
    pub devices: BTreeSet<String>,
    #[serde(default)]
    pub grants: Grants,
}

impl Account {
    pub fn subject(&self) -> Subject {
        Subject::Account(self.id.clone())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    pub account: Account,
    pub local_account_id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Access {
    pub accounts: Vec<Binding>,
    pub device_grants: Grants,
}
