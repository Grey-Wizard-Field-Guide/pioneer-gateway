//! The name check (step 3 of "Agent readers: the existing slots made general", Plugin principles 1; audit, 5): no
//! agent's name or kind in the code of the page (`chat`) or the Gateway (`host`), outside the list the Gateway reads
//! (`agents`). The words are every entry's own: its kind, its id and the parts of it, its label, its look's name and
//! short name, its past conversations' source key and name. Comments and test items are not code here (the item under
//! `#[cfg(test)]` is skipped, the code after it read: audit G05). No file is skipped whole: each line that names an
//! agent today is a row of [`DEBT`] with the audit finding that removes it, and a row no line needs fails. (The page's
//! `legacy_look.rs`, its own branches by agent behind flags off, was removed with the flags, E31.)
//!
//! Both pass since step 6, when the four branches (AH-H16, AH-H17, AH-H21, AH-H22), the three the check found
//! besides, and the places found beyond the plan's list (ADDING-AN-AGENT.md, "Known debt", now empty) moved into the
//! entries: no place is allowed.

use std::{collections::BTreeSet, path::Path};

/// Words that hold an agent's word but name no agent: "agent harness" is the general term for the program that runs an
/// agent (the owner's "Check agent harness" button, agent guidance; the design's Agent harnesses pages), not our
/// harness. Taken out of a line before it is checked, so `harness` on its own still counts.
const GENERAL_PHRASES: &[&str] = &["agent harness", "harness-phase1-permissions", "harness_phase1_permissions"];

/// Lines that hold a word of an agent or a read-only source but name neither: (file, a part of the line). Each with why.
const NOT_A_NAME: &[(&str, &str)] = &[
    // Zed the editor, the second choice for "open in editor" after $VISUAL (not Zed's own agent's threads, B8: "Not
    // bespoke, checked").
    ("host/src/server.rs", "\"zed\".to_owned(), \"xdg-open\".to_owned()"),
];

/// Memory labels that are general words, not an agent's (the extended check, "Bespoke agent code, reviewed", kind 5):
/// `side` (the memory client's label for side files) and `pioneer` (the product's own name, also the label every chat
/// sent from the Gateway's record had before; its uses are Pioneer itself: the MCP server, the writer of a name,
/// Settings' folder choice, the spool folder).
const GENERAL_LABELS: &[&str] = &["side", "pioneer"];

fn words() -> BTreeSet<String> {
    let mut w = BTreeSet::new();
    for d in agents::AGENTS {
        let mut add = |s: &str| {
            if !s.trim().is_empty() {
                w.insert(s.to_lowercase());
            }
        };
        add(d.kind.key());
        add(d.id);
        d.id.split('/').for_each(&mut add);
        add(d.label);
        add(d.look.name);
        add(d.look.short);
        if let Some(s) = &d.sessions {
            add(s.source);
            add(s.label);
        }
        // Its memory labels (the extended check): the client's hosts for its own files, and its route's label.
        for l in d.memory_keys.hosts.iter().copied().chain(d.memory.label()).chain(d.memory_keys.capture.map(|c| c.label())) {
            if !GENERAL_LABELS.contains(&l) {
                add(l);
            }
        }
    }
    // Each read-only source that is not an agent (B8 to B10, once in the generated list): its key, its name and its
    // look's name and short name.
    for s in agents::SOURCES {
        for x in [s.key, s.name, s.look.name, s.look.short] {
            if !x.trim().is_empty() {
                w.insert(x.to_lowercase());
            }
        }
    }
    w
}

/// Whether an attribute puts the item after it in tests only: `#[cfg(test)]`, `#[cfg(all(test, unix))]`; not
/// `#[cfg(not(test))]` nor `#[cfg(any(test, ..))]`, which are built outside tests too.
fn test_only(attr: &str) -> bool {
    let a: String = attr.chars().filter(|c| !c.is_whitespace()).collect();
    (a.starts_with("#[cfg(test)]") || (a.starts_with("#[cfg(all(") && a.contains("test"))) && !a.contains("not(") && !a.contains("any(")
}

/// The index of the line after the item starting at `lines[i]` (its text from byte `from`): its `;` before any `{`, or
/// the `}` closing its body. Read as one text, so a string over several lines (raw ones too, `r#"…"#`), a char literal
/// or a comment never counts a brace.
fn item_end(lines: &[&str], i: usize, from: usize) -> usize {
    if i >= lines.len() {
        return lines.len();
    }
    let text = format!("{}\n{}", &lines[i][from.min(lines[i].len())..], lines[i + 1..].join("\n"));
    let cs: Vec<char> = text.chars().collect();
    let (mut depth, mut opened, mut line, mut k) = (0i32, false, i, 0usize);
    while k < cs.len() {
        let c = cs[k];
        let at = |n: usize| cs.get(k + n).copied();
        if c == '\n' {
            line += 1;
        } else if c == '/' && at(1) == Some('/') {
            while k < cs.len() && cs[k] != '\n' {
                k += 1;
            }
            continue;
        } else if c == '/' && at(1) == Some('*') {
            k += 2;
            while k < cs.len() && !(cs[k] == '*' && cs.get(k + 1) == Some(&'/')) {
                line += (cs[k] == '\n') as usize;
                k += 1;
            }
            k += 2;
            continue;
        } else if c == 'r' && (at(1) == Some('"') || at(1) == Some('#')) && (k == 0 || !(cs[k - 1].is_alphanumeric() || cs[k - 1] == '_')) {
            // A raw string: r"…", r#"…"#, its end the quote with as many #.
            let hashes = cs[k + 1..].iter().take_while(|c| **c == '#').count();
            if cs.get(k + 1 + hashes) == Some(&'"') {
                k += 2 + hashes;
                while k < cs.len() && !(cs[k] == '"' && cs[k + 1..].iter().take(hashes).filter(|c| **c == '#').count() == hashes) {
                    line += (cs[k] == '\n') as usize;
                    k += 1;
                }
                k += 1 + hashes;
                continue;
            }
        } else if c == '"' {
            k += 1;
            while k < cs.len() && cs[k] != '"' {
                line += (cs[k] == '\n') as usize;
                k += if cs[k] == '\\' { 2 } else { 1 };
            }
            k += 1;
            continue;
        } else if c == '\'' && at(2) == Some('\'') {
            k += 3;
            continue;
        } else if c == '\'' && at(1) == Some('\\') && at(3) == Some('\'') {
            k += 4;
            continue;
        } else if c == '{' {
            depth += 1;
            opened = true;
        } else if c == '}' {
            depth -= 1;
            if opened && depth == 0 {
                return line + 1;
            }
        } else if c == ';' && !opened && depth == 0 {
            return line + 1;
        }
        k += 1;
    }
    lines.len()
}

/// The code of one file without comments and without its test items: an item under `#[cfg(test)]` (a module, a
/// function, a `use`) is skipped to its end, and the code after it is read (the check stopped at the
/// first `#[cfg(test)]`, and code after it, as the page's `permission_metas`, was never read). A file that is all
/// tests (`#![cfg(test)]`) has none.
fn code(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    if lines.iter().any(|l| l.chars().filter(|c| !c.is_whitespace()).collect::<String>().starts_with("#![cfg(test)]")) {
        return out;
    }
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let t = line.trim_start();
        if t.starts_with("#[") && test_only(t) {
            // The attribute, any after it, then the item (on the attribute's own line when it goes on).
            let close = line.find(']').map(|k| k + 1).unwrap_or(line.len());
            if line[close..].trim().is_empty() {
                i += 1;
                while i < lines.len() && lines[i].trim_start().starts_with("#[") {
                    i += 1;
                }
                i = item_end(&lines, i, 0);
            } else {
                i = item_end(&lines, i, close);
            }
            continue;
        }
        i += 1;
        if t.starts_with("//") {
            continue;
        }
        // A `//` outside a string ends the code on the line.
        let mut in_str = false;
        let mut prev = ' ';
        let mut cut = line.len();
        for (j, c) in line.char_indices() {
            if c == '"' && prev != '\\' {
                in_str = !in_str;
            }
            if !in_str && c == '/' && prev == '/' {
                cut = j - 1;
                break;
            }
            prev = c;
        }
        out.push((i, line[..cut].to_owned()));
    }
    out
}

/// Whether `word` stands in `line` on its own (not inside a longer name: letters, digits, `_` and `-` around it; not a
/// function's name, as `Client::builder()`, nor a path's part, as `std::thread::Builder`).
fn names(line: &str, word: &str) -> bool {
    names_broken(line, word, false)
}

/// [`names`], with `-` and `_` as word breaks when `joined` (the extended check: `agent-antigravity`, `codex_pieces`
/// name an agent).
fn names_broken(line: &str, word: &str, joined: bool) -> bool {
    let l = line.to_lowercase();
    let b = l.as_bytes();
    let mut from = 0;
    while let Some(at) = l[from..].find(word) {
        let s = from + at;
        let e = s + word.len();
        let edge = |i: Option<&u8>| i.is_none_or(|c| !(c.is_ascii_alphanumeric() || (!joined && (*c == b'_' || *c == b'-'))));
        if edge(s.checked_sub(1).and_then(|i| b.get(i))) && edge(b.get(e)) && b.get(e) != Some(&b'(') && !l[e..].starts_with("::") {
            return true;
        }
        from = s + 1;
    }
    false
}

/// The code of one Python file: without comments (`#` outside a string) or docstrings (a `"""` block).
fn py_code(text: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut doc = false;
    for (i, line) in text.lines().enumerate() {
        let quotes = line.matches("\"\"\"").count();
        if doc || (quotes > 0 && line.trim_start().starts_with("\"\"\"")) {
            if quotes % 2 == 1 {
                doc = !doc;
            }
            continue;
        }
        let mut in_str: Option<char> = None;
        let mut cut = line.len();
        for (j, c) in line.char_indices() {
            match (in_str, c) {
                (None, '"' | '\'') => in_str = Some(c),
                (Some(q), _) if c == q => in_str = None,
                (None, '#') => {
                    cut = j;
                    break;
                }
                _ => {}
            }
        }
        out.push((i + 1, line[..cut].to_owned()));
    }
    out
}

/// Every (file, word, line) in `dir`'s files with extension `ext` that names an agent, every place: with `joined`, `-`
/// and `_` break words (the extended check); a Python file is read without comments and docstrings.
fn scan(root: &Path, dir: &str, ext: &str, joined: bool) -> Vec<(String, String, String, String)> {
    let words = words();
    let mut out = Vec::new();
    let mut stack = vec![root.join(dir)];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let rel = p.strip_prefix(root).unwrap().to_string_lossy().into_owned();
            if p.extension().is_none_or(|x| x != ext) {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            let lines = if ext == "py" { py_code(&text) } else { code(&text) };
            for (n, line) in lines {
                if NOT_A_NAME.iter().any(|(f, part)| *f == rel && line.contains(part)) {
                    continue;
                }
                let general = GENERAL_PHRASES.iter().fold(line.to_lowercase(), |l, g| l.replace(g, " "));
                for w in &words {
                    if names_broken(&general, w, joined) {
                        out.push((rel.clone(), w.clone(), format!("{rel}:{n}: {}", line.trim()), line.trim().to_owned()));
                    }
                }
            }
        }
    }
    out.sort();
    out
}

/// The debt row a place is on, if any (its file, and its line starting with the row's part).
fn debt_of(file: &str, line: &str) -> Option<usize> {
    DEBT.iter().position(|(f, part, ..)| *f == file && line.starts_with(part))
}

/// Every (file, word, line) in `dir`'s Rust files that names an agent, but the debt.
fn found(root: &Path, dir: &str) -> Vec<(String, String, String)> {
    scan(root, dir, "rs", false).into_iter().filter(|x| debt_of(&x.0, &x.3).is_none()).map(|x| (x.0, x.1, x.2)).collect()
}

/// Places in shared code that name an agent today, one row each (audit G05/E31,: no whole file is skipped any
/// more, the Python the Gateway runs included): (file, the start of the line, the audit
/// finding that removes it, why). Anything else the checks find fails, and so does a row no line needs any more.
const DEBT: &[(&str, &str, &str, &str)] = &[];

/// Every (file, word, line) in `dir`'s files with extension `ext` that names an agent, `-` and `_` breaking words, but
/// the debt.
fn found_joined(root: &Path, dir: &str, ext: &str) -> Vec<(String, String, String)> {
    scan(root, dir, ext, true).into_iter().filter(|x| debt_of(&x.0, &x.3).is_none()).map(|x| (x.0, x.1, x.2)).collect()
}

fn root() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

/// The page names no agent: it draws every agent from its entry.
#[test]
fn the_page_names_no_agent() {
    let f = found(&root(), "chat/src");
    assert!(f.is_empty(), "the page names an agent:\n{}", f.iter().map(|x| x.2.as_str()).collect::<Vec<_>>().join("\n"));
}

/// The Gateway names no agent (step 6): every place it did is answered by the agent's entry.
#[test]
fn the_gateway_names_no_agent() {
    let f = found(&root(), "host/src");
    assert!(f.is_empty(), "the Gateway names an agent:\n{}", f.iter().map(|x| x.2.as_str()).collect::<Vec<_>>().join("\n"));
}

/// B8 to B10: the read-only sources are in the guard's words (Zed's own agent's `zed`), so the Gateway, the page and the
/// shared crates name none outside its own crate; the one line that names Zed the editor is said apart, and still is.
#[test]
fn the_read_only_sources_are_guarded() {
    let w = words();
    assert!(agents::SOURCES.iter().all(|s| w.contains(s.key) && w.contains(&s.name.to_lowercase())), "{w:?}");
    let editor = std::fs::read_to_string(root().join("host/src/server.rs")).unwrap();
    assert!(NOT_A_NAME.iter().all(|(f, part)| *f == "host/src/server.rs" && editor.contains(part)), "a NOT_A_NAME line is gone: drop it");
}

/// The extended check (kind 5): the Python in `host/src`, and `wire/src` and `agent-slots/src`, with `-` and `_` as word
/// breaks, name no agent outside the known debt, each with its row.
#[test]
fn the_shared_code_names_no_agent_joined_or_in_python() {
    let mut f = found_joined(&root(), "host/src", "py");
    f.extend(found_joined(&root(), "wire/src", "rs"));
    f.extend(found_joined(&root(), "agent-slots/src", "rs"));
    assert!(f.is_empty(), "shared code names an agent:\n{}", f.iter().map(|x| x.2.as_str()).collect::<Vec<_>>().join("\n"));
}

/// The structural guard (kind 5): the sweep that asks every agent never decides by an entry's shape (`.history.is_`):
/// its module, its seam and its part of the Gateway's state (its send with it), and `--memory-check`'s.
#[test]
fn the_sweep_never_branches_on_an_entrys_shape() {
    let r = root();
    let part = |file: &str, from: &str, to: &str| {
        let t = std::fs::read_to_string(r.join(file)).unwrap();
        let s = t.find(from).unwrap_or_else(|| panic!("{file}: {from:?} not found"));
        let e = t[s..].find(to).map(|e| s + e).unwrap_or_else(|| panic!("{file}: {to:?} not found after {from:?}"));
        t[s..e].to_owned()
    };
    let sweep = std::fs::read_to_string(r.join("host/src/sweep.rs")).unwrap();
    let state = part("host/src/server.rs", "pub async fn memory_sweep(", "/// The sweep's pieces sent");
    let check = part("host/src/main.rs", "if memory_check {", "let recent_file");
    for (what, code) in [("host/src/sweep.rs", sweep.as_str()), ("server.rs's sweep", state.as_str()), ("main.rs's --memory-check", check.as_str())] {
        assert!(!code.contains(".history.is_"), "{what} branches on an entry's history slot");
        let f: Vec<String> = self::code(code).into_iter().map(|(_, l)| l).filter(|l| words().iter().any(|w| names_broken(l, w, true))).collect();
        assert!(f.is_empty(), "{what} names an agent:\n{}", f.join("\n"));
    }
}

/// The structural guard for kind 1 (B3): how a chat reaches the memory is never worked out from an entry's shape (its
/// history slot beside its memory route) anywhere in the Gateway but the one seam, `memory::capture_of`, whose flag-off
/// branch is today's reading (`agents-declare-route-and-label`).
#[test]
fn the_memory_route_is_read_in_one_place() {
    let r = root();
    for file in ["host/src/memory.rs", "host/src/server.rs", "host/src/dtview.rs", "host/src/sweep.rs", "host/src/main.rs", "host/src/about.rs"] {
        let mut text = std::fs::read_to_string(r.join(file)).unwrap();
        if file == "host/src/memory.rs" {
            let s = text.find("pub fn capture_of(").expect("memory.rs: the seam, capture_of");
            let e = s + text[s..].find("\n}\n").expect("its end");
            text.replace_range(s..e, "");
        }
        let f: Vec<String> = code(&text).into_iter().filter(|(_, l)| l.contains(".history.is_") && (l.contains("MemoryRoute") || l.contains("memory.label()"))).map(|(n, l)| format!("{file}:{n}: {}", l.trim())).collect();
        assert!(f.is_empty(), "the memory route worked out from an entry's shape outside the seam:\n{}", f.join("\n"));
    }
}

/// The structural guard for kind 4 (B15): the Gateway's code names no folder an entry names for its start, nor the option
/// naming a checkout an entry runs from, written with `-` or `_` (`harness-acp`, `harness_sessions`, `--harness-repo`): each
/// entry names its own (`StartFolders`, `Checkout`), and the Gateway finds them from the entries.
#[test]
fn the_gateway_names_no_agents_folders() {
    let mut words = BTreeSet::new();
    for d in agents::AGENTS {
        let f = d.start_folders;
        for w in f.program.into_iter().chain(f.sessions).chain(d.checkout.map(|c| c.option.trim_start_matches('-'))) {
            words.insert(w.to_lowercase());
            words.insert(w.to_lowercase().replace('-', "_"));
        }
    }
    assert!(words.contains("harness-acp") && words.contains("harness_sessions") && words.contains("harness-repo"), "{words:?}");
    let mut f = Vec::new();
    let mut stack = vec![root().join("host/src")];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|x| x == "rs") {
                for (n, line) in code(&std::fs::read_to_string(&p).unwrap()) {
                    if let Some(w) = words.iter().find(|w| line.to_lowercase().contains(w.as_str())) {
                        f.push(format!("{}:{n}: {w}: {}", p.display(), line.trim()));
                    }
                }
            }
        }
    }
    assert!(f.is_empty(), "the Gateway names an agent's folder:\n{}", f.join("\n"));
}

/// Every debt row is still needed (a difference stays only while it is real): each names a line the checks find, with
/// its finding and why.
#[test]
fn every_debt_row_is_needed() {
    let r = root();
    let mut all = scan(&r, "chat/src", "rs", false);
    all.extend(scan(&r, "host/src", "rs", false));
    all.extend(scan(&r, "host/src", "py", true));
    all.extend(scan(&r, "wire/src", "rs", true));
    all.extend(scan(&r, "agent-slots/src", "rs", true));
    let used: BTreeSet<usize> = all.iter().filter_map(|x| debt_of(&x.0, &x.3)).collect();
    let stale: Vec<String> = DEBT.iter().enumerate().filter(|(i, _)| !used.contains(i)).map(|(_, d)| format!("{}: {}", d.0, d.1)).collect();
    assert!(stale.is_empty(), "debt rows no line needs: take them out:\n{}", stale.join("\n"));
    assert!(DEBT.iter().all(|d| d.2.starts_with('E') && !d.3.trim().is_empty()), "every debt row names its finding and why");
}

/// Code after a file's tests is read: the check skips the test item itself, not the rest of the file.
/// The auditor's counterexample: chat/src/agents.rs's `permission_metas`, after its `#[cfg(test)] mod flag_tests`.
#[test]
fn code_after_a_test_module_is_read() {
    let text = "fn a() {}\n#[cfg(test)]\nmod flag_tests {\n    #[test]\n    fn t() {\n        let x = \"}\"; let y = '{';\n        let z = r#\"{ \"codex\" \"#;\n    }\n}\n\npub fn permission_metas() -> Vec<String> {\n    vec![\"codex\".to_owned()]\n}\n#[cfg(test)]\nuse std::io;\nlet after_use = \"claude\";\n#[cfg(not(test))]\nlet not_tests = \"codex\";\n";
    let c = code(text);
    let named: Vec<usize> = c.iter().filter(|(_, l)| names(l, "codex") || names(l, "claude")).map(|(n, _)| *n).collect();
    assert_eq!(named, vec![12, 16, 18], "{c:?}");
    assert!(code("#![cfg(test)]\nlet a = \"codex\";\n").is_empty());
}

/// The check finds what it should: a name in code, not in a comment, a test or a longer name.
#[test]
fn the_check_reads_code_only() {
    let c = code("let a = \"codex\"; // claude\n/// harness\nlet b = 1;\n#[cfg(test)]\nlet c = \"claude\";\n");
    assert_eq!(c.iter().map(|(n, l)| (*n, l.trim())).collect::<Vec<_>>(), vec![(1, "let a = \"codex\";"), (3, "let b = 1;")]);
    assert!(names("kind == \"codex\"", "codex"));
    assert!(!names("let codexviz = 1", "codex"));
    assert!(names("AgentKind::of(\"claude\")", "claude"));
    assert!(names("\"https://x\" == \"codex\"", "codex"));
    assert!(!names("reqwest::Client::builder()", "builder"));
    assert!(!names("[\"memory-builder\"]", "builder"));
    assert!(code("#[cfg(all(test, unix))]\nlet a = \"codex\";\n").is_empty());
    // A general phrase is not a name; the word on its own still is.
    let general = |l: &str| GENERAL_PHRASES.iter().fold(l.to_lowercase(), |l, g| l.replace(g, " "));
    assert!(!names(&general("\"Check agent harness\""), "harness"));
    assert!(names(&general("kind == \"harness\""), "harness"));
    // A path's part is not a name; joined names are, in the extended check only.
    assert!(!names("std::thread::Builder::new()", "builder"));
    assert!(!names("let x = \"agent-antigravity\"", "antigravity"));
    assert!(names_broken("let x = \"agent-antigravity\"", "antigravity", true));
    assert!(names_broken("def codex_pieces(root):", "codex", true));
    assert!(!names_broken("let codexviz = 1", "codex", true));
    let py = py_code("\"\"\"The check: claude\nand codex.\"\"\"\nx = 'codex'  # claude\ny = \"#\"\n");
    assert_eq!(py.iter().map(|(n, l)| (*n, l.trim())).collect::<Vec<_>>(), vec![(3, "x = 'codex'"), (4, "y = \"#\"")]);
}
