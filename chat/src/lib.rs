//! The agent chat, as Dioxus components.
//!
//! The crate edge: the public components below and their props, the data they consume
//! ([`model::SessionLog`] fed with ACP `SessionUpdate`s, the host's `Registry` and `Sessions`) and
//! what they emit ([`model::ChatIntent`]). No component reaches a socket or a file; the mount
//! (this crate's `main.rs` for the standalone page, Pioneer's widget layer later) owns the
//! connection and feeds the props.

pub mod agents;
pub mod attach;
pub mod components;
pub mod copies;
pub mod dictation;
pub mod dictation_queue;
pub mod field_dictation;
pub mod drafts;
pub mod esc;
pub mod features;
pub mod fenwick;
pub mod folds;
pub mod heat;
pub mod lanegraph;
pub mod lanes;
pub mod clock;
pub mod link;
pub mod safeshare;
pub mod stream_batch;
pub mod links;
pub mod markdown;
pub mod model;
pub mod palettes;
pub mod panedrag;
pub mod panelock;
pub mod perms;
pub mod prefs;
pub mod treelines;
pub mod visualize;
pub mod workspace;

pub use components::{
    AgentIcon, ChatPage, Composer, MessageRow, NewSessionPicker, SessionRail,
    Thread, TopStatus, UniversalDictationOverlay, VoiceTextArea, VoiceTextInput,
};
pub use model::{ChatIntent, LinkState, Row, SessionLog, ToolLine, TurnState};
pub use wire;
