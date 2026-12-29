//! `pioneer-hub-server` — HTTP/JSON API server, Liminal append-only JSONL event log,
//! disposable SQLite read projection, live machine probes, and Pioneer `0.1.0`/`0.1.1` seeder.

#[cfg(feature = "epic-filter")]
mod epic;
pub mod error;
pub mod event_log;
pub mod http;
pub mod live;
pub mod lock;
pub mod mutations;
pub mod projection;
pub mod seed;
pub mod sqlite_ffi;

pub use http::{HubState, embedded_router};
pub use lock::{HubLockGuard, HubLockOwner};
