//! A source of read-only conversations that is not an agent ("Bespoke agent code, reviewed", rows B8 to B10): it is
//! never started and never offered in New chat; its conversations are listed in Recent and open read-only. Each one is
//! declared by its own crate (`[package.metadata.source]`) and listed with the agents in the generated crate `agents`
//! (`agents::SOURCES`), so the Gateway and the page ask its entry and never name it (Zed's own agent's threads,
//! `zed-threads`).

use std::path::Path;

use crate::{
    Look,
    machine::Found,
    types::{AgentKind, HistoryEvent},
};

/// One read-only source, as its crate declares it.
pub struct SourceDef {
    /// Its rows' source in Recent ([`Found::source`]), and the start of their ids (`<key>:<its own id>`).
    pub key: &'static str,
    /// The kind its rows are drawn as.
    pub kind: AgentKind,
    /// Its name where a row says where it came from (Open…).
    pub name: &'static str,
    /// What Recent calls one of its rows.
    pub called: &'static str,
    /// How it is drawn (sent to the page).
    pub look: &'static Look,
    /// The apps it names that run agents: a part of a command line and the app it names. "Live in …" of every agent's
    /// conversations asks these before the agent's own words ([`crate::Procs::apps`]).
    pub apps: &'static [(&'static str, &'static str)],
    /// Its rows in the home folder (the first path), from a copy (the scratch folder, the last), when they changed since
    /// the stamp it kept; the rows, kept by the caller between scans, are then replaced. Nothing of it is written.
    pub scan: fn(&Path, &mut Option<i64>, &mut Vec<Found>, &Path),
    /// One of its rows as numbered events the thread draws (the home folder, then the scratch folder).
    pub read_only: fn(&Found, &Path, &Path) -> Vec<HistoryEvent>,
}
