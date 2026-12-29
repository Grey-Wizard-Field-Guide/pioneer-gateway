//! Opaque typed string identifiers for Pioneer Hub's canonical entities.

use serde::{Deserialize, Serialize};
use std::borrow::Borrow;
use std::fmt;

macro_rules! define_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Create a new identifier from any string-like value.
            pub fn new(id: impl Into<String>) -> Self {
                Self(id.into())
            }

            /// Borrow the underlying string slice.
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// Returns `true` if the underlying identifier string is empty.
            pub fn is_empty(&self) -> bool {
                self.0.is_empty()
            }

            /// Consume the wrapper and return the owned `String`.
            pub fn into_inner(self) -> String {
                self.0
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }

        impl Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

define_id!(
    /// Top-level isolation and filter axis (e.g. `pioneer`, `studio`).
    ProjectId
);
define_id!(
    /// Shipping container identifier (e.g. `0.1.0`, `0.1.1`, `0.2`, `later`).
    ReleaseId
);
define_id!(
    /// Architectural component identifier (e.g. `editor-gateway`, `memory-service`).
    ComponentId
);
define_id!(
    /// Strategic capability spanning one or more releases.
    EpicId
);
define_id!(
    /// Human-facing unit of value intersecting Epic, Release, and Components.
    StoryId
);
define_id!(
    /// Single-session execution unit under one Story.
    TaskId
);
define_id!(
    /// Owner "Your Turn" decision identifier.
    DecisionId
);
define_id!(
    /// Plan, Spec, Architecture, or Reference document identifier.
    DocId
);
define_id!(
    /// Typed attachment (screenshot, mockup, diagram, artifact) identifier.
    AssetId
);

/// Discriminator naming one of the 9 canonical entity kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Project,
    Release,
    Component,
    Epic,
    Story,
    Task,
    Decision,
    Doc,
    Asset,
}

impl fmt::Display for EntityKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Project => "project",
            Self::Release => "release",
            Self::Component => "component",
            Self::Epic => "epic",
            Self::Story => "story",
            Self::Task => "task",
            Self::Decision => "decision",
            Self::Doc => "doc",
            Self::Asset => "asset",
        };
        f.write_str(s)
    }
}
