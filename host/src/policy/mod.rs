//! Gateway Policy Engine:
//! - `shell_lexer.rs`: Deterministic 3-tier POSIX shell command-structure lexer.
//! - `boundary.rs`: Single-`SessionAccessModel` classifier + Services-aware localhost + 5-category ceiling.
//! - `triager.rs`: Pluggable `RiskTriager` seam + `BoundaryTriager` (`0.1.0` default).
//! - `break_glass.rs`: Gateway-native host execution (`sudo`) with volatile password zeroization.

pub mod boundary;
pub mod break_glass;
pub mod shell_lexer;
pub mod triager;

pub use boundary::{ActionKind, ClassifiedAction, ServicePorts, classify_action};
pub use break_glass::{BreakGlassOutput, run_host_break_glass, take_host_auth_secret, zeroize_string};
pub use triager::{BoundaryTriager, RiskTriager, TriageContext, TriageDecision};
