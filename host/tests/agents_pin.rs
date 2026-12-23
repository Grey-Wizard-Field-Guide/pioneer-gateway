//! What every agent slot does, pinned on invented records.
//!
//! A throwaway home is laid out the way each agent keeps its records (Claude Code's projects,
//! sessions and logins; Codex's index, rollouts, rules, writer locks and login; a harness talk and a
//! terminal `harness run`), and every slot is read for harness, Codex, Claude and Antigravity: how it starts,
//! sign-in, Recent, history without starting, sub-agent records, running elsewhere, approvals and
//! the quirks on the wire. The result is compared with `agents_pin.json`, written before the agents
//! moved into their entries, so the move is proved to change nothing. No real record is read, no
//! agent is started and no model is called. (`PIN_WRITE=1` writes the file again.)

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::{Value, json};

struct Fixture {
    root: PathBuf,
    home: PathBuf,
    repo: PathBuf,
    work: PathBuf,
    claude_sid: String,
    codex_tid: String,
    codex_child: String,
    pids: Vec<u32>,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        for p in &self.pids {
            let _ = Command::new("kill").arg(p.to_string()).status();
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn write(p: &Path, text: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

fn lines(v: &[Value]) -> String {
    v.iter().map(|l| l.to_string() + "\n").collect()
}

/// A process outside this test's tree (so the host's "own processes" rule doesn't hide it), with
/// `argv0` as its command line's start and `fds` held open. Returns its pid.
fn outside(root: &Path, name: &str, argv0: &str, hold: Option<&Path>) -> u32 {
    let pidfile = root.join(format!("{name}.pid"));
    let open = hold.map(|p| format!("exec 3<'{}'; ", p.display())).unwrap_or_default();
    let script = format!("echo $$ > '{}'; {open}exec -a '{argv0}' sleep 120", pidfile.display());
    Command::new("setsid").args(["-f", "bash", "-c", &script]).status().unwrap();
    for _ in 0..50 {
        if let Some(p) = std::fs::read_to_string(&pidfile).ok().and_then(|t| t.trim().parse().ok()) {
            std::thread::sleep(std::time::Duration::from_millis(150));
            return p;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("no pid for {name}");
}

fn fixture() -> Fixture {
    let root = std::env::temp_dir().join("agents-pin-fixture");
    let _ = std::fs::remove_dir_all(&root);
    let home = root.join("home");
    let repo = root.join("repo");
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(repo.join("talks")).unwrap();
    // Logins: only that the files exist is ever checked.
    write(&home.join(".claude/.credentials.json"), "{}");
    write(&home.join(".codex/auth.json"), "{}");

    // Claude Code: a conversation in `work`, a terminal run, and a sub-agent of the conversation.
    let claude_sid = "aaaaaaaa-1111-2222-3333-444444444444".to_owned();
    let proj = home.join(".claude/projects").join(work.display().to_string().replace('/', "-"));
    let cwd = work.display().to_string();
    write(&proj.join(format!("{claude_sid}.jsonl")), &lines(&[
        json!({"type":"user","cwd":cwd,"entrypoint":"cli","timestamp":"2026-10-15T10:00:00.000Z","message":{"content":"Find greet and say what it returns"}}),
        json!({"type":"assistant","timestamp":"2026-10-15T10:00:01.000Z","message":{"content":[{"type":"thinking","thinking":"look"},{"type":"tool_use","id":"toolu_01Pin","name":"Agent","input":{"description":"Find greet","prompt":"Find which file defines greet.","subagent_type":"Explore"}}]}}),
        json!({"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"side line of the parent"}]}}),
        json!({"type":"assistant","timestamp":"2026-10-15T10:00:05.000Z","message":{"content":[{"type":"text","text":"greet returns hello"}]}}),
        json!({"type":"ai-title","aiTitle":"Find greet"}),
    ]));
    write(&proj.join("ffffffff-1111-2222-3333-444444444444.jsonl"), &lines(&[
        json!({"type":"user","cwd":cwd,"entrypoint":"sdk-cli","message":{"content":"A terminal run"}}),
    ]));
    let subs = proj.join(&claude_sid).join("subagents");
    write(&subs.join("agent-a0pin01.jsonl"), &lines(&[
        json!({"type":"user","isSidechain":true,"agentId":"a0pin01","message":{"content":"Find which file defines greet."}}),
        json!({"type":"assistant","isSidechain":true,"message":{"content":[{"type":"tool_use","id":"toolu_r1","name":"Read","input":{"file_path":"greet.py"}}]}}),
        json!({"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"greet.py; it returns hello"}]}}),
    ]));
    write(&subs.join("agent-a0pin01.meta.json"), &json!({"agentType":"Explore","description":"Find greet","toolUseId":"toolu_01Pin"}).to_string());
    // Claude's folder settings: its "always" answers there.
    write(&work.join(".claude/settings.local.json"), &json!({"permissions":{"allow":["Bash(ls:*)"],"deny":["Bash(rm:*)"]}}).to_string());

    // Codex: its index (a thread, a sub-agent thread, an `exec` run), rollouts, rules, a writer lock.
    let codex_tid = "019a0000-0000-7000-8000-000000000001".to_owned();
    let codex_child = "019a0000-0000-7000-8000-000000000002".to_owned();
    let sess = home.join(".codex/sessions/2026/10/15");
    let rollout = sess.join(format!("rollout-2026-10-15T10-00-00-{codex_tid}.jsonl"));
    write(&rollout, &lines(&[
        json!({"timestamp":"2026-10-15T10:00:00Z","type":"session_meta","payload":{"id":codex_tid}}),
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"fix the retry test"}]}}),
        json!({"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{}","call_id":"c1"}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"fixed"}]}}),
        json!({"type":"event_msg","payload":{"type":"task_complete"}}),
    ]));
    let child_rollout = sess.join(format!("rollout-2026-10-15T10-00-02-{codex_child}.jsonl"));
    write(&child_rollout, &lines(&[
        json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"look at the test"}]}}),
        json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"it sleeps"}]}}),
    ]));
    let db = home.join(".codex/state_5.sqlite");
    let sql = format!(
        "create table threads (id text, cwd text, source text, rollout_path text, name text, title text, first_user_message text, preview text, updated_at_ms integer, updated_at integer, archived integer);
         create table thread_spawn_edges (parent_thread_id text, child_thread_id text);
         insert into threads values ('{codex_tid}', '{cwd}', 'vscode', '{}', '', 'Fix the retry test', 'fix the retry test', '', 1791972000000, 1791972000, 0);
         insert into threads values ('{codex_child}', '{cwd}', '{{\"subagent\":1}}', '{}', '', 'child', 'look at the test', '', 1791972002000, 1791972002, 0);
         insert into threads values ('019a0000-0000-7000-8000-000000000003', '{cwd}', 'exec', '', '', 'An exec run', 'an exec run', '', 1791972003000, 1791972003, 0);
         insert into thread_spawn_edges values ('{codex_tid}', '{codex_child}');",
        rollout.display(),
        child_rollout.display()
    );
    let ok = Command::new("sqlite3").arg(&db).arg(&sql).status().unwrap();
    assert!(ok.success());
    write(&home.join(".codex/rules/default.rules"), "prefix_rule(pattern=[\"cargo\", \"test\"], decision=\"allow\")\n");
    let lock = home.join(format!(".codex/thread-writer-locks/{codex_tid}.lock"));
    write(&lock, "");

    // The person's own Antigravity CLI, named by its setting: a stand-in answering `--version` (never started).
    // Antigravity's own records are never read (ACP only), so it has none here.
    let agy = root.join("bin/agy");
    write(&agy, "#!/bin/sh\necho '1.5.17'\n");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    write(&root.join("state/settings.json"), &json!({"list": 1, "rev": 1, "settings": {"agents.antigravity.executable": agy.display().to_string()}}).to_string());

    // A harness talk record, in the repository's talks/.
    write(&repo.join("talks/2026-10-15/builder-1.md"), "# builder — a talk\nmode: supervised (a person at the terminal)\n\n**you:** Say what greet returns\n\n**builder:** hello\n");

    // Running elsewhere: a Claude Code process with its session file, a Codex process holding the
    // thread's writer lock, and a terminal `harness run`.
    let mut pids = vec![];
    let cp = outside(&root, "claude", "claude-standin", None);
    write(&home.join(format!(".claude/sessions/{cp}.json")), &json!({"pid": cp, "sessionId": claude_sid, "entrypoint": "cli"}).to_string());
    pids.push(cp);
    pids.push(outside(&root, "codex", "codex-standin", Some(&lock)));
    pids.push(outside(&root, "harness", "uv run harness run builder --folder x", None));
    Fixture { root, home, repo, work, claude_sid, codex_tid, codex_child, pids }
}

/// Every slot, read through the unified guarded, answer-shaped, folder-scoped, file-indexed SlotGuard.
/// Beside it, the memory service's own files (its send lock's key is read from them), which the pin does not hold.
fn snapshot(fx: &Fixture) -> (Value, Value) {
    use host::{agent, mirror::Ev};
    use wire::AgentKind;
    // Every slot through the agents' entries.
    let h = agent::home().with_repo(&fx.repo);
    let ev = |e: &[Ev]| -> Vec<String> {
        e.iter()
            .map(|e| match e {
                Ev::Update(u, at) => format!("{} {:?}", serde_json::to_string(u).unwrap(), at),
                Ev::TurnEnd(r) => format!("end {r:?}"),
            })
            .collect()
    };
    // Start, sign-in and modes, as the registry has them (with zero dev flags).
    let flags = wire::DevFlags::none();
    let reg = host::registry::AgentRegistry::starting(Path::new("/APP"), &fx.root.join("state"), true, &flags);
    let g = reg.guard.clone();
    // Signed in from ACP (step 7): before any agent has answered, nothing is said of any sign-in and none is kept from
    // starting by it; then the agents the fixture has signed in (Codex and Claude Code: their login files) answer a
    // start that opens, as the Gateway is told (`SlotGuard::heard`), and the registry reads it again as it does for the
    // pages. The others (Antigravity, our harness) stay unsaid until they answer.
    let mut reg = reg;
    for s in &reg.specs {
        assert_eq!(s.entry.sign_in, None, "{}: nothing said before it answers", s.entry.id.0);
        assert!(!matches!(&s.entry.availability, wire::Availability::Unavailable { reason } if reason.starts_with("not signed in")), "{}", s.entry.id.0);
    }
    for s in reg.specs.iter_mut() {
        let def = s.def();
        if ["codex", "claude"].contains(&def.id) {
            g.heard(def, true, Vec::new());
        }
        host::registry::read_sign_in(&g, &mut s.entry, def, None);
    }
    let history_file = |kind: AgentKind, id: &str, found: Option<&host::machine::Found>| agent::history_file(&g, kind, &h, id, found);
    // Where each history is, opened from its start, as the mirror opens a chat with no transcript.
    let place = |kind: AgentKind, id: &str, found: Option<&host::machine::Found>| agent::history_place(&g, kind, &h, id, found, agent::history::From::Start);
    let start: Vec<Value> = reg
        .specs
        .iter()
        .map(|s| {
            // What the entry adds for the page wasn't there before the move.
            let mut e = serde_json::to_value(&s.entry).unwrap();
            // With `agent-slots-branches` on, its permission extension's key for the page (step 6), compared on its own.
            // With `agent-version-unread-shown` on, whether the person's own agent's version was read: this
            // machine's own install's `--version` (found through the login shell, as before), not a slot's reading.
            for k in ["look", "contract", "media", "preset_modes", "learns_options", "rules_here", "sessions", "permission_meta", "version_unread"] {
                e.as_object_mut().unwrap().remove(k);
            }
            json!({"entry": e, "argv": s.argv})
        })
        .collect();
    // Recent.
    let scratch = fx.root.join("scratch");
    std::fs::create_dir_all(&scratch).unwrap();
    let mut idx = host::machine::MachineIndex::new(scratch.clone(), fx.repo.clone(), g.clone());
    idx.refresh(true);
    let mut recent: Vec<Value> = idx
        .all()
        .iter()
        .map(|f| {
            let mut r = serde_json::to_value(host::machine::row(f)).unwrap();
            r.as_object_mut().unwrap().remove("updated_at");
            json!({"row": r, "elsewhere": f.elsewhere, "path": f.path})
        })
        .collect();
    recent.sort_by_key(|v| v["row"]["id"].as_str().unwrap_or("").to_owned());
    // History without starting: each agent's own file, by its history slot.
    let codex_found = idx.get("codex", &fx.codex_tid);
    let mut p1 = place(AgentKind::of("claude"), &fx.claude_sid, None).unwrap();
    let mut p2 = place(AgentKind::of("codex"), &fx.codex_tid, codex_found.as_ref()).unwrap();
    assert_eq!((p1.offset, p2.offset), (0, 0));
    let history = json!({
        "claude": {"file": p1.path.clone(), "events": ev(&host::mirror::read_new(&g, AgentKind::of("claude"), &mut p1))},
        "codex": {"file": p2.path.clone(), "events": ev(&host::mirror::read_new(&g, AgentKind::of("codex"), &mut p2))},
        "harness": place(AgentKind::of("harness"), "x", None).map(|p| p.path),
    });
    // Read to its end, each is caught up there, and opened at its end reads nothing.
    let at_end = json!([p1.offset, p2.offset, place(AgentKind::of("claude"), &fx.claude_sid, None).map(|mut p| {
        p.offset = host::mirror::file_len(&p.path);
        host::mirror::read_new(&g, AgentKind::of("claude"), &mut p).len()
    }), agent::history_place(&g, AgentKind::of("codex"), &h, &fx.codex_tid, codex_found.as_ref(), agent::history::From::End).map(|p| p.offset)]);
    // The memory service's own files (its lock is keyed on them), read the same whichever way history is read.
    let memory_files = json!({
        "claude": history_file(AgentKind::of("claude"), &fx.claude_sid, None),
        "codex": history_file(AgentKind::of("codex"), &fx.codex_tid, codex_found.as_ref()),
    });
    // Sub-agent records.
    let sub = |kind, parent: &str, child: &str| {
        let f = agent::subagent_file(&g, kind, &h, parent, child);
        json!({
            "file": f,
            "events": f.as_ref().map(|_| ev(&agent::subagent_events(&g, kind, &h, parent, child))),
            "about": serde_json::to_value(agent::subagent_about(&g, kind, &h, parent, child)).unwrap(),
        })
    };
    let subagents = json!({
        "claude_by_agent": sub(AgentKind::of("claude"), &fx.claude_sid, "a0pin01"),
        "claude_by_tool": sub(AgentKind::of("claude"), &fx.claude_sid, &format!("{}:replay-subagent:toolu_01Pin", fx.claude_sid)),
        "claude_key": agent::subagent_key(&g, AgentKind::of("claude"), &h, &fx.claude_sid, "a0pin01"),
        "codex": sub(AgentKind::of("codex"), &fx.codex_tid, &fx.codex_child),
        "harness": sub(AgentKind::of("harness"), "p", "c"),
    });
    // Running elsewhere.
    let live = host::machine::live(&g);
    let mut harness_runs: Vec<Value> = live.runs.iter().filter(|(k, _)| *k == AgentKind::of("harness")).map(|(_, (_, cwd, agent, scripted))| json!([cwd, agent, scripted])).collect();
    harness_runs.sort_by_key(|v| v.to_string());
    let elsewhere = json!({
        "claude": live.get(AgentKind::of("claude"), &fx.claude_sid),
        "codex": live.get(AgentKind::of("codex"), &fx.codex_tid),
        "harness": harness_runs,
    });
    // Approvals.
    let mut rules: Vec<Value> = host::agent_rules::read(&g, &fx.work).iter().map(|r| serde_json::to_value(r).unwrap()).collect();
    rules.sort_by_key(|v| v.to_string());
    let machine_rules: Vec<Value> = host::agent_rules::machine(&g).iter().map(|r| serde_json::to_value(r).unwrap()).collect();
    let _ = &fx.home;
    // No slot was marked faulty, and nothing stepped aside, on the fixture.
    let faults: Vec<String> = agent::AGENTS
        .iter()
        .flat_map(|d| agent::Slot::ALL.iter().filter_map(|s| g.fault(d, *s).map(|w| format!("{} {}: {w}", d.id, s.key()))).collect::<Vec<_>>())
        .collect();
    (
        json!({
            "start": start, "recent": recent, "history": history, "subagents": subagents, "elsewhere": elsewhere,
            "rules": rules, "machine_rules": machine_rules,
        }),
        json!({"memory_files": memory_files, "at_end": at_end, "faults": faults}),
    )
}

#[test]
fn every_agent_slot_reads_as_pinned() {
    let fx = fixture();
    // SAFETY: this test binary runs this one test; nothing else reads the environment meanwhile.
    unsafe {
        std::env::set_var("HOME", &fx.home);
        std::env::remove_var("CODEX_HOME");
        std::env::remove_var("CLAUDE_CONFIG_DIR");
    }
    let (snap, extra) = snapshot(&fx);
    assert!(extra["faults"].as_array().is_some_and(|a| a.is_empty()), "no slot faults on fixture: {}", extra["faults"]);
    let got = snap.to_string();
    // The throwaway's own paths and the processes' pids differ per run.
    let mut got = got.replace(&fx.root.display().to_string(), "$ROOT");
    // The folder a harness talk in progress runs in is this crate's, wherever the checkout is (a worktree's too).
    got = got.replace(env!("CARGO_MANIFEST_DIR"), "$HOST_DIR");
    for p in &fx.pids {
        got = got.replace(&format!("/{p}.json"), "/$PID.json").replace(&format!("run:{p}"), "run:$PID");
    }
    let got: Value = serde_json::from_str(&got).unwrap();
    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/agents_pin.json");
    if std::env::var_os("PIN_WRITE").is_some() || !file.exists() {
        std::fs::write(&file, serde_json::to_string_pretty(&got).unwrap() + "\n").unwrap();
    }
    let want: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    if got != want {
        // What came out, beside the pin, for a diff.
        std::fs::write(std::env::temp_dir().join("agents_pin.got.json"), serde_json::to_string_pretty(&got).unwrap() + "\n").unwrap();
    }
    assert_eq!(got, want, "a slot reads differently from the pin (agents_pin.json)");
}
