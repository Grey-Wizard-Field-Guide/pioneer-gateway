//! Step 8's shadow diff (`agent-acp-first`): the file readers against the real adapters over ACP, on the same copy of
//! a home. Not run by `cargo test` (it starts the real adapters through `npx`); run it on a copy made by
//! `checks/acp_shadow_home.py`, never on a real home (a `session/load` writes into the chat's own record):
//!
//!     python3 checks/acp_shadow_home.py /tmp/shadow && echo '{"OPENAI_API_KEY":"sk-not-a-key"}' > /tmp/shadow/.codex/auth.json
//!     ACP_SHADOW_HOME=/tmp/shadow cargo test -p host --test acp_shadow -- --ignored --nocapture
//!
//! (codex-acp answers `session/list` only when signed in; a made-up API key is enough to list and load, and nothing
//! is sent to a model.) The person's own `claude` and `codex` are found with `mise which`, else on PATH, or named by
//! `ACP_SHADOW_CLAUDE` / `ACP_SHADOW_CODEX`.
//!
//! For Claude Code and Codex, Recent's rows: the file reader's scan, and the same through the seam once the agent has
//! listed over ACP (`agent::acp::rows`), compared by id (only in one, and each field that differs). Then each
//! conversation's history (`ACP_SHADOW_HISTORY` per agent, default 3): the file reader's events from the start against
//! the adapter's `session/load` replay, each turned into the kinds the thread draws (a person's message, a reply,
//! thinking, a tool call, a plan, ...), consecutive chunks joined. The report goes to `target/acp_shadow.json`.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use agent_slots::{AgentDef, Home, SourceCache, history, machine::Found, mirror::Ev};
use host::agent::acp;
use serde_json::{Value, json};

fn program(name: &str, var: &str) -> String {
    if let Ok(p) = std::env::var(var) {
        return p;
    }
    let out = std::process::Command::new("mise").args(["which", name]).output().ok().filter(|o| o.status.success());
    out.map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_else(|| name.to_owned())
}

/// The adapter as the Gateway starts it, on the copy: its folder variable and `HOME` the copy's, npm's cache the
/// person's own (no download), the person's own agent handed over as the Gateway hands it.
fn started(def: &AgentDef, copy: &Path) -> (Vec<String>, Vec<(String, String)>) {
    let argv = (def.launch.argv)(Path::new("/"));
    let own = def.own.as_ref().unwrap();
    let real_home = std::env::var("HOME").unwrap();
    let mut env = vec![
        ("HOME".to_owned(), copy.display().to_string()),
        ("npm_config_cache".to_owned(), format!("{real_home}/.npm")),
        ("CLAUDE_CONFIG_DIR".to_owned(), copy.join(".claude").display().to_string()),
        ("CODEX_HOME".to_owned(), copy.join(".codex").display().to_string()),
    ];
    if let agent_slots::own::Hand::Env(var) = own.hand {
        let p = program(own.program, if own.program == "claude" { "ACP_SHADOW_CLAUDE" } else { "ACP_SHADOW_CODEX" });
        env.push((var.to_owned(), p));
    }
    env.extend(own.extra_env.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    (argv, env)
}

/// One update as the thread draws it: its kind and its words (a tool call's title).
fn drawn(u: &Value) -> Option<(String, String)> {
    let kind = u.get("sessionUpdate")?.as_str()?;
    let words = |v: &Value| v.pointer("/content/text").and_then(Value::as_str).unwrap_or("").to_owned();
    Some(match kind {
        "user_message_chunk" => ("person".into(), words(u)),
        "agent_message_chunk" => ("reply".into(), words(u)),
        "agent_thought_chunk" => ("thinking".into(), words(u)),
        "tool_call" => ("tool call".into(), u.get("title").and_then(Value::as_str).unwrap_or("").to_owned()),
        "tool_call_update" => ("tool update".into(), String::new()),
        other => (other.to_owned(), String::new()),
    })
}

/// The events joined: consecutive chunks of one kind are one message; tool updates are counted, not listed.
fn joined(updates: impl IntoIterator<Item = Value>) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for u in updates {
        let Some((k, w)) = drawn(&u) else { continue };
        match out.last_mut() {
            Some((lk, lw)) if *lk == k && matches!(k.as_str(), "person" | "reply" | "thinking") => lw.push_str(&w),
            _ => out.push((k, w)),
        }
    }
    out.into_iter().map(|(k, w)| (k, w.split_whitespace().collect::<Vec<_>>().join(" "))).collect()
}

fn counts(v: &[(String, String)]) -> BTreeMap<String, usize> {
    let mut c = BTreeMap::new();
    for (k, _) in v {
        *c.entry(k.clone()).or_default() += 1;
    }
    c
}

fn file_history(def: &AgentDef, home: &Home, f: &Found) -> (Vec<(String, String)>, usize) {
    let Some(h) = def.history.as_ref() else { return (vec![], 0) };
    let Some(at) = (h.open)(home, &f.id, Some(f), history::From::Start) else { return (vec![], 0) };
    let (evs, _) = history::read_all((h.follow)(at));
    let ends = evs.iter().filter(|e| matches!(e, Ev::TurnEnd(_))).count();
    let ups = evs.into_iter().filter_map(|e| match e {
        Ev::Update(u, _) => serde_json::to_value(u).ok(),
        Ev::TurnEnd(_) => None,
    });
    (joined(ups), ends)
}

#[test]
#[ignore = "starts the real adapters; run on a copy made by checks/acp_shadow_home.py"]
fn file_readers_against_acp_on_a_copy() {
    let copy = PathBuf::from(std::env::var("ACP_SHADOW_HOME").expect("ACP_SHADOW_HOME: a copy made by checks/acp_shadow_home.py"));
    assert!(copy.join(".claude").is_dir() && copy.join(".codex").is_dir(), "not a copy made by checks/acp_shadow_home.py");
    let per = std::env::var("ACP_SHADOW_HISTORY").ok().and_then(|n| n.parse().ok()).unwrap_or(3usize);
    let scratch = copy.join(".shadow-scratch");
    let home = Home::with_vars(&host::agent::AGENTS, |k| match k {
        "HOME" => Some(copy.clone()),
        "CLAUDE_CONFIG_DIR" => Some(copy.join(".claude")),
        "CODEX_HOME" => Some(copy.join(".codex")),
        _ => None,
    });
    let mut report = serde_json::Map::new();
    for id in ["claude", "codex"] {
        let def = host::agent::by_id(id).unwrap();
        let slot = def.sessions.as_ref().unwrap();
        let files = (slot.scan)(&home, &mut SourceCache::default(), &scratch);
        let (argv, env) = started(def, &copy);
        let t0 = std::time::Instant::now();
        let listed = acp::list(&argv, &env, &scratch).expect("it answers").expect("it lists");
        let list_secs = t0.elapsed().as_secs_f64();
        let acp_rows = acp::rows(def, &listed, files.clone());
        // What Recent shows: terminal runs never are.
        let shown = |rows: &[Found]| rows.iter().filter(|f| f.terminal.is_none()).map(|f| (f.id.clone(), f.clone())).collect::<BTreeMap<_, _>>();
        let (a, b) = (shown(&files), shown(&acp_rows));
        let only_file: Vec<Value> = a.iter().filter(|(k, _)| !b.contains_key(*k)).map(|(k, f)| json!({"id": k, "title": f.title, "cwd": f.cwd})).collect();
        let only_acp: Vec<Value> = b.iter().filter(|(k, _)| !a.contains_key(*k)).map(|(k, f)| json!({"id": k, "title": f.title, "cwd": f.cwd})).collect();
        let terminal_hidden_by_file: Vec<&String> = files.iter().filter(|f| f.terminal.is_some()).map(|f| &f.id).collect();
        let listed_terminal = listed.rows.iter().filter(|r| terminal_hidden_by_file.contains(&&r.id)).count();
        let mut fields: Vec<Value> = Vec::new();
        for (k, f) in &a {
            let Some(g) = b.get(k) else { continue };
            let mut d = serde_json::Map::new();
            if f.title != g.title {
                d.insert("title".into(), json!([f.title, g.title]));
            }
            if f.cwd != g.cwd {
                d.insert("folder".into(), json!([f.cwd, g.cwd]));
            }
            if f.updated != g.updated {
                d.insert("updated".into(), json!([host::rfc3339(f.updated), host::rfc3339(g.updated), g.updated - f.updated]));
            }
            if f.resumable != g.resumable || f.note != g.note {
                d.insert("resumable, note".into(), json!([[f.resumable, f.note], [g.resumable, g.note]]));
            }
            if !d.is_empty() {
                d.insert("id".into(), json!(k));
                fields.push(Value::Object(d));
            }
        }
        // History: the file reader's events, then the replay (which writes into the copy's record, so it goes last).
        let mut histories = Vec::new();
        for (k, f) in a.iter().filter(|(k, _)| b.contains_key(*k)).take(per) {
            let (fh, ends) = file_history(def, &home, f);
            let t0 = std::time::Instant::now();
            let replay = acp::replay(&argv, &env, &scratch, k, &f.cwd);
            let load_secs = t0.elapsed().as_secs_f64();
            let ah = match &replay {
                Ok(u) => joined(u.iter().cloned()),
                Err(e) => vec![("error".into(), e.clone())],
            };
            let first_diff = fh.iter().zip(ah.iter()).position(|(x, y)| x != y);
            let pick = |v: &[(String, String)], i: Option<usize>| i.and_then(|i| v.get(i)).map(|(k, w)| json!([k, w.chars().take(160).collect::<String>()]));
            let person = |v: &[(String, String)]| v.iter().filter(|(k, _)| k == "person").map(|(_, w)| w.clone()).collect::<Vec<_>>();
            let reply = |v: &[(String, String)]| v.iter().filter(|(k, _)| k == "reply").map(|(_, w)| w.clone()).collect::<Vec<_>>();
            histories.push(json!({
                "id": k, "title": f.title, "load_secs": load_secs,
                "file": counts(&fh), "acp": counts(&ah), "file_turn_ends": ends,
                "same_sequence": fh == ah,
                "same_person_messages": person(&fh) == person(&ah),
                "same_replies": reply(&fh) == reply(&ah),
                "person_only_in_acp": person(&ah).into_iter().filter(|w| !person(&fh).contains(w)).take(3).map(|w| w.chars().take(120).collect::<String>()).collect::<Vec<_>>(),
                "person_only_in_file": person(&fh).into_iter().filter(|w| !person(&ah).contains(w)).take(3).map(|w| w.chars().take(120).collect::<String>()).collect::<Vec<_>>(),
                "first_difference": first_diff.map(|i| json!({"at": i, "file": pick(&fh, Some(i)), "acp": pick(&ah, Some(i))})),
            }));
        }
        report.insert(id.into(), json!({
            "list_secs": list_secs, "acp_loads": listed.loads,
            "file_rows": files.len(), "file_terminal_runs": terminal_hidden_by_file.len(), "acp_listed": listed.rows.len(),
            "acp_lists_terminal_runs": listed_terminal,
            "shown_file": a.len(), "shown_acp": b.len(), "only_in_file": only_file, "only_in_acp": only_acp, "fields_differ": fields,
            "history": histories,
        }));
    }
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/acp_shadow.json");
    std::fs::write(&out, serde_json::to_string_pretty(&report).unwrap()).unwrap();
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
}
