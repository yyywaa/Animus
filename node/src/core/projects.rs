use super::{CoreError, EventEnvelope, EventPayload};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Item {
    Experience { id: Uuid },
    Job { id: Uuid },
    File { relative: String },
    Todo { text: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Change {
    Create { name: String, brief: String },
    Link { project: Uuid, item: Item },
    Unlink { project: Uuid, link: Uuid },
    Finish { project: Uuid, link: Uuid },
    Archive { project: Uuid },
}

impl Change {
    pub fn validate(&self) -> Result<(), CoreError> {
        let valid = match self {
            Change::Create { name, brief } => {
                !name.trim().is_empty() && name.len() <= 256 && brief.len() <= 4096
            }
            Change::Link {
                item: Item::Todo { text },
                ..
            } => !text.trim().is_empty() && text.len() <= 2048,
            Change::Link {
                item: Item::File { relative },
                ..
            } => {
                relative.len() <= 2048
                    && !relative.contains(['\\', ':', '\0'])
                    && relative.split('/').all(|s| !matches!(s, "" | "." | ".."))
            }
            _ => true,
        };
        if valid {
            Ok(())
        } else {
            Err(CoreError::EmptyField("invalid project metadata"))
        }
    }
}

#[derive(Serialize)]
pub struct Project {
    pub id: Uuid,
    pub name: String,
    pub brief: String,
    pub items: BTreeMap<Uuid, Item>,
    pub finished: BTreeSet<Uuid>,
}

pub fn fold(character: &str, events: &[EventEnvelope]) -> BTreeMap<Uuid, Project> {
    let mut out = BTreeMap::new();
    let mut removed = BTreeSet::new();
    let mut archived = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for e in events.iter().filter(|e| e.character_id == character) {
        let EventPayload::Project { change } = &e.payload else {
            continue;
        };
        if !seen.insert(e.event_id) {
            continue;
        }
        match change {
            Change::Create { name, brief } => {
                out.insert(
                    e.event_id,
                    Project {
                        id: e.event_id,
                        name: name.clone(),
                        brief: brief.clone(),
                        items: BTreeMap::new(),
                        finished: BTreeSet::new(),
                    },
                );
            }
            Change::Link { project, item } => {
                if let Some(p) = out.get_mut(project) {
                    p.items.insert(e.event_id, item.clone());
                }
            }
            Change::Unlink { project, link } => {
                removed.insert((*project, *link));
            }
            Change::Finish { project, link } => {
                if let Some(p) = out.get_mut(project) {
                    p.finished.insert(*link);
                }
            }
            Change::Archive { project } => {
                archived.insert(*project);
            }
        }
    }
    out.retain(|id, _| !archived.contains(id));
    for (id, link) in removed {
        if let Some(p) = out.get_mut(&id) {
            p.items.remove(&link);
            p.finished.remove(&link);
        }
    }
    out
}
