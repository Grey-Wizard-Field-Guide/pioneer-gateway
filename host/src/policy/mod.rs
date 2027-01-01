//! Gateway Policy Engine:
//! - `shell_lexer.rs`: Deterministic 3-tier POSIX shell command-structure lexer.
//! - `boundary.rs`: Single-`SessionAccessModel` classifier + Services-aware localhost + 5-category ceiling.
//! - `triager.rs`: Pluggable `RiskTriager` seam + `BoundaryTriager` (`0.1.0` default).
//! - `break_glass.rs`: Gateway-native host execution (`sudo`) with volatile password zeroization.

pub mod boundary;
pub mod break_glass;
pub mod shell_lexer;
pub mod triager;

pub use boundary::{
    ActionKind, BoundaryOptions, ClassifiedAction, ProtectedBoundaryConfig, ServicePorts,
    classify_action_full,
};
#[cfg(test)]
pub use boundary::classify_action;
pub use break_glass::{
    BreakGlassOutput, ZeroizingSecret, invalidate_sudo_timestamp_sync, run_host_break_glass,
    run_host_break_glass_cancellable, take_host_auth_secret, zeroize_string,
};
pub use triager::{BoundaryTriager, RiskTriager, TriageContext, TriageDecision};
