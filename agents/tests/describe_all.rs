//! Every entry's every field, written out as JSON, read only (standard-core group 1,:
//! sorts each field whose value differs between agents). Changes no behaviour: it
//! only reads the entries in `agents::AGENTS`. Ignored in the normal run; run it with
//!
//!   STANDARD_CORE_OUT=/path/agents-all.json cargo test -p agents --test describe_all -- --ignored
//!
//! A field holding code (a reader, a check) is named by its address, never called: "the base's …" for a function
//! `AgentDef::BASE` holds, else "code <n>" in the order first met, so different code reads as different, except the ones that only build words or a command line (`launch`, `modes`,
//! `memory_keys.store_id`), which are called with placeholders.

use std::path::Path;

use agent_slots::{AgentDef, InstructionRoute, LaunchCtx, MemoryRoute, Offered, RulesHere, RulesSource};

enum J {
    Null,
    B(bool),
    N(u64),
    S(String),
    A(Vec<J>),
    O(Vec<(&'static str, J)>),
}

fn s(x: impl Into<String>) -> J {
    J::S(x.into())
}

fn opt<T>(x: Option<T>, f: impl FnOnce(T) -> J) -> J {
    x.map(f).unwrap_or(J::Null)
}

fn strs(x: &[&str]) -> J {
    J::A(x.iter().map(|v| s(*v)).collect())
}

fn esc(t: &str) -> String {
    let mut o = String::from("\"");
    for c in t.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn write(j: &J, out: &mut String, ind: usize) {
    let pad = " ".repeat(ind + 1);
    match j {
        J::Null => out.push_str("null"),
        J::B(b) => out.push_str(if *b { "true" } else { "false" }),
        J::N(n) => out.push_str(&n.to_string()),
        J::S(t) => out.push_str(&esc(t)),
        J::A(v) => {
            out.push('[');
            for (i, x) in v.iter().enumerate() {
                out.push_str(if i == 0 { "\n" } else { ",\n" });
                out.push_str(&pad);
                write(x, out, ind + 1);
            }
            if !v.is_empty() {
                out.push('\n');
                out.push_str(&" ".repeat(ind));
            }
            out.push(']');
        }
        J::O(v) => {
            out.push('{');
            for (i, (k, x)) in v.iter().enumerate() {
                out.push_str(if i == 0 { "\n" } else { ",\n" });
                out.push_str(&pad);
                out.push_str(&esc(k));
                out.push_str(": ");
                write(x, out, ind + 1);
            }
            if !v.is_empty() {
                out.push('\n');
                out.push_str(&" ".repeat(ind));
            }
            out.push('}');
        }
    }
}

thread_local! {
    /// Every function met, by address, in the order met: the same function gets the same name in every entry, so two
    /// entries whose readers are different code read as different (and the same code as the same).
    static SEEN: std::cell::RefCell<Vec<(usize, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// A function, named by its address: "the base's" for one `AgentDef::BASE` holds, else "code <n>" (`n` in the order
/// first met, entry by entry, field by field), with the entry that first held it.
fn fnp(addr: usize, owner: &str) -> J {
    SEEN.with(|seen| {
        let mut seen = seen.borrow_mut();
        if let Some((_, n)) = seen.iter().find(|(a, _)| *a == addr) {
            return s(n.clone());
        }
        let n = format!("code {} (first in {owner})", seen.len() + 1);
        seen.push((addr, n.clone()));
        s(n)
    })
}

/// Seeds the names with the base entry's functions, so a field left to the base reads "the base's".
fn seed_base() {
    let b = &AgentDef::BASE;
    SEEN.with(|seen| {
        let mut seen = seen.borrow_mut();
        for (a, n) in [
            (b.modes as usize, "the base's modes"),
            (b.launch.argv as usize, "the base's argv"),
        ] {
            if !seen.iter().any(|(x, _)| *x == a) {
                seen.push((a, n.to_owned()));
            }
        }
    });
}

fn offered(o: Offered) -> J {
    match o {
        Offered::Yes(w) => J::O(vec![("offered", J::B(true)), ("says", s(w))]),
        Offered::No(w) => J::O(vec![("offered", J::B(false)), ("says", s(w))]),
    }
}

fn here(h: &RulesHere) -> J {
    J::O(vec![
        ("source", s(h.source)),
        ("none", s(h.none)),
        ("some", s(h.some)),
        ("every_folder", J::B(h.every_folder)),
        ("shared", J::B(h.shared)),
        ("shared_title", s(h.shared_title)),
    ])
}

fn sessions_slot(x: &agent_slots::SessionsSlot, o: &str) -> J {
    J::O(vec![
        ("source", s(x.source)),
        ("label", s(x.label)),
        ("scan", fnp(x.scan as usize, o)),
        ("read_only", opt(x.read_only, |f| fnp(f as usize, o))),
        ("read_only_text", opt(x.read_only_text, |f| fnp(f as usize, o))),
        ("bring_in", J::B(x.bring_in)),
        ("says", s(x.says)),
        ("running_note", opt(x.running_note, s)),
    ])
}

fn history_slot(x: &agent_slots::HistorySlot, o: &str) -> J {
    J::O(vec![
        ("file", fnp(x.file as usize, o)),
        ("needs_index", J::B(x.needs_index)),
        ("line", fnp(x.line as usize, o)),
        ("says", s(x.says)),
        ("open", fnp(x.open as usize, o)),
        ("follow", fnp(x.follow as usize, o)),
    ])
}

fn subagents_slot(x: &agent_slots::SubagentSlot, o: &str) -> J {
    J::O(vec![
        ("file", fnp(x.file as usize, o)),
        ("about", fnp(x.about as usize, o)),
        ("key", opt(x.key, |f| fnp(f as usize, o))),
        ("says", s(x.says)),
        ("child", fnp(x.child as usize, o)),
        ("follow", fnp(x.follow as usize, o)),
    ])
}

fn elsewhere_slot(x: &agent_slots::ElsewhereSlot, o: &str) -> J {
    J::O(vec![
        ("probe", fnp(x.probe as usize, o)),
        ("checked", fnp(x.checked as usize, o)),
        ("run_row", opt(x.run_row, |f| fnp(f as usize, o))),
        ("says", s(x.says)),
    ])
}

/// Memory's reader of an agent's own saved chats (group 5): its label and its code, named by address.
fn history_reader(x: &agent_slots::memory_rows::HistoryReader, o: &str) -> J {
    J::O(vec![
        ("writer", s(x.writer)),
        ("root", fnp(x.root as usize, o)),
        ("pieces", fnp(x.pieces as usize, o)),
        ("read", fnp(x.read as usize, o)),
    ])
}

fn describe(d: &AgentDef) -> J {
    let o = d.id;
    let ctx = LaunchCtx { folder: "{folder}", mode: "{mode}".into(), review_dir: Path::new("{review}"), session_dir: Path::new("{sessions}") };
    J::O(vec![
        ("id", s(d.id)),
        ("interface", J::N(d.interface as u64)),
        ("kind", s(d.kind.key())),
        ("label", s(d.label)),
        ("launch", J::O(vec![
            ("argv", J::A((d.launch.argv)(Path::new("{program}")).into_iter().map(s).collect())),
            ("argv_code", fnp(d.launch.argv as usize, o)),
            ("per_folder", opt(d.launch.per_folder, |f| J::A(f(&ctx).into_iter().map(s).collect()))),
            ("source", s((d.launch.source)())),
        ])),
        ("start_folders", J::O(vec![
            ("program", opt(d.start_folders.program, s)),
            ("sessions", opt(d.start_folders.sessions, s)),
            ("review", J::B(d.start_folders.review)),
        ])),
        ("modes", J::A((d.modes)().into_iter().map(|m| s(m.id)).collect())),
        ("modes_code", fnp(d.modes as usize, o)),
        ("learns_options", J::B(d.learns_options)),
        ("reviews", J::B(d.reviews)),
        ("quirks", J::O(vec![("says", s(d.quirks.says)), ("shows_pages", J::B(d.quirks.shows_pages)), ("pages", opt(d.quirks.pages, s))])),
        ("steering", offered(d.steering)),
        ("steer_route", s(format!("{:?}", d.steer_route))),
        ("instruction_route", s(match d.instruction_route {
            InstructionRoute::Standard => "Standard".to_owned(),
            InstructionRoute::Meta(k) => format!("Meta({k})"),
        })),
        ("signs_in", opt(d.signs_in, |x| J::O(vec![("what", s(x.what)), ("how", s(x.how))]))),
        ("media", J::O(vec![
            ("images", J::B(d.media.images)),
            ("files", J::B(d.media.files)),
            ("blobs", J::B(d.media.blobs)),
            ("image_limit", opt(d.media.image_limit, |n| J::N(n as u64))),
            ("says", s(d.media.says)),
        ])),
        ("sessions", opt(d.sessions.as_ref(), |x| sessions_slot(x, o))),
        ("history", opt(d.history.as_ref(), |x| history_slot(x, o))),
        ("subagents", opt(d.subagents.as_ref(), |x| subagents_slot(x, o))),
        ("fork", opt(d.fork.as_ref(), |x| J::O(vec![("then_load", J::B(x.then_load)), ("says", s(x.says))]))),
        ("rewind", opt(d.rewind.as_ref(), |x| J::O(vec![("point", s(format!("{:?}", x.point))), ("says", s(x.says))]))),
        ("elsewhere", opt(d.elsewhere.as_ref(), |x| elsewhere_slot(x, o))),
        ("rules", match &d.rules {
            RulesSource::Host(w, h) => J::O(vec![("from", s("Host")), ("says", s(*w)), ("here", here(h))]),
            RulesSource::Files { read, prefix, revoke, says, here: h } => J::O(vec![
                ("from", s("Files")),
                ("read", fnp(*read as usize, o)),
                ("prefix", s(*prefix)),
                ("revoke", opt(*revoke, |f| fnp(f as usize, o))),
                ("says", s(*says)),
                ("here", here(h)),
            ]),
        }),
        ("memory", match d.memory {
            MemoryRoute::Host { says, label } => J::O(vec![("route", s("Host")), ("says", s(says)), ("label", s(label))]),
            MemoryRoute::NotYet(w) => J::O(vec![("route", s("NotYet")), ("says", s(w))]),
        }),
        ("look", J::O(vec![
            ("name", s(d.look.name)),
            ("short", s(d.look.short)),
            ("icon", s(d.look.icon)),
            ("colour", s(d.look.colour)),
            ("hex", s(d.look.hex)),
            ("path", s(d.look.path)),
        ])),
        ("why_not", J::O({
            let mut v: Vec<(&'static str, J)> = d.why_not.iter().map(|(slot, w)| (slot.key(), s(*w))).collect();
            v.sort_by_key(|(k, _)| *k);
            v
        })),
        ("own", opt(d.own.as_ref(), |o| J::O(vec![
            ("program", s(o.program)),
            ("setting", s(o.setting)),
            ("hand", s(format!("{:?}", o.hand))),
            ("extra_env", J::A(o.extra_env.iter().map(|(k, v)| s(format!("{k}={v}"))).collect())),
        ]))),
        ("saved_mode", opt(d.saved_mode, |f| fnp(f as usize, o))),
        ("saved_settings", opt(d.saved_settings, |f| fnp(f as usize, o))),
        ("model_at_open", opt(d.model_at_open, |m| J::O(vec![
            ("env", s(m.env)),
            ("keys", J::A(m.keys.iter().map(|(k, v)| s(format!("{k:?}={v}"))).collect())),
        ]))),
        ("folder", opt(d.folder, |f| J::O(vec![
            ("env", J::A(f.env.iter().map(|(k, v)| s(format!("{k}={v}"))).collect())),
            ("args", strs(f.args)),
            ("make", strs(f.make)),
        ]))),
        ("records", s(format!("{:?}", d.records))),
        ("memory_keys", J::O(vec![
            ("hosts", strs(d.memory_keys.hosts)),
            ("lock", opt(d.memory_keys.lock, |f| fnp(f as usize, o))),
            ("lock_in", opt(d.memory_keys.lock_in, |f| fnp(f as usize, o))),
            ("store_id", opt(d.memory_keys.store_id, |f| s(f(d.id, "{session}")))),
            ("called", s(d.memory_keys.called)),
            ("conversations", opt(d.memory_keys.conversations, |f| {
                if f as usize == agent_slots::memory::from_spools as usize { s("this app's spools (shared)") } else { fnp(f as usize, o) }
            })),
            ("capture", opt(d.memory_keys.capture, |c| s(format!("{c:?}")))),
        ])),
        ("fold", opt(d.fold, |f| J::O(vec![("id", s(f.id)), ("version", J::N(f.version as u64)), ("start", fnp(f.start as usize, o)), ("load", fnp(f.load as usize, o))]))),
        ("steer_attachments", J::B(d.steer_attachments)),
        ("checkout", opt(d.checkout, |c| J::O(vec![
            ("called", s(c.called)),
            ("settings", s(c.settings)),
            ("settings_say", s(c.settings_say)),
            ("unset", s(c.unset)),
            ("option", s(c.option)),
            ("built_in", s(if c.built_in.is_some() { "set by the build" } else { "none" })),
            ("build_var", s(c.build_var)),
        ]))),
        ("permission_meta", opt(d.permission_meta, s)),
        ("copies", opt(d.copies, |c| J::O(vec![("under", s(c.under)), ("by", s(c.by))]))),
        ("in_use", opt(d.in_use, |u| J::O(vec![("says", strs(u.says)), ("app", s(u.app))]))),
        ("page_marker", opt(d.page_marker, s)),
        ("pin", opt(d.pin, |_| match d.pin() {
            Ok(p) => J::O(vec![
                ("adapter", opt(p.adapter.clone(), s)),
                ("minimum", s(p.minimum.clone())),
                ("flag", opt(p.flag.clone(), s)),
                ("download", opt(p.download.clone(), s)),
            ]),
            Err(e) => J::O(vec![("error", s(e))]),
        })),
        ("history_reader", opt(d.history_reader, |x| history_reader(x, o))),
    ])
}

/// A read-only source that is not an agent (Zed's threads): every field.
fn describe_source(x: &agent_slots::source::SourceDef) -> J {
    let o = x.key;
    J::O(vec![
        ("key", s(x.key)),
        ("kind", s(x.kind.key())),
        ("name", s(x.name)),
        ("called", s(x.called)),
        ("look", J::O(vec![("name", s(x.look.name)), ("short", s(x.look.short)), ("icon", s(x.look.icon)), ("colour", s(x.look.colour)), ("hex", s(x.look.hex)), ("path", s(x.look.path))])),
        ("apps", J::A(x.apps.iter().map(|(p, a)| s(format!("{p}={a}"))).collect())),
        ("scan", fnp(x.scan as usize, o)),
        ("read_only", fnp(x.read_only as usize, o)),
    ])
}

#[test]
#[ignore = "a read-only dump for the standard-core inventory; run with --ignored and STANDARD_CORE_OUT"]
fn describe_all() {
    seed_base();
    let all = J::O(vec![
        ("entries", J::A(agents::AGENTS.iter().map(|d| describe(d)).collect())),
        ("sources", J::A(agents::SOURCES.iter().map(|x| describe_source(x)).collect())),
    ]);
    let mut out = String::new();
    write(&all, &mut out, 0);
    out.push('\n');
    match std::env::var_os("STANDARD_CORE_OUT") {
        Some(p) => std::fs::write(&p, out).expect("STANDARD_CORE_OUT is writable"),
        None => print!("{out}"),
    }
}
