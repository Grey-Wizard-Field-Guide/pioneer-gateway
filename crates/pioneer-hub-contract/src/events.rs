//! Liminal-shaped append-only event log records (`node`, `edge`, `end`).
//!
//! Each `EventRecord` serializes as a single flat JSON object suitable for
//! rotating JSONL segments (`events-0001.jsonl`) and clean replay into either
//! SQLite (v1) or Pioneer 0.2's SLFS / Memory Store.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::SCHEMA_VERSION;
use crate::entities::{ExtraMap, Timestamp};
use crate::ids::EntityKind;

/// Typed edge relation connecting two entities in the event log.
///
/// Known variants serialize to canonical `snake_case` strings; any unrecognized
/// string deserializes losslessly into `Relation::Custom(String)` so older
/// readers stay forward-compatible with newer event logs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Relation {
    BelongsTo,
    InRelease,
    Touches,
    DependsOn,
    AttachedTo,
    Supersedes,
    Grounds,
    Custom(String),
}

impl Relation {
    /// Canonical string representation stored in the event log.
    pub fn as_str(&self) -> &str {
        match self {
            Self::BelongsTo => "belongs_to",
            Self::InRelease => "in_release",
            Self::Touches => "touches",
            Self::DependsOn => "depends_on",
            Self::AttachedTo => "attached_to",
            Self::Supersedes => "supersedes",
            Self::Grounds => "grounds",
            Self::Custom(s) => s.as_str(),
        }
    }

    /// Parse from a wire string, mapping unknown values to `Relation::Custom`.
    pub fn from_wire(s: &str) -> Self {
        match s {
            "belongs_to" => Self::BelongsTo,
            "in_release" => Self::InRelease,
            "touches" => Self::Touches,
            "depends_on" => Self::DependsOn,
            "attached_to" => Self::AttachedTo,
            "supersedes" => Self::Supersedes,
            "grounds" => Self::Grounds,
            other => Self::Custom(other.to_owned()),
        }
    }
}

impl fmt::Display for Relation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for Relation {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Relation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        Ok(Self::from_wire(&raw))
    }
}

/// Event log payload variants (nodes, edges, and edge retirements).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EventPayload {
    /// Create or update an entity node.
    Node {
        id: String,
        kind: EntityKind,
        data: serde_json::Value,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        extra: ExtraMap,
    },
    /// Assert a directed typed edge between two entities.
    Edge {
        src: String,
        relation: Relation,
        dst: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        meta: Option<serde_json::Value>,
    },
    /// Retire a previously asserted edge without erasing history.
    End {
        src: String,
        relation: Relation,
        dst: String,
    },
}

/// One append-only record in a project's event log (`events-XXXX.jsonl`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventRecord {
    pub schema_version: u32,
    pub seq: u64,
    pub ts: Timestamp,
    pub by: String,
    #[serde(flatten)]
    pub payload: EventPayload,
}

impl EventRecord {
    /// Construct a `node` event stamped with `SCHEMA_VERSION`.
    pub fn node(
        seq: u64,
        ts: impl Into<Timestamp>,
        by: impl Into<String>,
        id: impl Into<String>,
        kind: EntityKind,
        data: serde_json::Value,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            seq,
            ts: ts.into(),
            by: by.into(),
            payload: EventPayload::Node {
                id: id.into(),
                kind,
                data,
                extra: BTreeMap::new(),
            },
        }
    }

    /// Construct a `node` event by serializing a strongly typed entity.
    pub fn from_entity<T: Serialize>(
        seq: u64,
        ts: impl Into<Timestamp>,
        by: impl Into<String>,
        id: impl Into<String>,
        kind: EntityKind,
        entity: &T,
    ) -> Result<Self, serde_json::Error> {
        let data = serde_json::to_value(entity)?;
        Ok(Self::node(seq, ts, by, id, kind, data))
    }

    /// Construct an `edge` event stamped with `SCHEMA_VERSION`.
    pub fn edge(
        seq: u64,
        ts: impl Into<Timestamp>,
        by: impl Into<String>,
        src: impl Into<String>,
        relation: Relation,
        dst: impl Into<String>,
        meta: Option<serde_json::Value>,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            seq,
            ts: ts.into(),
            by: by.into(),
            payload: EventPayload::Edge {
                src: src.into(),
                relation,
                dst: dst.into(),
                meta,
            },
        }
    }

    /// Construct an `end` event stamped with `SCHEMA_VERSION`.
    pub fn end(
        seq: u64,
        ts: impl Into<Timestamp>,
        by: impl Into<String>,
        src: impl Into<String>,
        relation: Relation,
        dst: impl Into<String>,
    ) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            seq,
            ts: ts.into(),
            by: by.into(),
            payload: EventPayload::End {
                src: src.into(),
                relation,
                dst: dst.into(),
            },
        }
    }
}
