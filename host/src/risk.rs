//! Always allow by risk (`always-allow-by-risk`): a shell command is split into its parts and each part judged a safe
//! read, a change, dangerous, or unclear, inside or outside your projects. What Always allow can save for each part, and
//! whether Pioneer's saved rules already cover it.
//!
//! Default deny. A safe read is a known program with only the options on its own list, every spelling of them parsed
//! (combined short flags, attached values, `--x=y`), and plain operands. A word whose value is known only when it runs
//! (`$…`, `` `…` ``, `{a,b}`, `$'…'`), an option known to run other code, grammar the reader doesn't follow: unclear,
//! which always asks, Accept all included. Paths are resolved as the kernel resolves them (each symlink followed before
//! the `..` after it). No agent is named here.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use wire::{
    AgentId, Scope,
    perms::{Permissions, Risk, RiskCard, RiskPiece, RuleChip},
};

/// Longer than this: unclear (the design: "commands over 10,000 characters").
pub const MAX_LEN: usize = 10_000;
/// A word longer than any path can be: unclear.
const MAX_WORD: usize = 4096;
/// More parts than this, or nested deeper: unclear.
const MAX_PIECES: usize = 64;
const MAX_DEPTH: usize = 6;

/// Why a command can't be read clearly. Everything that returns it makes the whole command unclear.
type Unclear = String;

// ---- The shell, split ----

/// One word as the shell would see it: its text with the quoting taken off, and what the quoting left unknown.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Word {
    pub text: String,
    /// Some of it was quoted or escaped.
    pub quoted: bool,
    /// An unquoted `*`, `?` or `[`: it could become other words.
    pub glob: bool,
    /// A `$name`, `${…}`, `$( )`, `$(( ))` or backticks: its value is known only when it runs.
    pub expands: bool,
    /// An unquoted `~` at its start.
    pub tilde: bool,
    /// An unquoted `{a,b}` or `{1..3}`: it becomes several words.
    pub brace: bool,
    /// `$'…'` or `$"…"` quoting: escapes the reader does not decode.
    pub ansi: bool,
    /// For each character of `text`, whether it was quoted (a quoted `*`, `?` or `[` is plain text, never a wildcard).
    pub lit: Vec<bool>,
}

impl Word {
    fn q(&mut self, c: char) {
        self.text.push(c);
        self.lit.push(true);
    }
    fn u(&mut self, c: char) {
        self.text.push(c);
        self.lit.push(false);
    }
    /// It starts with an unquoted `*`, `?` or `[` (so it could expand to an option).
    fn wild_start(&self) -> bool {
        self.text.starts_with(['*', '?', '[']) && self.lit.first() != Some(&true)
    }
    /// The word as a wildcard pattern: quoted wildcard characters escaped. `None`: its quoting is not known (a word
    /// cut from another).
    fn pattern(&self) -> Option<String> {
        if self.lit.len() != self.text.chars().count() {
            return (!self.quoted).then(|| self.text.clone());
        }
        let mut out = String::new();
        for (c, l) in self.text.chars().zip(&self.lit) {
            if *l && matches!(c, '*' | '?' | '[' | ']' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        Some(out)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Redirect {
    pub op: String,
    /// The file; `None` for a duplicated descriptor (`2>&1`, `>&-`).
    pub target: Option<Word>,
}

/// One simple command (a part).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Simple {
    pub words: Vec<Word>,
    pub redirects: Vec<Redirect>,
    /// Its input comes from the part before it (`a | b`).
    pub piped_in: bool,
    /// `( … )`: a subshell's commands.
    pub subshell: Option<String>,
    /// Commands inside `$( )` and backticks (their words are unclear anyway).
    pub nested: Vec<String>,
    /// The part as written.
    pub text: String,
    /// The operator after it: `;` (or a new line), `&&`, `||`, `|`, `|&`, `&`, or empty at the end.
    pub then: String,
}

struct Lexer {
    c: Vec<char>,
    i: usize,
}

fn is_meta(ch: char) -> bool {
    matches!(ch, ' ' | '\t' | '\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')')
}

/// The index of the `)` that closes the `(` at `open`, minding quotes and escapes.
fn closing(c: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut j = open;
    while j < c.len() {
        match c[j] {
            '\\' => j += 1,
            '\'' => {
                j += 1;
                while j < c.len() && c[j] != '\'' {
                    j += 1;
                }
            }
            '"' => {
                j += 1;
                while j < c.len() && c[j] != '"' {
                    if c[j] == '\\' {
                        j += 1;
                    }
                    j += 1;
                }
            }
            '`' => {
                j += 1;
                while j < c.len() && c[j] != '`' {
                    if c[j] == '\\' {
                        j += 1;
                    }
                    j += 1;
                }
            }
            '(' => depth += 1,
            ')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(j);
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

impl Lexer {
    fn peek(&self, k: usize) -> Option<char> {
        self.c.get(self.i + k).copied()
    }

    /// `$…` at `self.i` (the `$` itself); `in_dq`: inside double quotes, where `$'` and `$"` are plain text.
    fn dollar(&mut self, w: &mut Word, nested: &mut Vec<String>, in_dq: bool) -> Result<(), Unclear> {
        match self.peek(1) {
            Some('(') => {
                let end = closing(&self.c, self.i + 1).ok_or("an unclosed $(")?;
                nested.push(self.c[self.i + 2..end].iter().collect());
                w.expands = true;
                self.i = end + 1;
            }
            Some('{') => {
                let mut j = self.i + 2;
                while j < self.c.len() && self.c[j] != '}' {
                    if matches!(self.c[j], '$' | '`' | '{' | '"' | '\'') {
                        return Err("an expansion inside ${…}".into());
                    }
                    j += 1;
                }
                if j >= self.c.len() {
                    return Err("an unclosed ${".into());
                }
                w.expands = true;
                self.i = j + 1;
            }
            Some('\'') if !in_dq => {
                let mut j = self.i + 2;
                while j < self.c.len() && self.c[j] != '\'' {
                    if self.c[j] == '\\' {
                        j += 1;
                    }
                    j += 1;
                }
                if j >= self.c.len() {
                    return Err("an unclosed $'".into());
                }
                for k in self.i + 2..j {
                    w.q(self.c[k]);
                }
                w.ansi = true;
                self.i = j + 1;
            }
            Some('"') if !in_dq => {
                // `$"…"`: a translated string; the `"` is read as a quote next.
                w.ansi = true;
                self.i += 1;
            }
            Some(ch) if ch.is_ascii_alphanumeric() || "_?#@*!$-".contains(ch) => {
                let mut j = self.i + 1;
                if ch.is_ascii_alphabetic() || ch == '_' {
                    while j < self.c.len() && (self.c[j].is_ascii_alphanumeric() || self.c[j] == '_') {
                        j += 1;
                    }
                } else {
                    j += 1;
                }
                w.expands = true;
                self.i = j;
            }
            _ => {
                if in_dq { w.q('$') } else { w.u('$') }
                self.i += 1;
            }
        }
        Ok(())
    }

    fn backtick(&mut self, w: &mut Word, nested: &mut Vec<String>) -> Result<(), Unclear> {
        let mut j = self.i + 1;
        let mut inner = String::new();
        while j < self.c.len() && self.c[j] != '`' {
            if self.c[j] == '\\' && j + 1 < self.c.len() {
                j += 1;
            }
            inner.push(self.c[j]);
            j += 1;
        }
        if j >= self.c.len() {
            return Err("unclosed backticks".into());
        }
        nested.push(inner);
        w.expands = true;
        self.i = j + 1;
        Ok(())
    }

    fn word(&mut self, nested: &mut Vec<String>) -> Result<Word, Unclear> {
        let mut w = Word::default();
        let start = self.i;
        while let Some(ch) = self.peek(0) {
            if is_meta(ch) {
                if ch == '(' && self.i > start {
                    return Err("a ( inside a word".into());
                }
                break;
            }
            match ch {
                '\\' => match self.peek(1) {
                    Some('\n') => self.i += 2,
                    Some(n) => {
                        w.q(n);
                        w.quoted = true;
                        self.i += 2;
                    }
                    None => return Err("a \\ at the end".into()),
                },
                '\'' => {
                    let mut j = self.i + 1;
                    while j < self.c.len() && self.c[j] != '\'' {
                        j += 1;
                    }
                    if j >= self.c.len() {
                        return Err("an unclosed '".into());
                    }
                    for k in self.i + 1..j {
                        w.q(self.c[k]);
                    }
                    w.quoted = true;
                    self.i = j + 1;
                }
                '"' => {
                    w.quoted = true;
                    self.i += 1;
                    loop {
                        match self.peek(0) {
                            None => return Err("an unclosed \"".into()),
                            Some('"') => {
                                self.i += 1;
                                break;
                            }
                            Some('\\') => match self.peek(1) {
                                Some(n @ ('$' | '`' | '"' | '\\')) => {
                                    w.q(n);
                                    self.i += 2;
                                }
                                Some('\n') => self.i += 2,
                                _ => {
                                    w.q('\\');
                                    self.i += 1;
                                }
                            },
                            Some('$') => self.dollar(&mut w, nested, true)?,
                            Some('`') => self.backtick(&mut w, nested)?,
                            Some(o) => {
                                w.q(o);
                                self.i += 1;
                            }
                        }
                    }
                }
                '$' => self.dollar(&mut w, nested, false)?,
                '`' => self.backtick(&mut w, nested)?,
                '*' | '?' | '[' => {
                    w.glob = true;
                    w.u(ch);
                    self.i += 1;
                }
                '{' => {
                    let rest: String = self.c[self.i..].iter().take_while(|c| !is_meta(**c)).collect();
                    if let Some(close) = rest.find('}') {
                        if rest[..close].contains(',') || rest[..close].contains("..") {
                            w.brace = true;
                        }
                    }
                    w.u(ch);
                    self.i += 1;
                }
                '~' if self.i == start => {
                    w.tilde = true;
                    w.u(ch);
                    self.i += 1;
                }
                _ => {
                    w.u(ch);
                    self.i += 1;
                }
            }
        }
        Ok(w)
    }
}

/// A command split into its simple parts, in order. `Err`: it cannot be read clearly (and so always asks).
pub fn split(src: &str) -> Result<Vec<Simple>, Unclear> {
    if src.chars().count() > MAX_LEN {
        return Err("longer than 10,000 characters".into());
    }
    if src.chars().any(|c| (c.is_control() && c != '\n' && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}' | '\u{202e}' | '\u{200b}')) {
        return Err("a control character".into());
    }
    let mut lx = Lexer { c: src.chars().collect(), i: 0 };
    let mut pieces: Vec<Simple> = Vec::new();
    let mut cur = Simple::default();
    let mut start = 0usize;
    let mut needs_more = false;
    let finish = |lx: &Lexer, cur: &mut Simple, start: &mut usize, pieces: &mut Vec<Simple>| {
        let empty = cur.words.is_empty() && cur.redirects.is_empty() && cur.subshell.is_none();
        let mut done = std::mem::take(cur);
        if !empty {
            done.text = lx.c[*start..lx.i.min(lx.c.len())].iter().collect::<String>().trim().to_owned();
            pieces.push(done);
        }
        *start = lx.i;
        !empty
    };
    loop {
        while matches!(lx.peek(0), Some(' ' | '\t')) {
            lx.i += 1;
        }
        let Some(ch) = lx.peek(0) else { break };
        if cur.words.is_empty() && cur.redirects.is_empty() && cur.subshell.is_none() {
            start = lx.i;
        }
        match ch {
            '\n' | ';' => {
                if ch == ';' && matches!(lx.peek(1), Some(';' | '&')) {
                    return Err("a case statement".into());
                }
                let had = finish(&lx, &mut cur, &mut start, &mut pieces);
                if needs_more && !had {
                    return Err("nothing after && or ||".into());
                }
                if had {
                    needs_more = false;
                    if let Some(last) = pieces.last_mut() {
                        last.then = ";".into();
                    }
                }
                lx.i += 1;
            }
            '&' | '|' => {
                let two = lx.peek(1);
                if ch == '&' && two == Some('>') {
                    redirect(&mut lx, &mut cur, None)?;
                    continue;
                }
                let had = finish(&lx, &mut cur, &mut start, &mut pieces);
                if !had {
                    return Err(format!("nothing before {ch}"));
                }
                let op_len = if two == Some(ch) || (ch == '|' && two == Some('&')) { 2 } else { 1 };
                if let Some(last) = pieces.last_mut() {
                    last.then = lx.c[lx.i..lx.i + op_len].iter().collect();
                }
                needs_more = !(ch == '&' && op_len == 1);
                cur.piped_in = ch == '|' && (op_len == 1 || two == Some('&'));
                lx.i += op_len;
            }
            '(' => {
                if !(cur.words.is_empty() && cur.subshell.is_none()) {
                    return Err("a ( in an odd place".into());
                }
                let end = closing(&lx.c, lx.i).ok_or("an unclosed (")?;
                cur.subshell = Some(lx.c[lx.i + 1..end].iter().collect());
                lx.i = end + 1;
            }
            ')' => return Err("a ) with no (".into()),
            '#' if cur.words.is_empty() || matches!(lx.c.get(lx.i.wrapping_sub(1)), Some(' ' | '\t')) => {
                while !matches!(lx.peek(0), None | Some('\n')) {
                    lx.i += 1;
                }
            }
            '<' | '>' => {
                if lx.peek(1) == Some('(') {
                    return Err("a process substitution".into());
                }
                redirect(&mut lx, &mut cur, None)?;
            }
            _ => {
                let mut nested = Vec::new();
                let w = lx.word(&mut nested)?;
                cur.nested.extend(nested);
                if matches!(lx.peek(0), Some('<' | '>')) && !w.quoted && !w.text.is_empty() && w.text.chars().all(|c| c.is_ascii_digit()) {
                    redirect(&mut lx, &mut cur, Some(w.text))?;
                    continue;
                }
                if cur.subshell.is_some() {
                    return Err("words after a subshell".into());
                }
                cur.words.push(w);
            }
        }
        if pieces.len() > MAX_PIECES {
            return Err("too many parts".into());
        }
    }
    let had = finish(&lx, &mut cur, &mut start, &mut pieces);
    if needs_more && !had {
        return Err("nothing after && or ||".into());
    }
    Ok(pieces)
}

fn redirect(lx: &mut Lexer, cur: &mut Simple, fd: Option<String>) -> Result<(), Unclear> {
    let mut op = fd.unwrap_or_default();
    if lx.peek(0) == Some('&') {
        op.push('&');
        lx.i += 1;
    }
    let first = lx.peek(0).ok_or("a redirect with no target")?;
    op.push(first);
    lx.i += 1;
    match (first, lx.peek(0)) {
        ('<', Some('<')) => {
            return Err(if lx.peek(1) == Some('<') { "a here-string" } else { "a here-document" }.into());
        }
        ('>', Some(n @ ('>' | '|' | '&'))) | ('<', Some(n @ ('>' | '&'))) => {
            op.push(n);
            lx.i += 1;
            if n == '>' && lx.peek(0) == Some('&') {
                return Err("an odd redirect".into());
            }
        }
        _ => {}
    }
    while matches!(lx.peek(0), Some(' ' | '\t')) {
        lx.i += 1;
    }
    if matches!(lx.peek(0), None | Some('\n' | ';' | '&' | '|' | '<' | '>' | '(' | ')')) {
        return Err("a redirect with no target".into());
    }
    let mut nested = Vec::new();
    let t = lx.word(&mut nested)?;
    cur.nested.extend(nested);
    let dup = op.ends_with(">&") || op.ends_with("<&");
    let target = if dup && !t.text.is_empty() && (t.text == "-" || t.text.chars().all(|c| c.is_ascii_digit())) { None } else { Some(t) };
    cur.redirects.push(Redirect { op, target });
    Ok(())
}

// ---- Where a command runs ----

/// Your projects and the folders a command starts in.
#[derive(Debug, Clone)]
pub struct Places {
    /// Each a resolved folder (symlinks followed).
    pub projects: Vec<PathBuf>,
    pub home: PathBuf,
    /// Where the command starts.
    pub cwd: PathBuf,
    /// Each agent's own folder (`~/.<agent>`, or where its variable moves it), resolved: a change there is dangerous.
    pub agent_folders: Vec<PathBuf>,
    /// Pioneer's configured mailbox directory (`PIONEER_CHAT_MAILBOX` or `MailConfig.folder`), resolved.
    /// Under `harness-phase1-permissions`, editing/writing `.md` files inside it (`<mailbox>/*.md` or
    /// `<mailbox>/to-<name>/*.md`) is `Risk::Changes` rather than `Risk::Dangerous`.
    pub mailbox: Option<PathBuf>,
}

fn mailbox_from_env(home: &Path) -> Option<PathBuf> {
    let s = std::env::var(crate::mail::FOLDER_ENV).ok()?;
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let p = match s.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(s),
    };
    let p = if p.is_relative() { std::env::current_dir().map(|d| d.join(&p)).unwrap_or(p) } else { p };
    Some(resolved(&p))
}

impl Places {
    /// The chat's folder (the start) and the folders explicitly added in Settings, each resolved.
    /// Does not blindly expand arbitrary sibling `git worktree list` entries into trusted project roots.
    pub fn new(folder: &Path, added: &[String], worktrees: &[PathBuf], home: &Path) -> Self {
        let _ = worktrees;
        let mut projects: Vec<PathBuf> = std::iter::once(folder.to_path_buf())
            .chain(added.iter().map(PathBuf::from))
            .filter(|p| p.is_absolute())
            .map(|p| resolved(&p))
            .filter(|p| p.parent().is_some())
            .collect();
        projects.dedup();
        let agent_folders = crate::agent::home().folders.into_iter().map(|(_, d)| resolved(&d)).collect();
        let mailbox = mailbox_from_env(home);
        Self { projects, home: resolved(home), cwd: resolved(folder), agent_folders, mailbox }
    }

    pub fn inside(&self, p: &Path) -> bool {
        self.projects.iter().any(|r| p.starts_with(r))
    }
}

/// The path as the kernel would reach it: from the root, one component at a time, each symlink followed when it is
/// met, so a `..` after a symlink leaves the symlink's target, not the folder it sits in. Components that don't exist
/// are kept as written.
pub fn resolved(p: &Path) -> PathBuf {
    let mut queue: VecDeque<OsString> = p
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_owned()),
            Component::ParentDir => Some(OsString::from("..")),
            _ => None,
        })
        .collect();
    let mut out = PathBuf::from("/");
    let mut hops = 0;
    while let Some(c) = queue.pop_front() {
        if c == ".." {
            out.pop();
            continue;
        }
        out.push(&c);
        if let Ok(target) = std::fs::read_link(&out) {
            hops += 1;
            if hops > 40 {
                // A loop: kept as written (it cannot be reached).
                return p.to_path_buf();
            }
            out.pop();
            if target.is_absolute() {
                out = PathBuf::from("/");
            }
            let parts: Vec<OsString> = target
                .components()
                .filter_map(|c| match c {
                    Component::Normal(n) => Some(n.to_owned()),
                    Component::ParentDir => Some(OsString::from("..")),
                    _ => None,
                })
                .collect();
            for part in parts.into_iter().rev() {
                queue.push_front(part);
            }
        }
    }
    out
}

/// Where a word with no wildcard points, from `cwd`. A wildcard: `None` (see [`paths_of`]).
fn path_of(w: &Word, cwd: &Path, home: &Path) -> Option<PathBuf> {
    if w.expands || w.ansi || w.brace || w.glob {
        return None;
    }
    let mut text = w.text.clone();
    if w.tilde {
        if text == "~" || text.starts_with("~/") {
            text = format!("{}{}", home.display(), &text[1..]);
        } else {
            return None;
        }
    }
    let p = if Path::new(&text).is_absolute() { PathBuf::from(&text) } else { cwd.join(&text) };
    Some(resolved(&p))
}

/// `pat` matches `name` as the shell's wildcards do (`*`, `?`, `[…]`). A leading `.` is matched only by a `.` or a
/// `[…]` (counted as able to: the reader is cautious).
fn fnmatch(pat: &[char], name: &[char], start: bool) -> bool {
    if start && name.first() == Some(&'.') && matches!(pat.first(), Some('*' | '?')) {
        return false;
    }
    match pat.first() {
        None => name.is_empty(),
        Some('*') => {
            let rest = &pat[pat.iter().take_while(|c| **c == '*').count()..];
            (0..=name.len()).any(|k| fnmatch(rest, &name[k..], false))
        }
        Some('?') => !name.is_empty() && fnmatch(&pat[1..], &name[1..], false),
        // A quoted character: itself.
        Some('\\') if pat.len() > 1 => name.first() == Some(&pat[1]) && fnmatch(&pat[2..], &name[1..], false),
        Some('[') => {
            let neg = matches!(pat.get(1), Some('!' | '^'));
            let from = if neg { 2 } else { 1 };
            let Some(end) = pat.iter().enumerate().skip(from + 1).find(|(_, c)| **c == ']').map(|(k, _)| k) else {
                return name.first() == Some(&'[') && fnmatch(&pat[1..], &name[1..], false);
            };
            let Some(&c) = name.first() else { return false };
            let set = &pat[from..end];
            let mut hit = false;
            let mut k = 0;
            while k < set.len() {
                if k + 2 < set.len() && set[k + 1] == '-' {
                    hit |= set[k] <= c && c <= set[k + 2];
                    k += 3;
                } else {
                    hit |= set[k] == c;
                    k += 1;
                }
            }
            hit != neg && fnmatch(&pat[end + 1..], &name[1..], false)
        }
        Some(p) => name.first() == Some(p) && fnmatch(&pat[1..], &name[1..], false),
    }
}

fn is_glob(c: &str) -> bool {
    c.contains(['*', '?', '['])
}

/// The wildcards in a pattern that are not escaped.
fn wild_count(pat: &str) -> usize {
    let mut n = 0;
    let mut esc = false;
    for c in pat.chars() {
        if esc {
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if matches!(c, '*' | '?' | '[') {
            n += 1;
        }
    }
    n
}

fn unescape(pat: &str) -> String {
    let mut out = String::new();
    let mut esc = false;
    for c in pat.chars() {
        if c == '\\' && !esc {
            esc = true;
            continue;
        }
        esc = false;
        out.push(c);
    }
    out
}

/// Every path a word names, wildcards expanded as the shell would now. A wildcard that could name `.`, `..`, a secret or
/// a sensitive file can't be read clearly (what it reaches is not what it shows).
fn paths_of(w: &Word, cwd: &Path, places: &Places) -> Result<Vec<PathBuf>, Unclear> {
    if !w.glob {
        return path_of(w, cwd, &places.home).map(|p| vec![p]).ok_or_else(|| "a path known only when it runs".into());
    }
    if w.expands || w.ansi || w.brace || (w.tilde && !(w.text == "~" || w.text.starts_with("~/"))) {
        return Err("a path known only when it runs".into());
    }
    let pattern = w.pattern().ok_or("a wildcard whose quoting is not known")?;
    let text = if w.tilde { format!("{}{}", places.home.display(), &pattern[1..]) } else { pattern };
    let comps: Vec<&str> = text.split('/').filter(|c| !c.is_empty()).collect();
    if comps.iter().map(|c| wild_count(c)).sum::<usize>() > 16 {
        return Err("too many wildcards".into());
    }
    let mut risky: Vec<String> = vec![".".into(), "..".into()];
    for list in [SENSITIVE_DIRS, SENSITIVE_FILES, SECRET_DIRS, SECRET_FILES] {
        // The dot names: a wildcard never names them as it stands, but they can appear before it runs.
        risky.extend(list.iter().filter_map(|n| n.split('/').next()).filter(|n| n.starts_with('.')).map(str::to_owned));
    }
    risky.extend(places.agent_folders.iter().filter_map(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()));
    for c in comps.iter().filter(|c| wild_count(c) > 0) {
        let pat: Vec<char> = c.chars().collect();
        if let Some(r) = risky.iter().find(|r| fnmatch(&pat, &r.chars().collect::<Vec<_>>(), true)) {
            return Err(format!("a wildcard that could name {r}"));
        }
    }
    let base = if text.starts_with('/') { PathBuf::from("/") } else { cwd.to_path_buf() };
    let mut cur = vec![base.clone()];
    for c in &comps {
        let mut next = Vec::new();
        for d in &cur {
            if wild_count(c) > 0 {
                let pat: Vec<char> = c.chars().collect();
                let Ok(rd) = std::fs::read_dir(d) else { continue };
                for e in rd.flatten() {
                    let name: Vec<char> = e.file_name().to_string_lossy().chars().collect();
                    if fnmatch(&pat, &name, true) {
                        next.push(d.join(e.file_name()));
                    }
                }
            } else {
                next.push(d.join(unescape(c)));
            }
            if next.len() > 2000 {
                return Err("a wildcard that names too many files".into());
            }
        }
        cur = next;
    }
    if cur.is_empty() {
        // Nothing matches: the shell passes the word as it is.
        cur.push(base.join(unescape(&text).trim_start_matches('/')));
    }
    Ok(cur.iter().map(|p| resolved(p)).collect())
}

fn looks_like_path(w: &Word) -> bool {
    w.tilde || w.text.contains('/') || w.text.starts_with('.')
}

// ---- Judged ----

/// What would cover one part.
#[derive(Debug, Clone, PartialEq)]
pub enum Cover {
    /// The "safe reads" rule.
    SafeReads,
    /// A rule for its program and subcommand (`norm`), or its exact words.
    Rule { norm: Vec<String> },
    /// "read files in <folder>" for each of these.
    ReadIn(Vec<PathBuf>),
    /// Project file edits (`harness-phase1-permissions`).
    Edits,
    /// An MCP tool call (`harness-phase1-permissions`): matches exact tool or server-wide rule.
    Mcp { server: String, tool: String },
    /// Nothing: it asks every time (or Accept all).
    Never,
}

/// One part, judged.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    pub text: String,
    pub risk: Risk,
    pub reason: String,
    pub cover: Cover,
    /// What Always allow could save, the default first (none: nothing can be saved).
    pub chips: Vec<RuleChip>,
}

/// A command, judged part by part. `unclear`: it could not be read clearly; it always asks.
#[derive(Debug, Clone, PartialEq)]
pub struct Judged {
    pub parts: Vec<Verdict>,
    pub unclear: Option<String>,
}

impl Judged {
    pub fn risk(&self) -> Risk {
        if self.unclear.is_some() {
            return Risk::Unclear;
        }
        self.parts.iter().map(|p| p.risk).max().unwrap_or(Risk::SafeRead)
    }

    /// The riskiest part's reason.
    pub fn reason(&self) -> String {
        if let Some(u) = &self.unclear {
            return format!("can't be read clearly: {u}");
        }
        let top = self.risk();
        self.parts.iter().find(|p| p.risk == top && !p.reason.is_empty()).map(|p| p.reason.clone()).unwrap_or_default()
    }
}

/// Always dangerous, whatever follows.
const ADMIN: &[&str] = &[
    "sudo", "su", "doas", "pkexec", "run0", "dd", "mount", "umount", "systemctl", "reboot", "shutdown", "halt", "poweroff", "pkill", "killall", "chown",
    "chgrp", "fdisk", "parted", "wipefs", "iptables", "nft", "ufw", "launchctl", "visudo", "passwd", "useradd", "userdel", "usermod", "crontab", "chroot",
    "nsenter", "unshare", "insmod", "rmmod", "modprobe", "sysctl", "at", "batch",
];
const DELETES: &[&str] = &["rm", "rmdir", "unlink", "shred", "srm"];
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish", "csh", "tcsh"];
const INTERPRETERS: &[&str] = &["python", "python2", "python3", "node", "nodejs", "ruby", "perl", "php", "lua", "Rscript", "osascript", "tclsh", "expect"];
const AWKS: &[&str] = &["awk", "gawk", "mawk", "nawk"];
/// Shell builtins that change what later parts run: unclear.
const SHELL_STATE: &[&str] = &[
    "export", "unset", "declare", "typeset", "readonly", "local", "alias", "unalias", "shopt", "trap", "hash", "enable", "let", "read", "mapfile",
    "readarray", "getopts", "eval", "exec", "function", "coproc", "case", "select", "complete", "bind", "fc", "history", "ulimit", "umask", "disown",
];
/// Programs whose first plain word is a subcommand.
const SUBCOMMANDS: &[&str] = &[
    "git", "cargo", "npm", "pnpm", "yarn", "bun", "docker", "podman", "kubectl", "go", "uv", "pip", "pip3", "poetry", "pdm", "hatch", "gh", "rustup",
    "dotnet", "just", "terraform", "helm", "brew", "apt", "apt-get", "dnf", "mix", "bundle", "rake", "gradle", "mvn", "flutter", "dart", "swift", "zig",
    "nix", "conda", "mise", "direnv", "devbox", "dx", "trunk", "wasm-pack", "cmake", "tmux", "npx", "bunx", "pipx", "uvx", "rails", "gem",
];
/// Never a rule on the bare program (a chip of these alone would cover anything they run).
const NO_WIDEN: &[&str] = &[
    "git", "rm", "sh", "bash", "zsh", "dash", "npx", "bunx", "pnpx", "uv", "uvx", "pipx", "poetry", "pdm", "hatch", "npm", "pnpm", "yarn", "bun", "docker",
    "podman", "direnv", "python", "python3", "node", "ruby", "perl", "php", "env", "find", "kubectl", "terraform", "gh", "make", "gmake", "cargo", "sed", "go",
    "pip", "pip3", "curl", "wget", "deno", "systemctl",
];
/// Variables a command may set before it without asking: none changes what runs or where it looks for code.
const SAFE_VARS: &[&str] = &["RUST_LOG", "RUST_BACKTRACE", "NO_COLOR", "CI", "TZ", "FORCE_COLOR", "COLUMNS"];
/// Folders and files whose change is dangerous. Besides these, each agent's own folder: [`Places::agent_folders`].
const SENSITIVE_DIRS: &[&str] = &[".git", ".ssh", ".gnupg", ".aws", ".husky", ".config/git", ".agents", ".vscode", ".idea", ".cargo", ".devcontainer"];
const SENSITIVE_FILES: &[&str] = &[".mcp.json", ".gitconfig", ".gitmodules", ".gitattributes", ".bashrc", ".bash_profile", ".zshrc", ".zprofile", ".profile", ".envrc", ".npmrc", ".bash_logout", ".zshenv", ".inputrc", "sitecustomize.py", "usercustomize.py", ".pre-commit-config.yaml", ".pnpmfile.cjs"];
/// Folders and files whose reading is dangerous (secrets), outside your projects; changing them anywhere is too.
/// Besides these, each agent's own folder ([`Places::agent_folders`]) and another process's `/proc` entries.
const SECRET_DIRS: &[&str] = &[".ssh", ".gnupg", ".aws", ".password-store", ".kube", ".docker", ".config/gh", ".config/gcloud", ".config/hub", ".azure"];
const SECRET_FILES: &[&str] = &[".git-credentials", ".npmrc", ".netrc", ".pypirc", ".pgpass", ".yarnrc", ".yarnrc.yml", ".vault-token"];
/// What `python -m` may run by a rule: test and check tools.
const PYTHON_MODULES: &[&str] = &["pytest", "unittest", "mypy", "ruff", "black", "compileall", "flake8", "pylint", "isort", "pyright", "doctest"];
const STD_BINS: &[&str] = &["/bin", "/usr/bin", "/usr/local/bin", "/sbin", "/usr/sbin", "/usr/local/sbin", "/opt/homebrew/bin"];

/// Options that make a program run other code: unclear wherever they appear (abbreviated long options included).
const RUNS_CODE: &[(&str, &[&str])] = &[
    ("rg", &["--pre", "--hostname-bin"]),
    ("fd", &["-x", "-X", "--exec", "--exec-batch"]),
    ("fdfind", &["-x", "-X", "--exec", "--exec-batch"]),
    ("sort", &["--compress-program"]),
    ("git", &["--exec", "--open-files-in-pager", "--upload-pack", "--receive-pack", "--ext-diff", "--exec-path", "--config-env", "--template", "--textconv"]),
    ("tar", &["--to-command", "--use-compress-program", "-I", "--checkpoint-action", "--info-script", "--new-volume-script", "-F"]),
    ("rsync", &["-e", "--rsh", "--rsync-path"]),
    ("make", &["-f", "--file", "--makefile", "-C", "--directory", "--eval", "-E", "-I", "--include-dir"]),
    ("gmake", &["-f", "--file", "--makefile", "-C", "--directory", "--eval", "-E", "-I", "--include-dir"]),
    ("cargo", &["--config", "-Z"]),
    ("npm", &["-c", "--call", "--script-shell", "--node-options"]),
    ("pnpm", &["-c", "--call", "--script-shell", "--node-options", "--shell-mode"]),
    ("yarn", &["-c", "--call", "--script-shell", "--node-options"]),
    ("bun", &["-c", "--call", "--script-shell", "--preload", "-r"]),
    ("npx", &["-c", "--call", "--node-options"]),
    ("bunx", &["-c", "--call"]),
    ("man", &["-P", "--pager", "-H", "--html"]),
    ("zip", &["-T", "-TT", "--unzip-command"]),
    ("curl", &["-K", "--config"]),
    ("wget", &["-e", "--execute", "--use-askpass"]),
    ("ssh", &["-o", "-F"]),
    ("scp", &["-o", "-F", "-S"]),
    ("docker", &["-H", "--host", "--context", "--config"]),
    ("podman", &["-H", "--host", "--context", "--config", "--url"]),
    ("less", &[]),
    ("tree", &["-R"]),
    ("date", &["-s", "--set"]),
    ("env", &["-S", "--split-string"]),
];

fn table<'a>(t: &'a [(&str, &'a [&'a str])], prog: &str) -> &'a [&'a str] {
    t.iter().find(|(p, _)| *p == prog).map(|(_, o)| *o).unwrap_or(&[])
}

/// The first of `names` (`-x`, `--long`) used in `args` (before a `--`): a long one by its name or an abbreviation of
/// it, a short one anywhere in a group of short options.
fn uses(args: &[Word], names: &[&str]) -> Option<String> {
    for a in args {
        let t = a.text.as_str();
        if t == "--" {
            break;
        }
        if let Some(long) = t.strip_prefix("--") {
            let name = long.split('=').next().unwrap_or("");
            if let Some(n) = names.iter().find(|n| n.strip_prefix("--").is_some_and(|full| full == name || (name.len() >= 2 && full.starts_with(name)))) {
                return Some((*n).to_owned());
            }
        } else if let Some(group) = t.strip_prefix('-') {
            if let Some(n) = names.iter().find(|n| n.len() == 2 && !n.starts_with("--") && group.contains(&n[1..])) {
                return Some((*n).to_owned());
            }
        }
    }
    None
}

/// The values `args` give the options `names`, as words.
fn values_of(args: &[Word], names: &[&str]) -> Vec<Word> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let t = a.text.as_str();
        if t == "--" {
            break;
        }
        if let Some(long) = t.strip_prefix("--") {
            let (name, v) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
            if names.iter().any(|n| n.strip_prefix("--").is_some_and(|full| full == name || (name.len() >= 2 && full.starts_with(name)))) {
                match v {
                    Some(v) => out.push(Word { text: v.to_owned(), ..a.clone() }),
                    None => {
                        if let Some(n) = args.get(i + 1) {
                            out.push(n.clone());
                            i += 1;
                        }
                    }
                }
            }
        } else if let Some(group) = t.strip_prefix('-') {
            if let Some(at) = group.char_indices().find(|(_, c)| names.iter().any(|n| n.len() == 2 && !n.starts_with("--") && n[1..].starts_with(*c))).map(|(k, c)| k + c.len_utf8()) {
                let rest = &group[at..];
                if rest.is_empty() {
                    if let Some(n) = args.get(i + 1) {
                        out.push(n.clone());
                        i += 1;
                    }
                } else {
                    out.push(Word { text: rest.to_owned(), ..a.clone() });
                }
            }
        }
        i += 1;
    }
    out
}

// ---- Options, parsed as the program would ----

#[derive(Clone, Copy, PartialEq)]
enum Ops {
    /// Operands are files or folders.
    Paths,
    /// The first operand is a pattern (unless one was given by an option), the rest files.
    PatternThenPaths,
    /// Operands are never files.
    None,
}

/// The options a program may be given and still be a safe read: anything else is not one.
#[derive(Clone, Copy)]
struct Spec {
    /// Short options with no value.
    short: &'static str,
    /// Short options with a value (attached or the next word).
    val: &'static str,
    /// Short options with an optional attached value.
    opt: &'static str,
    long: &'static [&'static str],
    long_val: &'static [&'static str],
    /// Long options with an optional value, given only with `=` (`--in-place=.bak`, `--iso-8601=date`).
    long_opt: &'static [&'static str],
    /// Options whose value is a pattern or text, never a file.
    pat: &'static [&'static str],
    /// Options whose value is always a file read.
    paths: &'static [&'static str],
    ops: Ops,
    /// `-5` (a count).
    digits: bool,
}

const SPEC: Spec = Spec { short: "", val: "", opt: "", long: &[], long_val: &[], long_opt: &[], pat: &[], paths: &[], ops: Ops::Paths, digits: false };

/// A long option's full name as the program reads it: the exact name, else the one name it abbreviates (GNU
/// `getopt_long` and git both take a unique abbreviation). `None`: unknown or ambiguous.
fn long_name(name: &str, s: &Spec) -> Option<&'static str> {
    let all = || s.long.iter().chain(s.long_val).chain(s.long_opt).copied();
    if let Some(n) = all().find(|n| *n == name) {
        return Some(n);
    }
    let mut hits: Vec<&'static str> = all().filter(|n| !name.is_empty() && n.starts_with(name)).collect();
    hits.sort_unstable();
    hits.dedup();
    (hits.len() == 1).then(|| hits[0])
}

#[derive(Debug)]
enum Arg<'a> {
    Opt(String, Option<Word>),
    Operand(&'a Word),
}

/// `args` parsed by `s`: `Err` names the first option not on its list.
fn parse<'a>(args: &'a [Word], s: &Spec) -> Result<Vec<Arg<'a>>, String> {
    parse_from(args, s, false).map(|(a, _)| a)
}

/// `args` parsed by `s`. `stop`: options end at the first operand (a wrapper's, before the command it runs), and the
/// index returned is that operand's (or the word after `--`).
fn parse_from<'a>(args: &'a [Word], s: &Spec, stop: bool) -> Result<(Vec<Arg<'a>>, usize), String> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut rest = false;
    while i < args.len() {
        let a = &args[i];
        let t = a.text.as_str();
        if rest || t == "-" || !t.starts_with('-') {
            if stop {
                return Ok((out, i));
            }
            out.push(Arg::Operand(a));
            i += 1;
            continue;
        }
        if t == "--" {
            if stop {
                return Ok((out, i + 1));
            }
            rest = true;
            i += 1;
            continue;
        }
        if let Some(long) = t.strip_prefix("--") {
            let (given, v) = long.split_once('=').map_or((long, None), |(n, v)| (n, Some(v)));
            let name = long_name(given, s).ok_or(format!("--{given}"))?;
            let opt = format!("--{name}");
            match v {
                Some(v) if s.long_val.contains(&name) || s.long_opt.contains(&name) => out.push(Arg::Opt(opt, Some(Word { text: v.to_owned(), ..a.clone() }))),
                Some(_) => return Err(opt),
                None if s.long.contains(&name) || s.long_opt.contains(&name) => out.push(Arg::Opt(opt, None)),
                None if s.long_val.contains(&name) => {
                    i += 1;
                    let v = args.get(i).ok_or(opt.clone())?;
                    out.push(Arg::Opt(opt, Some(v.clone())));
                }
                None => return Err(opt),
            }
            i += 1;
            continue;
        }
        let cs: Vec<char> = t[1..].chars().collect();
        if s.digits && cs.iter().all(|c| c.is_ascii_digit()) {
            out.push(Arg::Opt("-N".into(), Some(Word { text: cs.iter().collect(), ..a.clone() })));
            i += 1;
            continue;
        }
        let mut k = 0;
        while k < cs.len() {
            let c = cs[k];
            let name = format!("-{c}");
            if s.short.contains(c) {
                out.push(Arg::Opt(name, None));
                k += 1;
            } else if s.val.contains(c) {
                let rest: String = cs[k + 1..].iter().collect();
                let v = if rest.is_empty() {
                    i += 1;
                    args.get(i).ok_or(name.clone())?.clone()
                } else {
                    Word { text: rest, ..a.clone() }
                };
                out.push(Arg::Opt(name, Some(v)));
                k = cs.len();
            } else if s.opt.contains(c) {
                let rest: String = cs[k + 1..].iter().collect();
                out.push(Arg::Opt(name, (!rest.is_empty()).then(|| Word { text: rest, ..a.clone() })));
                k = cs.len();
            } else {
                return Err(name);
            }
        }
        i += 1;
    }
    Ok((out, i))
}

const LS_LONG: &[&str] = &[
    "all", "almost-all", "human-readable", "recursive", "reverse", "directory", "classify", "inode", "size", "numeric-uid-gid", "dereference",
    "group-directories-first", "full-time", "no-group", "quote-name", "literal", "color", "si", "kibibytes", "author", "escape", "hyperlink",
];
const GREP_LONG: &[&str] = &[
    "ignore-case", "no-ignore-case", "extended-regexp", "fixed-strings", "basic-regexp", "perl-regexp", "word-regexp", "line-regexp", "invert-match",
    "count", "files-with-matches", "files-without-match", "line-number", "no-filename", "with-filename", "only-matching", "recursive",
    "dereference-recursive", "quiet", "silent", "no-messages", "null", "null-data", "text", "color", "colour", "byte-offset", "initial-tab",
];
const RG_LONG: &[&str] = &[
    "ignore-case", "smart-case", "case-sensitive", "fixed-strings", "word-regexp", "line-regexp", "invert-match", "count", "count-matches",
    "files-with-matches", "files-without-match", "line-number", "no-line-number", "with-filename", "no-filename", "only-matching", "quiet", "hidden",
    "no-ignore", "no-ignore-vcs", "no-ignore-dot", "no-ignore-parent", "follow", "files", "type-list", "json", "vimgrep", "heading", "no-heading",
    "column", "trim", "multiline", "multiline-dotall", "pcre2", "stats", "null", "sort-files", "no-messages", "unrestricted", "text", "binary",
    "no-config", "passthru", "debug", "pretty", "no-require-git", "crlf", "glob-case-insensitive", "one-file-system",
];
const LOG_LONG: &[&str] = &[
    "oneline", "graph", "stat", "shortstat", "numstat", "name-only", "name-status", "all", "decorate", "no-decorate", "reverse", "first-parent",
    "no-merges", "merges", "patch", "no-patch", "abbrev-commit", "no-abbrev-commit", "full-history", "follow", "date-order", "topo-order",
    "author-date-order", "summary", "color", "no-color", "raw", "source", "walk-reflogs", "left-right", "cherry-pick", "cherry-mark", "branches",
    "tags", "remotes", "relative-date", "full-diff", "no-renames", "ignore-all-space", "ignore-space-change", "word-diff", "minimal", "check",
    "cached", "staged", "quiet", "exit-code", "binary", "full-index", "histogram", "patience", "find-renames", "no-ext-diff", "no-textconv",
    "show-signature", "boundary", "simplify-by-decoration", "dirstat", "compact-summary", "ignore-blank-lines", "no-prefix", "irreversible-delete",
    "unified", "no-walk", "children", "parents", "mailmap", "use-mailmap",
];
const LOG_VAL: &[&str] = &[
    "format", "pretty", "max-count", "since", "until", "after", "before", "author", "committer", "grep", "date", "skip", "decorate", "abbrev",
    "color", "diff-filter", "stat", "word-diff", "unified", "relative", "src-prefix", "dst-prefix", "find-renames", "diff-algorithm", "color-moved",
    "dirstat", "branches", "tags", "remotes", "max-parents", "min-parents", "encoding", "no-walk", "stat-width", "stat-count",
];
const GIT_PAT: &[&str] = &[
    "-S", "-G", "--grep", "--author", "--committer", "--format", "--pretty", "--since", "--until", "--after", "--before", "--date", "--src-prefix",
    "--dst-prefix", "--relative", "--branches", "--tags", "--remotes",
];

/// The safe-read programs (the design's starter list) and the options each may be given.
fn read_spec(prog: &str) -> Option<Spec> {
    Some(match prog {
        "ls" => Spec {
            short: "aAlhRrtSdFGisnpmx1ctuUQBvLHgoNk",
            val: "wTI",
            long: LS_LONG,
            long_val: &["color", "sort", "time-style", "format", "indicator-style", "time", "width", "block-size", "quoting-style", "ignore", "hide", "tabsize", "hyperlink"],
            pat: &["-I", "--ignore", "--hide"],
            ..SPEC
        },
        "tree" => Spec {
            short: "adflLiCnFhDrtsupgQNvJ",
            val: "LIP",
            long: &["dirsfirst", "noreport", "gitignore", "du", "prune", "matchdirs", "ignore-case", "si"],
            long_val: &["charset", "filelimit", "sort"],
            pat: &["-I", "-P"],
            ..SPEC
        },
        "cat" => Spec { short: "nbsAEtTvue", long: &["number", "number-nonblank", "squeeze-blank", "show-all", "show-ends", "show-tabs", "show-nonprinting"], ..SPEC },
        "less" | "more" => SPEC,
        "head" => Spec { short: "qvz", val: "nc", long: &["quiet", "silent", "verbose", "zero-terminated"], long_val: &["lines", "bytes"], digits: true, ..SPEC },
        "tail" => Spec {
            short: "qvzfF",
            val: "ncs",
            long: &["quiet", "silent", "verbose", "zero-terminated", "follow", "retry"],
            long_val: &["lines", "bytes", "sleep-interval", "max-unchanged-stats"],
            digits: true,
            ..SPEC
        },
        "wc" => Spec { short: "clmwL", long: &["lines", "words", "bytes", "chars", "max-line-length"], ..SPEC },
        "stat" => Spec { short: "Lft", val: "c", long: &["dereference", "file-system", "terse"], long_val: &["format", "printf"], pat: &["-c", "--format", "--printf"], ..SPEC },
        "file" => Spec { short: "bLihkzNp0", long: &["brief", "mime", "mime-type", "mime-encoding", "dereference", "no-dereference", "keep-going", "no-pad", "print0"], ..SPEC },
        "du" => Spec {
            short: "ahscbkmLxS0",
            val: "dB",
            long: &["human-readable", "summarize", "all", "total", "apparent-size", "bytes", "dereference", "one-file-system", "si", "null", "count-links"],
            long_val: &["max-depth", "block-size", "exclude", "threshold", "time", "time-style"],
            pat: &["--exclude"],
            ..SPEC
        },
        "df" => Spec { short: "hHTiPlak", long: &["human-readable", "inodes", "local", "print-type", "total", "all", "portability", "si"], long_val: &["output", "type", "exclude-type", "block-size"], ..SPEC },
        "realpath" => Spec {
            short: "esmqzLP",
            long: &["canonicalize-existing", "canonicalize-missing", "strip", "no-symlinks", "quiet", "zero", "logical", "physical"],
            long_val: &["relative-to", "relative-base"],
            paths: &["--relative-to", "--relative-base"],
            ..SPEC
        },
        "grep" | "egrep" | "fgrep" => Spec {
            short: "iyEFGPwxvcLlnhHorRqsZzabUTI",
            val: "mABCdDef",
            long: GREP_LONG,
            long_val: &["max-count", "after-context", "before-context", "context", "color", "colour", "binary-files", "directories", "devices", "label", "regexp", "include", "exclude", "exclude-dir", "file", "exclude-from"],
            pat: &["-e", "--regexp", "--include", "--exclude", "--exclude-dir", "--label"],
            paths: &["-f", "--file", "--exclude-from"],
            ops: Ops::PatternThenPaths,
            digits: true,
            ..SPEC
        },
        "rg" => Spec {
            short: "iSsFwxvclnNHoqruUaL0P",
            val: "mABCtTdMEjegfr",
            long: RG_LONG,
            long_val: &["max-count", "after-context", "before-context", "context", "type", "type-not", "max-depth", "max-columns", "threads", "sort", "sortr", "color", "colors", "encoding", "max-filesize", "replace", "regexp", "glob", "iglob", "file", "ignore-file", "type-add", "context-separator", "field-match-separator"],
            pat: &["-e", "--regexp", "-g", "--glob", "--iglob", "-r", "--replace", "--type-add", "--context-separator", "--field-match-separator", "--colors"],
            paths: &["-f", "--file", "--ignore-file"],
            ops: Ops::PatternThenPaths,
            ..SPEC
        },
        "fd" | "fdfind" => Spec {
            short: "HIsiFLalgp01u",
            val: "dteEcSo",
            long: &["hidden", "no-ignore", "no-ignore-vcs", "case-sensitive", "ignore-case", "glob", "regex", "fixed-strings", "absolute-path", "list-details", "follow", "full-path", "print0", "show-errors", "unrestricted", "prune"],
            long_val: &["max-depth", "min-depth", "exact-depth", "type", "extension", "size", "changed-within", "changed-before", "owner", "max-results", "color", "threads", "exclude", "search-path"],
            pat: &["-E", "--exclude", "-e", "--extension", "-S", "--size"],
            paths: &["--search-path"],
            ops: Ops::PatternThenPaths,
            ..SPEC
        },
        "which" => Spec { short: "as", ops: Ops::None, ..SPEC },
        "type" => Spec { short: "afptP", ops: Ops::None, ..SPEC },
        "diff" => Spec {
            short: "uNaqrsiwbBEyTtcp",
            val: "UCx",
            long: &["unified", "brief", "recursive", "new-file", "ignore-case", "ignore-all-space", "ignore-space-change", "report-identical-files", "text", "side-by-side", "color", "strip-trailing-cr", "minimal", "expand-tabs", "ignore-blank-lines", "suppress-common-lines"],
            long_val: &["unified", "context", "color", "label", "exclude", "to-file", "from-file", "width"],
            pat: &["-x", "--exclude", "--label"],
            paths: &["--to-file", "--from-file"],
            ..SPEC
        },
        "cmp" => Spec { short: "lsbv", val: "in", long: &["verbose", "quiet", "silent", "print-bytes"], long_val: &["ignore-initial", "bytes"], ..SPEC },
        "sha256sum" | "md5sum" | "sha1sum" | "sha512sum" | "b2sum" | "cksum" => {
            Spec { short: "bctwz", long: &["check", "tag", "binary", "text", "quiet", "status", "strict", "warn", "zero", "ignore-missing"], ..SPEC }
        }
        "sort" => Spec {
            short: "bdfgiMhnRrVcCsuz",
            val: "ktS",
            long: &["reverse", "numeric-sort", "human-numeric-sort", "unique", "version-sort", "ignore-case", "stable", "check", "general-numeric-sort", "month-sort", "random-sort", "dictionary-order", "ignore-leading-blanks", "zero-terminated"],
            long_val: &["key", "field-separator", "buffer-size", "parallel", "sort"],
            pat: &["-k", "--key", "-t", "--field-separator"],
            ..SPEC
        },
        "uniq" => Spec { short: "cdDiuz", val: "fsw", long: &["count", "repeated", "unique", "ignore-case", "zero-terminated"], long_val: &["skip-fields", "skip-chars", "check-chars"], ..SPEC },
        "cut" => Spec {
            short: "snz",
            val: "bcdf",
            long: &["complement", "only-delimited", "zero-terminated"],
            long_val: &["bytes", "characters", "delimiter", "fields", "output-delimiter"],
            pat: &["-b", "-c", "-d", "-f", "--bytes", "--characters", "--delimiter", "--fields", "--output-delimiter"],
            ..SPEC
        },
        "jq" => Spec {
            short: "rjcnseaSCMR",
            long: &["raw-output", "compact-output", "null-input", "slurp", "exit-status", "sort-keys", "color-output", "monochrome-output", "raw-input", "join-output", "ascii-output", "tab"],
            long_val: &["indent"],
            ops: Ops::PatternThenPaths,
            ..SPEC
        },
        "column" => Spec { short: "txnJLe", val: "sc", long: &["table", "fillrows", "json"], long_val: &["separator", "table-columns", "output-width"], pat: &["-s", "--separator", "--table-columns"], ..SPEC },
        "date" => Spec { short: "uR", val: "dr", opt: "I", long: &["utc", "universal", "rfc-email"], long_val: &["date", "rfc-3339", "reference"], long_opt: &["iso-8601"], pat: &["-d", "--date"], paths: &["-r", "--reference"], ops: Ops::None, ..SPEC },
        _ => return None,
    })
}

/// Safe reads whose words are never files (any of their options are harmless).
const NO_PATHS: &[&str] = &["echo", "basename", "dirname", "uname", "whoami", "uptime", "free", "true", "false", ":", "sleep", "seq", "pwd", "id", "nproc", "arch"];

/// A git read-only subcommand and the options it may be given.
fn git_read_spec(sub: &str) -> Option<Spec> {
    Some(match sub {
        "status" => Spec {
            short: "sbvz",
            opt: "u",
            long: &["short", "branch", "long", "verbose", "ignored", "no-renames", "renames", "show-stash", "ahead-behind", "no-ahead-behind", "null", "porcelain"],
            long_val: &["porcelain", "untracked-files", "ignore-submodules", "column", "ignored", "find-renames"],
            ..SPEC
        },
        "log" | "show" | "diff" => Spec { short: "pswbRMzW", val: "nUSG", long: LOG_LONG, long_val: LOG_VAL, pat: GIT_PAT, digits: true, ..SPEC },
        "blame" => Spec { short: "lsetwfnc", val: "L", opt: "CM", long: &["show-email", "show-name", "show-number", "porcelain", "line-porcelain", "incremental", "root", "show-stats"], long_val: &["date", "abbrev"], pat: &["-L"], ..SPEC },
        "rev-parse" => Spec {
            short: "q",
            long: &["show-toplevel", "abbrev-ref", "git-dir", "is-inside-work-tree", "is-inside-git-dir", "verify", "short", "show-prefix", "show-cdup", "symbolic-full-name", "absolute-git-dir", "git-common-dir", "is-bare-repository", "show-superproject-working-tree", "symbolic"],
            long_val: &["short", "abbrev-ref"],
            ..SPEC
        },
        "ls-files" => Spec {
            short: "cdmoistuvzk",
            val: "x",
            long: &["cached", "deleted", "modified", "others", "ignored", "stage", "unmerged", "killed", "exclude-standard", "directory", "full-name", "error-unmatch", "recurse-submodules", "eol", "deduplicate", "sparse", "no-empty-directory"],
            long_val: &["exclude", "format", "abbrev"],
            pat: &["-x", "--exclude", "--format"],
            ..SPEC
        },
        _ => return None,
    })
}

fn has_component(p: &Path, names: &[&str]) -> Option<String> {
    let s = p.to_string_lossy();
    for n in names {
        let with = format!("/{n}");
        if s.contains(&format!("{with}/")) || s.ends_with(&with) {
            return Some((*n).to_owned());
        }
    }
    None
}

/// True if `p` (already resolved) is under `$HOME/.local/share/pioneer-*` or `$HOME/.config/pioneer-*`.
fn is_pioneer_home_path(p: &Path, home: &Path) -> bool {
    let Ok(rel) = p.strip_prefix(home) else { return false };
    let mut comps = rel.components().filter_map(|c| c.as_os_str().to_str());
    match (comps.next(), comps.next(), comps.next()) {
        (Some(".local"), Some("share"), Some(dir)) if dir.starts_with("pioneer-") && dir.len() > "pioneer-".len() => true,
        (Some(".config"), Some(dir), _) if dir.starts_with("pioneer-") && dir.len() > "pioneer-".len() => true,
        _ => false,
    }
}

/// A secret: its reading outside your projects, or its change anywhere, is dangerous.
fn secret(p: &Path, places: &Places) -> Option<String> {
    secret_with(p, places, false)
}

fn secret_with(p: &Path, places: &Places, phase1: bool) -> Option<String> {
    if let Some(s) = has_component(p, SECRET_DIRS) {
        return Some(s);
    }
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if SECRET_FILES.contains(&name.as_str()) {
        return Some(name);
    }
    if let Ok(rest) = p.strip_prefix("/proc") {
        // A process's environment, memory, open files and folders.
        if rest.components().next().is_some_and(|c| c.as_os_str().to_string_lossy().chars().all(|ch| ch.is_ascii_digit()) || c.as_os_str() == "self" || c.as_os_str() == "thread-self") {
            return Some("a process's environment or memory".into());
        }
    }
    if let Some(f) = places.agent_folders.iter().find(|f| p.starts_with(f)) {
        return Some(format!("{}, an agent's own folder", f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
    }
    // Outside your projects, anything in a dot folder or dot file of the home folder: tools keep their keys and
    // histories there under names no list keeps up with. Under `harness-phase1-permissions`, Pioneer's own
    // `~/.local/share/pioneer-*` and `~/.config/pioneer-*` reads are exempted (secrets/credentials still blocked).
    if !places.inside(p) {
        if let Some(first) = p.strip_prefix(&places.home).ok().and_then(|r| r.components().next()) {
            let first = first.as_os_str().to_string_lossy();
            if first.starts_with('.') && !(phase1 && is_pioneer_home_path(p, &places.home)) {
                return Some(format!("{first} in your home folder"));
            }
        }
    }
    None
}

fn sensitive(p: &Path, places: &Places) -> Option<String> {
    secret(p, places).or_else(|| has_component(p, SENSITIVE_DIRS))
        .or_else(|| {
            let name = p.file_name()?.to_string_lossy().to_string();
            // A `.pth` file in a Python folder runs its lines that start with `import` at every start.
            (SENSITIVE_FILES.contains(&name.as_str()) || name.ends_with(".pth")).then_some(name)
        })
        .or_else(|| {
            // An agent's own folder, where it is, or of the same name inside a project (its project settings).
            places.agent_folders.iter().find_map(|f| {
                let name = f.file_name()?.to_string_lossy().to_string();
                let inside = p.starts_with(f) || has_component(p, &[name.as_str()]).is_some();
                inside.then(|| format!("{name}, an agent's own settings"))
            })
        })
}

/// What judging needs as it goes: where the command is (as the kernel has it, and as the shell's `cd` keeps it), how
/// deep, whether a `cd` moved it, and whether an earlier part downloaded a file.
#[derive(Debug, Clone)]
struct Ctx<'a> {
    places: &'a Places,
    cwd: PathBuf,
    /// The folder as the shell's `cd` keeps it: `..` taken off the text, not off the symlink's target.
    lcwd: PathBuf,
    moved: bool,
    depth: usize,
    /// Inside `( … )`: a `cd` here would not carry on after it.
    sub: bool,
    /// An earlier part fetched something (a download into a file, a git clone or pull) or made a symlink: every part
    /// after it in the command can't be read clearly (what it runs or reaches may be what was fetched or linked).
    taint: std::rc::Rc<std::cell::RefCell<Option<String>>>,
    /// Under `harness-phase1-permissions`: time budget for recursive directory walks (fail-closed -> Unclear on exceed).
    walk_budget: Option<std::time::Duration>,
    /// Under `harness-phase1-permissions`: enables Phase 1 non-dangerous classifications.
    phase1: bool,
}

impl Ctx<'_> {
    fn taint(&self, why: &str) {
        self.taint.borrow_mut().get_or_insert_with(|| why.to_owned());
    }
}

fn verdict(text: &str, risk: Risk, reason: impl Into<String>, cover: Cover) -> Verdict {
    Verdict { text: text.to_owned(), risk, reason: reason.into(), cover, chips: Vec::new() }
}

fn danger(text: &str, reason: impl Into<String>) -> Verdict {
    verdict(text, Risk::Dangerous, reason, Cover::Never)
}

/// Judge a whole command from `places.cwd`.
pub fn judge(command: &str, places: &Places) -> Judged {
    judge_with(command, places, None, false)
}

const PHASE1_WALK_BUDGET: std::time::Duration = std::time::Duration::from_millis(100);
const WALK_LIMIT_PREFIX: &str = "too many files to check";

fn judge_with(command: &str, places: &Places, walk_budget: Option<std::time::Duration>, phase1: bool) -> Judged {
    let mut ctx = Ctx { places, cwd: places.cwd.clone(), lcwd: places.cwd.clone(), moved: false, depth: 0, sub: false, taint: Default::default(), walk_budget, phase1 };
    let mut parts = Vec::new();
    match judge_list(command, &mut ctx, &mut parts) {
        Ok(()) if parts.len() > MAX_PIECES => Judged { parts, unclear: Some("too many parts".into()) },
        Ok(()) => {
            for p in parts.iter_mut() {
                p.chips = chips(p, &places.home);
            }
            Judged { parts, unclear: None }
        }
        Err(e) => Judged { parts, unclear: Some(e) },
    }
}

/// True if `p` is a `.env` secret file (excluding `.env.example` / `.env.sample` / `.env.template`), private key,
/// or credential data file.
fn phase1_extra_secret(p: &Path) -> Option<String> {
    let name = p.file_name()?.to_string_lossy().to_string();
    let lc = name.to_ascii_lowercase();
    let is_env = lc == ".env"
        || (lc.starts_with(".env.") && !matches!(lc.as_str(), ".env.example" | ".env.sample" | ".env.template" | ".env.dist"));
    let is_key = matches!(lc.as_str(), "id_rsa" | "id_ed25519" | "id_ecdsa" | "id_dsa")
        || lc.ends_with(".pem")
        || lc.ends_with(".key")
        || lc.ends_with(".p12")
        || lc.ends_with(".pfx");
    let is_cred = matches!(lc.as_str(), "credentials" | ".credentials")
        || ((lc.starts_with("credentials.") || lc.starts_with(".credentials."))
            && matches!(
                p.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref(),
                Some("json" | "toml" | "yaml" | "yml" | "ini" | "txt" | "conf" | "cfg" | "xml")
            ));
    (is_env || is_key || is_cred).then_some(name)
}

/// Phase 1 command judgment (`harness-phase1-permissions`): keeps full recursive symlink/sensitive checks with a
/// fail-closed time budget (exceeding budget stays `Risk::Unclear`, never Safe), and decouples unclassified routine
/// commands (e.g. `dt`, `gh` reads, `$VAR` on routine CLIs, benign inspection scripts) from `Risk::Dangerous`.
/// Explicitly dangerous operations, destructive tools, sensitive credential access, writes outside projects, and
/// destructive/dynamic shells & inline scripts stay `Risk::Dangerous` (always asks, even with Accept all on).
pub fn judge_phase1(command: &str, places: &Places) -> Judged {
    let j = judge_with(command, places, Some(PHASE1_WALK_BUDGET), true);
    if j.unclear.is_none() {
        // Under phase1, also catch plain reads/writes targeting `.env`, credentials, or private key files.
        if let Some(why) = phase1_secret_path_in_command(command, places) {
            return Judged { parts: vec![danger(command, why)], unclear: None };
        }
        return j;
    }
    // Never downgrade a fail-closed directory-walk cap/timeout, RUNS_CODE option, or unsafe container mount check.
    if j.unclear.as_deref().is_some_and(|u| {
        u.starts_with(WALK_LIMIT_PREFIX)
            || u.contains("hands the container")
            || u.contains("a writable mount")
            || u.ends_with("runs other code")
    }) {
        return j;
    }
    if let Some(why) = explicit_danger_reason(command, places) {
        return Judged { parts: vec![danger(command, why)], unclear: None };
    }
    let norm = unclassified_norm(command);
    let cover = if norm.is_empty() { Cover::Never } else { Cover::Rule { norm } };
    let reason = j.unclear.unwrap_or_default();
    let mut v = verdict(command, Risk::Changes, reason, cover);
    v.chips = chips(&v, &places.home);
    Judged { parts: vec![v], unclear: None }
}

/// Catch direct references to `.env` or private-key files in parsed commands under `harness-phase1-permissions`.
fn phase1_secret_path_in_command(command: &str, places: &Places) -> Option<String> {
    let pieces = split(command).ok()?;
    for p in pieces {
        for w in p.words.iter().skip(1).chain(p.redirects.iter().filter_map(|r| r.target.as_ref())) {
            if let Some(path) = path_of(w, &places.cwd, &places.home) {
                if let Some(name) = phase1_extra_secret(&path) {
                    return Some(format!("accesses sensitive file {name}"));
                }
            }
        }
    }
    None
}

/// True if `prog` must never widen to a bare-program prefix chip (uses existing `NO_WIDEN`/`SHELLS`/`INTERPRETERS`/`AWKS`).
fn no_widen_prog(prog: &str) -> bool {
    NO_WIDEN.contains(&prog)
        || SHELLS.contains(&prog)
        || INTERPRETERS.contains(&prog)
        || AWKS.contains(&prog)
}

/// Extract a safe rule prefix (`[prog]` or `[prog, sub]`) from an unclassified command so Always allow offers
/// sane chips (respecting `no_widen_prog`, `SUBCOMMANDS`, and keeping `gh` exact-only).
fn unclassified_norm(command: &str) -> Vec<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_LEN {
        return Vec::new();
    }
    let words: Vec<&str> = trimmed.split_whitespace().collect();
    let mut i = 0usize;
    while i < words.len() {
        let w = words[i];
        if w.contains('=') && !w.starts_with('=') && !w.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    let Some(first) = words.get(i) else { return Vec::new() };
    let prog = Path::new(first).file_name().and_then(|n| n.to_str()).unwrap_or(first);
    if prog.is_empty() || prog.starts_with(['$', '`', '(', '{', '<', '>']) {
        return Vec::new();
    }
    // Interpreters, shells, awks, and `gh` never widen to bare program or mutating subcommand prefixes (exact only).
    if no_widen_prog(prog) || prog == "gh" {
        return vec![prog.to_owned()];
    }
    if let Some(sub) = words.get(i + 1) {
        let plain_sub = !sub.starts_with('-') && !sub.contains(['/', '$', '`', ';', '|', '&', '<', '>', '\'', '"', '=']) && sub.len() <= 32;
        if plain_sub && (SUBCOMMANDS.contains(&prog) || matches!(prog, "dt" | "just" | "pioneer")) {
            return vec![prog.to_owned(), (*sub).to_owned()];
        }
    }
    vec![prog.to_owned()]
}

/// Minimal explicit-danger check for commands that failed strict shell parsing under `harness-phase1-permissions`.
/// Enforces the owner's Phase 1 boundary without word-list whack-a-mole: admin/delete commands, destructive git,
/// safety-bypass flags, pipe-to-shell, sensitive credential paths (`.env`, `~/.ssh`, etc.), and writes outside projects.
fn explicit_danger_reason(command: &str, places: &Places) -> Option<String> {
    const SENSITIVE_SUBSTRS: &[&str] = &[
        "/.ssh/", "/.ssh", "~/.ssh", ".ssh/",
        "/.gnupg/", "~/.gnupg", ".gnupg/",
        "/.aws/", "~/.aws",
        "/.local/share/keyrings", "~/.local/share/keyrings",
        ".git-credentials", ".netrc", ".npmrc", ".envrc",
        ".bashrc", ".zshrc", ".profile", ".bash_profile",
        ".mcp.json", ".git/hooks", ".git/config",
    ];
    let lower = command.to_ascii_lowercase();
    if lower.contains("--no-verify") || lower.contains("--insecure") {
        return Some("skips safety checks".into());
    }
    if SENSITIVE_SUBSTRS.iter().any(|s| lower.contains(s)) {
        return Some("accesses a sensitive credential or config path".into());
    }
    if (lower.contains("/.env") || lower.contains(" .env") || lower.contains("'.env'") || lower.contains("\".env\""))
        && !lower.contains(".env.example")
        && !lower.contains(".env.sample")
        && !lower.contains(".env.template")
    {
        return Some("accesses a .env file".into());
    }
    let mut segs: Vec<(bool, String)> = Vec::new();
    let mut cur = String::new();
    let mut next_piped = false;
    let mut sq = false;
    let mut dq = false;
    let mut esc = false;
    let chars: Vec<char> = command.chars().collect();
    let mut idx = 0usize;
    while idx < chars.len() {
        let c = chars[idx];
        if esc {
            cur.push(c);
            esc = false;
            idx += 1;
            continue;
        }
        if c == '\\' && !sq {
            cur.push(c);
            esc = true;
            idx += 1;
            continue;
        }
        if c == '\'' && !dq {
            sq = !sq;
            cur.push(c);
            idx += 1;
            continue;
        }
        if c == '"' && !sq {
            dq = !dq;
            cur.push(c);
            idx += 1;
            continue;
        }
        if !sq && !dq {
            let next = chars.get(idx + 1).copied();
            if c == ';' || c == '\n' {
                segs.push((next_piped, std::mem::take(&mut cur)));
                next_piped = false;
                idx += 1;
                continue;
            }
            if (c == '&' && next == Some('&')) || (c == '|' && next == Some('|')) {
                segs.push((next_piped, std::mem::take(&mut cur)));
                next_piped = false;
                idx += 2;
                continue;
            }
            if c == '|' {
                segs.push((next_piped, std::mem::take(&mut cur)));
                next_piped = true;
                idx += 1;
                continue;
            }
        }
        cur.push(c);
        idx += 1;
    }
    if !cur.trim().is_empty() {
        segs.push((next_piped, cur));
    }

    for (piped, seg) in &segs {
        let body = seg.trim();
        if body.is_empty() {
            continue;
        }
        let toks: Vec<&str> = body.split_whitespace().collect();
        let mut k = 0usize;
        while k < toks.len() {
            let w = toks[k];
            if w.contains('=') && !w.starts_with('=') && !w.starts_with('-') {
                k += 1;
                continue;
            }
            if matches!(w, "env" | "command" | "nice" | "ionice" | "nohup") {
                k += 1;
                continue;
            }
            break;
        }
        let Some(head_raw) = toks.get(k) else { continue };
        let head = Path::new(head_raw.trim_matches(['"', '\''])).file_name().and_then(|n| n.to_str()).unwrap_or(head_raw);
        let rest = &toks[k + 1..];
        if head == "systemctl" && systemctl_user_read_toks(rest) {
            // Read-only `systemctl --user <read-subcmd>` is allowed as Risk::Changes under phase1.
        } else if ADMIN.contains(&head) {
            return Some(format!("{head} changes system state"));
        }
        if DELETES.contains(&head) {
            return Some(format!("{head} deletes files"));
        }
        if head == "eval" {
            return Some("eval runs arbitrary code".into());
        }
        if *piped && SHELLS.contains(&head) {
            return Some(format!("pipes into {head}"));
        }
        if head == "git" {
            if let Some(why) = git_outside_danger_toks(rest, places) {
                return Some(why);
            }
            let sub = git_sub_tok(rest).unwrap_or("");
            let has_any = |flags: &[&str]| rest.iter().any(|w| flags.contains(w));
            match sub {
                "push" if has_any(&["--force", "-f", "--force-with-lease", "--force-if-includes", "--delete", "-d", "--mirror"]) => {
                    return Some("destructive git push".into());
                }
                "reset" if has_any(&["--hard", "--merge"]) => return Some("git reset --hard throws away changes".into()),
                "clean" if rest.iter().any(|w| (w.starts_with('-') && w.contains('f')) || *w == "--force") => return Some("git clean deletes files".into()),
                "branch" if has_any(&["-D"]) => return Some("git branch -D deletes a branch".into()),
                "rm" if !has_any(&["--cached", "-n", "--dry-run"]) => return Some("git rm deletes files".into()),
                _ => {}
            }
        }
        // Check write redirects (`>` / `>>`) for sensitive targets or writes outside projects.
        for (i, tok) in toks.iter().enumerate() {
            let target = if *tok == ">" || *tok == ">>" || *tok == "1>" || *tok == "1>>" || *tok == "&>" || *tok == "&>>" {
                toks.get(i + 1).copied()
            } else if let Some(rest) = tok.strip_prefix(">>").or_else(|| tok.strip_prefix('>')).filter(|r| !r.is_empty() && !r.starts_with('&')) {
                Some(rest)
            } else {
                None
            };
            if let Some(raw_tgt) = target {
                let tgt = raw_tgt.trim_matches(['"', '\'']);
                if matches!(tgt, "/dev/null" | "/dev/stdout" | "/dev/stderr") {
                    continue;
                }
                if SENSITIVE_SUBSTRS.iter().any(|s| tgt.contains(s)) {
                    return Some(format!("writes to protected file {tgt}"));
                }
                if tgt.starts_with('/') || tgt.starts_with("~/") {
                    let expanded = if let Some(r) = tgt.strip_prefix("~/") { places.home.join(r) } else { PathBuf::from(tgt) };
                    let res = resolved(&expanded);
                    if let Some(s) = sensitive(&res, places).or_else(|| phase1_extra_secret(&res)) {
                        return Some(format!("writes to {s}"));
                    }
                    if !places.inside(&res) {
                        return Some(format!("writes to {}, outside your projects", res.display()));
                    }
                }
            }
        }
    }
    None
}

/// Read-only `systemctl --user` inspection subcommands allowed as `Risk::Changes` under `harness-phase1-permissions`.
const SYSTEMCTL_READ_SUBS: &[&str] = &[
    "status", "is-active", "is-enabled", "is-failed", "list-units", "list-unit-files", "list-timers", "show", "cat",
];

fn systemctl_read_spec() -> Spec {
    Spec {
        short: "laqr",
        val: "npto",
        long: &[
            "user", "no-pager", "no-legend", "plain", "full", "all", "quiet", "value", "failed", "no-ask-password",
            "reverse", "recursive", "show-types", "with-dependencies", "after", "before",
        ],
        long_val: &["lines", "property", "type", "state", "output", "timestamp"],
        pat: &["-n", "--lines", "-p", "--property", "-t", "--type", "--state", "-o", "--output", "--timestamp"],
        ops: Ops::None,
        ..SPEC
    }
}

/// Returns `Some(subcommand)` if `args` is a pure read-only `systemctl --user <read-subcmd>` invocation.
/// System-wide calls (no `--user`), mutating subcommands (`start`/`stop`/`restart`/`reload`/`enable`/`disable`/
/// `mask`/`daemon-reload`/`kill`), and unknown/remote flags return `None` (stay strictly `Risk::Dangerous`).
fn systemctl_user_read(args: &[Word]) -> Option<String> {
    let spec = systemctl_read_spec();
    let parsed = parse(args, &spec).ok()?;
    let has_user = parsed.iter().any(|a| matches!(a, Arg::Opt(n, None) if n == "--user"));
    if !has_user {
        return None;
    }
    let sub = parsed.iter().find_map(|a| match a {
        Arg::Operand(w) => Some(w.text.as_str()),
        _ => None,
    })?;
    SYSTEMCTL_READ_SUBS.contains(&sub).then(|| sub.to_owned())
}

/// Token-level fallback check for `explicit_danger_reason` (when `$VAR` or quoting made strict parsing return Unclear).
fn systemctl_user_read_toks(rest: &[&str]) -> bool {
    let words: Vec<Word> = rest
        .iter()
        .map(|t| {
            let text = t.trim_matches(['"', '\'']).to_owned();
            Word { text, ..Default::default() }
        })
        .collect();
    systemctl_user_read(&words).is_some()
}

/// Subcommand token for `git` in `explicit_danger_reason`, skipping global options like `-C <dir>`, `-P`, `--no-pager`.
fn git_sub_tok<'a>(rest: &'a [&'a str]) -> Option<&'a str> {
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i];
        if t == "-C" || t == "-c" || t == "--git-dir" || t == "--work-tree" || t == "--namespace" {
            i += 2;
            continue;
        }
        if t.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(t);
    }
    None
}

/// In `explicit_danger_reason` (phase1 fallback for commands with `$VAR`/quoting), enforce that `git -C <outside>`
/// stays `Risk::Dangerous` unless the target folder is non-secret and the subcommand is a pure read-only git command.
fn git_outside_danger_toks(rest: &[&str], places: &Places) -> Option<String> {
    let mut cwd = places.cwd.clone();
    let mut i = 0;
    while i < rest.len() {
        let t = rest[i].trim_matches(['"', '\'']);
        if t == "-C" {
            let dir = rest.get(i + 1)?.trim_matches(['"', '\'']);
            if dir.starts_with('$') || dir.contains('$') {
                return Some("git -C to a folder known only when it runs".into());
            }
            let expanded = if let Some(r) = dir.strip_prefix("~/") { places.home.join(r) } else if Path::new(dir).is_absolute() { PathBuf::from(dir) } else { cwd.join(dir) };
            cwd = resolved(&expanded);
            i += 2;
            continue;
        }
        if let Some(dir) = t.strip_prefix("-C").filter(|d| !d.is_empty()) {
            if dir.starts_with('$') || dir.contains('$') {
                return Some("git -C to a folder known only when it runs".into());
            }
            let expanded = if let Some(r) = dir.strip_prefix("~/") { places.home.join(r) } else if Path::new(dir).is_absolute() { PathBuf::from(dir) } else { cwd.join(dir) };
            cwd = resolved(&expanded);
            i += 1;
            continue;
        }
        if matches!(t, "--no-pager" | "-P" | "--no-optional-locks") {
            i += 1;
            continue;
        }
        if t.starts_with('-') {
            return Some(format!("git {t} before the subcommand"));
        }
        break;
    }
    if places.inside(&cwd) {
        return None;
    }
    if let Some(s) = secret_with(&cwd, places, true).or_else(|| phase1_extra_secret(&cwd)) {
        return Some(format!("git in {s}, outside your projects"));
    }
    let Some(sub) = rest.get(i).map(|s| s.trim_matches(['"', '\''])) else {
        return Some(format!("git in {}, outside your projects", cwd.display()));
    };
    let tail = &rest[i + 1..];
    let is_read = match sub {
        "status" | "log" | "diff" | "grep" | "show" | "rev-parse" | "ls-files" | "ls-tree" | "cat-file"
        | "merge-base" | "describe" | "shortlog" | "blame" => {
            !tail.iter().any(|a| {
                let a = a.trim_matches(['"', '\'']);
                a == "--no-index" || a == "-O" || a.starts_with("-O") || a.starts_with("--output") || a.starts_with("--open-files-in-pager")
            })
        }
        "worktree" => tail.first().map(|s| s.trim_matches(['"', '\''])) == Some("list"),
        "branch" => {
            let write_flag = tail.iter().any(|a| {
                let a = a.trim_matches(['"', '\'']);
                matches!(a, "-d" | "-D" | "-m" | "-M" | "-c" | "-C" | "-f" | "--delete" | "--move" | "--copy" | "--force" | "-u" | "--set-upstream-to" | "--unset-upstream" | "--edit-description")
                    || a.starts_with("--set-upstream-to=")
            });
            let has_list = tail.iter().any(|a| matches!(a.trim_matches(['"', '\'']), "-l" | "--list"));
            let has_pos = tail.iter().any(|a| !a.trim_matches(['"', '\'']).starts_with('-'));
            !write_flag && (!has_pos || has_list)
        }
        "tag" => {
            let write_flag = tail.iter().any(|a| {
                let a = a.trim_matches(['"', '\'']);
                matches!(a, "-a" | "-s" | "-d" | "-f" | "-m" | "-F" | "--annotate" | "--sign" | "--delete" | "--force")
                    || a.starts_with("-m") || a.starts_with("-F")
            });
            let has_list = tail.iter().any(|a| matches!(a.trim_matches(['"', '\'']), "-l" | "--list"));
            let has_pos = tail.iter().any(|a| !a.trim_matches(['"', '\'']).starts_with('-'));
            !write_flag && (!has_pos || has_list)
        }
        "remote" => {
            tail.is_empty()
                || tail.iter().all(|a| matches!(a.trim_matches(['"', '\'']), "-v" | "--verbose"))
                || matches!(tail.first().map(|s| s.trim_matches(['"', '\''])), Some("show" | "get-url"))
        }
        _ => false,
    };
    if is_read {
        None
    } else {
        Some(format!("git in {}, outside your projects", cwd.display()))
    }
}

/// Programs that download.
const FETCHERS: &[&str] = &["curl", "wget"];

fn judge_list(src: &str, ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    if ctx.depth > MAX_DEPTH {
        return Err("nested too deep".into());
    }
    // A download in this pipeline (`curl … | tee x`).
    let mut pipeline_fetches = false;
    for p in split(src)? {
        if let Some(why) = ctx.taint.borrow().clone() {
            return Err(format!("runs after a part that {why}"));
        }
        // A word whose value is known only when it runs, anywhere (a redirect's target too): unclear.
        for w in p.words.iter().chain(p.redirects.iter().filter_map(|r| r.target.as_ref())) {
            clear_word(w)?;
        }
        if !p.piped_in {
            pipeline_fetches = false;
        }
        if let Some(sub) = &p.subshell {
            let mut inner = Ctx { depth: ctx.depth + 1, sub: true, ..ctx.clone() };
            judge_list(sub, &mut inner, out)?;
            redirects(&p, ctx, None, out)?;
            continue;
        }
        let at = out.len();
        judge_simple(&p.words, &p, ctx, out)?;
        let main = out.len().checked_sub(1).filter(|i| *i >= at);
        redirects(&p, ctx, main, out)?;
        // A download that lands in a file: by its redirect, or by a part after it in its pipeline.
        pipeline_fetches |= p.words.iter().any(|w| FETCHERS.contains(&program_of(w).0.as_str()));
        let writes_file = p.redirects.iter().any(|r| r.op.contains('>') && r.target.as_ref().is_some_and(|t| !matches!(t.text.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr")))
            || p.words.first().is_some_and(|w| matches!(program_of(w).0.as_str(), "tee" | "dd" | "cp" | "install" | "sponge"));
        if pipeline_fetches && writes_file {
            ctx.taint("downloads into a file");
        }
    }
    Ok(())
}

/// A word the reader can read: its value fixed before it runs.
fn clear_word(w: &Word) -> Result<(), Unclear> {
    if w.expands {
        return Err(format!("{} has a value known only when it runs", shown(&w.text)));
    }
    if w.ansi {
        return Err("$'…' quoting".into());
    }
    if w.brace {
        return Err(format!("{} becomes several words", shown(&w.text)));
    }
    if w.tilde && !(w.text == "~" || w.text.starts_with("~/")) {
        return Err(format!("{} names another user's folder", shown(&w.text)));
    }
    if w.glob && w.text.contains("..") {
        return Err("a wildcard followed by ..".into());
    }
    if w.text.len() > MAX_WORD {
        return Err("a word longer than any path".into());
    }
    Ok(())
}

fn shown(t: &str) -> String {
    let s: String = t.chars().take(40).collect();
    if s.is_empty() { "a word".into() } else { s }
}

/// A write to `w`: dangerous outside your projects or to a sensitive file, else a change with no rule. `None`: a
/// target with no file behind it. A wildcard in a written path can't be read clearly.
fn write_to(text: &str, w: &Word, ctx: &Ctx) -> Result<Option<Verdict>, Unclear> {
    if matches!(w.text.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr" | "-") && !w.glob {
        return Ok(None);
    }
    if w.glob {
        return Err("writes to a wildcard".into());
    }
    let path = path_of(w, &ctx.cwd, &ctx.places.home).ok_or("writes to a place known only when it runs")?;
    Ok(Some(written(text, &path, &w.text, ctx)))
}

fn written(text: &str, path: &Path, shown: &str, ctx: &Ctx) -> Verdict {
    if !ctx.places.inside(path) {
        danger(text, format!("writes {} outside your projects", path.display()))
    } else if let Some(s) = sensitive(path, ctx.places) {
        danger(text, format!("writes {s}"))
    } else {
        verdict(text, Risk::Changes, format!("writes to {shown}"), Cover::Never)
    }
}

/// What reading `paths` is: a safe read inside your projects, else allowed folder by folder (a secret: dangerous).
fn reads_with(text: &str, paths: Vec<PathBuf>, places: &Places, phase1: bool) -> Verdict {
    let outside: Vec<PathBuf> = paths.into_iter().filter(|p| !places.inside(p)).collect();
    if outside.is_empty() { verdict(text, Risk::SafeRead, "", Cover::SafeReads) } else { read_outside_with(text, outside, places, phase1) }
}

/// A part's redirects: a write always asks (dangerous outside your projects or to a sensitive file); `<` reads.
fn redirects(p: &Simple, ctx: &Ctx, main: Option<usize>, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    for r in &p.redirects {
        let Some(t) = &r.target else { continue };
        let v = if r.op.contains('>') {
            match write_to(&p.text, t, ctx)? {
                Some(v) => v,
                None => continue,
            }
        } else {
            let v = reads_with(&p.text, paths_of(t, &ctx.cwd, ctx.places)?, ctx.places, ctx.phase1);
            if v.risk == Risk::SafeRead {
                continue;
            }
            v
        };
        match main {
            Some(i) => merge(&mut out[i], v),
            None => out.push(v),
        }
    }
    Ok(())
}

/// The riskier of the two, the stricter cover.
fn merge(into: &mut Verdict, v: Verdict) {
    let cover = match (&into.cover, &v.cover) {
        (Cover::Never, _) | (_, Cover::Never) => Cover::Never,
        (Cover::ReadIn(a), Cover::ReadIn(b)) => Cover::ReadIn(a.iter().chain(b).cloned().collect()),
        (Cover::SafeReads, c @ Cover::ReadIn(_)) => c.clone(),
        (Cover::Rule { .. }, Cover::ReadIn(_)) => Cover::Never,
        (c, _) => c.clone(),
    };
    if v.risk >= into.risk {
        into.reason = v.reason;
    }
    into.risk = into.risk.max(v.risk);
    into.cover = cover;
}

/// A read of `paths` (each outside your projects): dangerous for a secret, else allowed folder by folder.
fn read_outside_with(text: &str, paths: Vec<PathBuf>, places: &Places, phase1: bool) -> Verdict {
    if let Some(s) = paths.iter().find_map(|p| {
        secret_with(p, places, phase1).or_else(|| if phase1 { phase1_extra_secret(p) } else { None })
    }) {
        return danger(text, format!("reads {s} outside your projects"));
    }
    let shown = paths.first().map(|p| p.display().to_string()).unwrap_or_default();
    verdict(text, Risk::Changes, format!("reads {shown}, outside your projects"), Cover::ReadIn(paths))
}

fn is_assignment(w: &Word) -> Option<String> {
    let (name, _) = w.text.split_once('=')?;
    let ok = !name.is_empty() && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    ok.then(|| name.to_owned())
}

/// The program a word names: `/bin/rm` is `rm`; a script path keeps its path.
fn program_of(w: &Word) -> (String, bool) {
    let t = &w.text;
    if t.contains('/') {
        let p = Path::new(t);
        if let (Some(parent), Some(name)) = (p.parent(), p.file_name()) {
            if STD_BINS.contains(&parent.to_string_lossy().as_ref()) {
                return (name.to_string_lossy().into_owned(), false);
            }
        }
        return (t.clone(), true);
    }
    (t.clone(), false)
}

/// A wrapper's own options (parsed strictly, up to the command it runs) and that command.
fn wrapped<'a>(prog: &str, args: &'a [Word], spec: &Spec) -> Result<(Vec<Arg<'a>>, &'a [Word]), Unclear> {
    let (opts, at) = parse_from(args, spec, true).map_err(|o| format!("{prog} {o}"))?;
    Ok((opts, &args[at.min(args.len())..]))
}

/// Wrappers that run a command in a way the reader doesn't follow (options it doesn't know, a lock, a scheduler, a
/// sandbox, another machine's tools): what they run can't be read clearly.
const OPAQUE_WRAPPERS: &[&str] = &[
    "watch", "setsid", "ionice", "flock", "chrt", "taskset", "strace", "ltrace", "caffeinate", "nsjail", "firejail", "systemd-run", "busybox", "toybox",
    "unbuffer", "proxychains", "proxychains4", "torsocks", "faketime", "fakeroot", "valgrind", "gdb", "lldb", "perf", "catchsegv", "bwrap", "numactl",
    "cgexec", "runuser", "sg", "newgrp", "pwsh", "powershell", "deno", "nix-shell", "flatpak-spawn", "distrobox-enter", "toolbox", "schroot", "dbus-run-session",
    "xvfb-run", "entr", "inotifywait", "nodemon",
];

/// Wrong on a network: what it sends, or where it connects, is not in your projects.
const NETWORK: &[&str] = &["ssh", "scp", "sftp", "nc", "ncat", "netcat", "socat", "telnet", "ftp", "mosh", "rsh", "rlogin", "tftp", "lftp", "rclone", "croc"];

/// Marks the error for a program the reader doesn't know: a runner may still run a program of the project's own.
const UNKNOWN: &str = "a program the reader doesn't know: ";

/// One simple part (its words; `p` for its text and pipe).
fn judge_simple(words: &[Word], p: &Simple, ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    let text = p.text.as_str();
    let mut w: &[Word] = words;
    // Leading assignments: only the safe ones.
    while let Some(name) = w.first().and_then(is_assignment) {
        if !SAFE_VARS.contains(&name.as_str()) {
            return Err(format!("sets {name}"));
        }
        w = &w[1..];
    }
    // Control words.
    while let Some(first) = w.first().filter(|f| !f.quoted) {
        match first.text.as_str() {
            "if" | "then" | "elif" | "else" | "do" | "while" | "until" | "!" | "{" | "}" | "fi" | "done" => w = &w[1..],
            "for" => {
                // `for x in a b c`: no command; the loop's body is judged on its own (its `$x` is unclear).
                let name = w.get(1).map(|n| n.text.as_str()).unwrap_or("");
                if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || w.get(2).is_some_and(|i| i.text != "in") {
                    return Err("an odd for loop".into());
                }
                return Ok(());
            }
            _ => break,
        }
    }
    while w.last().is_some_and(|l| !l.quoted && l.text == "}") {
        w = &w[..w.len() - 1];
    }
    if w.is_empty() {
        if !p.redirects.is_empty() || !words.is_empty() {
            out.push(verdict(text, Risk::SafeRead, "", Cover::SafeReads));
        }
        return Ok(());
    }
    // Wrappers: stripped, each with only the options it is known to take, parsed as it parses them.
    loop {
        let Some(first) = w.first() else { return Ok(()) };
        let (prog, _) = program_of(first);
        let args = &w[1..];
        match prog.as_str() {
            "timeout" => {
                let spec = Spec { short: "v", val: "sk", long: &["foreground", "preserve-status", "verbose"], long_val: &["signal", "kill-after"], ..SPEC };
                let (_, rest) = wrapped("timeout", args, &spec)?;
                // Its duration, then the command.
                w = rest.get(1..).ok_or("timeout with nothing to run")?;
            }
            "time" => {
                let spec = Spec { short: "pvaq", val: "fo", long: &["portability", "verbose", "append", "quiet"], long_val: &["format", "output"], ..SPEC };
                let (opts, rest) = wrapped("time", args, &spec)?;
                for o in opts {
                    if let Arg::Opt(n, Some(v)) = o {
                        if n == "-o" || n == "--output" {
                            if let Some(v) = write_to(text, &v, ctx)? {
                                out.push(v);
                            }
                        }
                    }
                }
                w = rest;
            }
            "nohup" | "builtin" | "noglob" | "command" => {
                if prog == "command" && args.first().is_some_and(|a| a.text == "-v" || a.text == "-V") {
                    out.push(verdict(text, Risk::SafeRead, "", Cover::SafeReads));
                    return Ok(());
                }
                if args.first().is_some_and(|a| a.text.starts_with('-') && a.text != "--") {
                    return Err(format!("{prog} with an option"));
                }
                w = if args.first().is_some_and(|a| a.text == "--") { &args[1..] } else { args };
            }
            "nice" => {
                let spec = Spec { val: "n", long_val: &["adjustment"], digits: true, ..SPEC };
                w = wrapped("nice", args, &spec)?.1;
            }
            "stdbuf" => {
                let spec = Spec { val: "ioe", long_val: &["input", "output", "error"], ..SPEC };
                w = wrapped("stdbuf", args, &spec)?.1;
            }
            "env" => {
                if uses(args, table(RUNS_CODE, "env")).is_some() {
                    return Err("env -S".into());
                }
                let spec = Spec { short: "i0v", val: "uC", long: &["ignore-environment", "null", "debug"], long_val: &["unset", "chdir"], ..SPEC };
                let mut i = 0;
                while i < args.len() {
                    let a = &args[i];
                    if is_assignment(a).is_some() && !a.text.starts_with('-') {
                        let name = is_assignment(a).unwrap_or_default();
                        if !SAFE_VARS.contains(&name.as_str()) {
                            return Err(format!("sets {name}"));
                        }
                        i += 1;
                        continue;
                    }
                    if !a.text.starts_with('-') {
                        break;
                    }
                    // One option (and its value), parsed strictly.
                    let take = if matches!(a.text.as_str(), "-u" | "-C" | "--unset" | "--chdir") { 2 } else { 1 };
                    let opts = parse(&args[i..(i + take).min(args.len())], &spec).map_err(|o| format!("env {o}"))?;
                    for o in opts {
                        if let Arg::Opt(name, Some(v)) = o {
                            if name == "-C" || name == "--chdir" {
                                ctx.cwd = path_of(&v, &ctx.cwd, &ctx.places.home).ok_or("env changes to a folder known only when it runs")?;
                                ctx.lcwd = ctx.cwd.clone();
                                ctx.moved = true;
                            }
                        }
                    }
                    i += take;
                }
                if i >= args.len() {
                    out.push(verdict(text, Risk::Changes, "prints the environment", Cover::Never));
                    return Ok(());
                }
                w = &args[i..];
            }
            "script" | "eval" | "exec" => return Err(format!("{prog} runs a command it is given as text")),
            "xargs" | "parallel" => return Err(format!("{prog} builds a command from its input")),
            _ if OPAQUE_WRAPPERS.contains(&prog.as_str()) => return Err(format!("{prog} runs a command the reader doesn't follow")),
            _ => break,
        }
    }
    let Some(first) = w.first() else { return Ok(()) };
    let (prog, script_path) = program_of(first);
    // The program's own name: plain, with no wildcard.
    let bracket = matches!(first.text.as_str(), "[" | "[[") && !first.quoted;
    if (first.glob && !bracket) || prog.is_empty() || !prog.chars().all(|c| c.is_ascii_alphanumeric() || "-_.+/:@[".contains(c)) || prog.starts_with('-') {
        return Err(format!("runs a program named {}", shown(&first.text)));
    }
    let args = &w[1..];
    let places = ctx.places;
    // Options known to run other code: unclear.
    if let Some(o) = uses(args, table(RUNS_CODE, &prog)) {
        return Err(format!("{prog} {o} runs other code"));
    }
    // Safety-bypass flags, anywhere.
    if let Some(f) = args.iter().find(|a| a.text == "--insecure" || a.text.starts_with("--no-verify") || a.text.starts_with("--dangerously") || a.text == "--no-check-certificate") {
        out.push(danger(text, format!("{} turns a safety check off", f.text)));
        return Ok(());
    }
    // Under `harness-phase1-permissions`, read-only `systemctl --user <read-subcmd>` is `Risk::Changes` (not Dangerous).
    if ctx.phase1 && prog == "systemctl" {
        if let Some(sub) = systemctl_user_read(args) {
            out.push(verdict(
                text,
                Risk::Changes,
                format!("inspects user systemd units (systemctl --user {sub})"),
                Cover::Rule { norm: vec!["systemctl".into(), "--user".into(), sub] },
            ));
            return Ok(());
        }
    }
    if ADMIN.contains(&prog.as_str()) || prog.starts_with("mkfs") {
        out.push(danger(text, format!("{prog}: an admin or system change")));
        return Ok(());
    }
    if DELETES.contains(&prog.as_str()) {
        let recursive = args.iter().any(|a| a.text == "--recursive" || (a.text.starts_with('-') && !a.text.starts_with("--") && a.text.contains(['r', 'R'])));
        out.push(danger(text, if recursive { "deletes a folder" } else { "deletes files" }));
        return Ok(());
    }
    if NETWORK.contains(&prog.as_str()) || (prog == "rsync" && args.iter().any(|a| !a.text.starts_with('-') && remote_path(&a.text))) {
        out.push(danger(text, format!("{prog} sends to or runs on another machine")));
        return Ok(());
    }
    if let Some(why) = installs(&prog, args) {
        out.push(danger(text, why));
        return Ok(());
    }
    // The folder it runs in.
    let reads_only = read_spec(&prog).is_some() || NO_PATHS.contains(&prog.as_str()) || matches!(prog.as_str(), "cd" | "pushd" | "popd" | "git" | "printf" | "ps" | "test" | "[" | "[[" | "hostname" | "kill");
    if !places.inside(&ctx.cwd) && !reads_only {
        out.push(danger(text, format!("runs in {}, outside your projects", ctx.cwd.display())));
        return Ok(());
    }
    if script_path {
        return match path_of(first, &ctx.cwd, &places.home) {
            Some(path) if places.inside(&path) && sensitive(&path, places).is_none() => {
                let v = verdict(text, Risk::Changes, "runs a program in your projects", Cover::Rule { norm: vec![first.text.clone()] });
                out.push(paths_checked(v, args, ctx)?);
                Ok(())
            }
            _ => {
                out.push(danger(text, format!("runs {}, outside your projects", first.text)));
                Ok(())
            }
        };
    }
    // `--version` / `--help` alone, of a program the reader knows.
    if args.len() == 1 && (args[0].text == "--version" || args[0].text == "--help") && knows(&prog) {
        out.push(verdict(text, Risk::SafeRead, "", Cover::SafeReads));
        return Ok(());
    }
    if SHELL_STATE.contains(&prog.as_str()) {
        return Err(format!("{prog} changes what the shell runs next"));
    }
    match prog.as_str() {
        "source" | "." => {
            let inside = args.first().and_then(|a| path_of(a, &ctx.cwd, &places.home)).is_some_and(|p| places.inside(&p) && sensitive(&p, places).is_none());
            if inside {
                // What it defines (functions, aliases, PATH) changes what every later part runs.
                return Err(format!("{prog} runs a file in this shell"));
            }
            out.push(danger(text, "runs a file from outside your projects"));
            return Ok(());
        }
        "set" => {
            // Only the error and tracing switches.
            let mut i = 0;
            while i < args.len() {
                let a = args[i].text.as_str();
                let ok = (a.starts_with('-') || a.starts_with('+')) && a.len() > 1 && a[1..].chars().all(|c| "euxo".contains(c));
                if !ok {
                    return Err(format!("set {a}"));
                }
                if a.ends_with('o') {
                    i += 1;
                    if !matches!(args.get(i).map(|x| x.text.as_str()), Some("pipefail" | "errexit" | "nounset" | "xtrace")) {
                        return Err("set -o".into());
                    }
                }
                i += 1;
            }
            out.push(verdict(text, Risk::SafeRead, "", Cover::SafeReads));
            return Ok(());
        }
        "printf" => {
            if args.first().is_some_and(|a| a.text.starts_with("-v")) {
                return Err("printf -v sets a variable".into());
            }
            out.push(verdict(text, Risk::SafeRead, "", Cover::SafeReads));
            return Ok(());
        }
        "test" | "[" | "[[" => {
            // Arithmetic and -v evaluate their operands as code.
            if let Some(a) = args.iter().find(|a| matches!(a.text.as_str(), "-v" | "-R" | "-eq" | "-ne" | "-lt" | "-le" | "-gt" | "-ge" | "-o" | "-a") || a.text.contains("=~")) {
                return Err(format!("{prog} {} evaluates its operands", a.text));
            }
            let mut paths = Vec::new();
            for a in args.iter().filter(|a| looks_like_path(a)) {
                paths.extend(paths_of(a, &ctx.cwd, places)?);
            }
            out.push(reads_with(text, paths, places, ctx.phase1));
            return Ok(());
        }
        "kill" => return kill(text, args, out),
        "hostname" => {
            let spec = Spec { short: "sfiIdAabyv", long: &["short", "fqdn", "long", "ip-address", "all-ip-addresses", "all-fqdns", "domain", "alias", "boot", "yp", "nis", "verbose"], ops: Ops::None, ..SPEC };
            let parsed = parse(args, &spec).map_err(|o| format!("hostname {o}"))?;
            if parsed.iter().any(|a| matches!(a, Arg::Operand(_))) {
                out.push(danger(text, "hostname with a name sets the machine's name"));
            } else {
                out.push(verdict(text, Risk::SafeRead, "", Cover::SafeReads));
            }
            return Ok(());
        }
        "ps" => {
            // BSD `e` prints every process's environment.
            if args.iter().any(|a| !a.text.starts_with('-') && a.text.contains('e')) || args.iter().any(|a| a.text.starts_with("--") && a.text != "--forest") {
                out.push(verdict(text, Risk::Changes, "ps in a form that shows more", Cover::Never));
            } else {
                out.push(verdict(text, Risk::SafeRead, "", Cover::SafeReads));
            }
            return Ok(());
        }
        _ => {}
    }
    // Shells: `-c '…'` is judged as a command; a script is a program; code piped in can't be read.
    if SHELLS.contains(&prog.as_str()) {
        let mut i = 0;
        let mut script_inline = false;
        while i < args.len() && args[i].text.starts_with(['-', '+']) && args[i].text != "--" && args[i].text != "-" {
            let a = args[i].text.as_str();
            if matches!(a, "--norc" | "--noprofile" | "--login") {
                i += 1;
                continue;
            }
            if a.starts_with("--") || !a[1..].chars().all(|c| "celuxv".contains(c)) {
                return Err(format!("{prog} {a}"));
            }
            if a[1..].contains('c') {
                script_inline = true;
                i += 1;
                break;
            }
            i += 1;
        }
        if script_inline {
            let script = args.get(i).ok_or("sh -c with nothing")?;
            let mut inner = Ctx { depth: ctx.depth + 1, ..ctx.clone() };
            return judge_list(&script.text, &mut inner, out);
        }
        if args.get(i).is_some_and(|a| a.text == "--") {
            i += 1;
        }
        return match args.get(i) {
            Some(script) if script.text == "-" => Err("a shell runs code from its input".into()),
            Some(script) => match path_of(script, &ctx.cwd, &places.home) {
                Some(path) if places.inside(&path) && sensitive(&path, places).is_none() => {
                    let v = verdict(text, Risk::Changes, "runs a script in your projects", Cover::Rule { norm: vec![prog.clone(), script.text.clone()] });
                    out.push(paths_checked(v, &args[i + 1..], ctx)?);
                    Ok(())
                }
                _ => {
                    out.push(danger(text, format!("runs {}, outside your projects", script.text)));
                    Ok(())
                }
            },
            None if p.piped_in => Err("a shell runs code from its input".into()),
            None => {
                out.push(verdict(text, Risk::Changes, "starts a shell", Cover::Never));
                Ok(())
            }
        };
    }
    if INTERPRETERS.contains(&prog.as_str()) || prog.starts_with("python3.") {
        return interpreter(text, &prog, args, p.piped_in, ctx, out);
    }
    if AWKS.contains(&prog.as_str()) {
        return Err(format!("{prog} runs a program written inline"));
    }
    match prog.as_str() {
        "sed" => return sed(text, args, ctx, out),
        "git" => return git(text, args, ctx, out),
        "find" => return find(text, args, ctx, out),
        "cd" | "pushd" | "popd" => return cd(text, &prog, args, p, ctx, out),
        "curl" | "wget" => return fetch(text, &prog, args, ctx, out),
        "docker" | "podman" => return docker(text, &prog, args, ctx, out),
        "tar" => return tar(text, args, ctx, out),
        "tee" => {
            let spec = Spec { short: "aip", long: &["append", "ignore-interrupts"], long_opt: &["output-error"], ..SPEC };
            let parsed = parse(args, &spec).map_err(|o| format!("tee {o}"))?;
            let mut v = verdict(text, Risk::Changes, "writes files (tee)", Cover::Never);
            for a in parsed {
                if let Arg::Operand(a) = a {
                    if let Some(w) = write_to(text, a, ctx)? {
                        merge(&mut v, w);
                    }
                }
            }
            out.push(v);
            return Ok(());
        }
        _ => {}
    }
    if NO_PATHS.contains(&prog.as_str()) {
        out.push(verdict(text, Risk::SafeRead, "", Cover::SafeReads));
        return Ok(());
    }
    if let Some(spec) = read_spec(&prog) {
        return safe_read(text, &prog, args, &spec, ctx, out);
    }
    if let Some(spec) = change_spec(&prog) {
        return change(text, &prog, args, &spec, ctx, out);
    }
    tool(text, &prog, args, ctx, out)
}

/// `host:path` (or `user@host:path`, `host::module`): a path on another machine.
fn remote_path(t: &str) -> bool {
    let before = t.split('/').next().unwrap_or("");
    t.contains("::") || (before.contains(':') && !t.starts_with("./"))
}

/// Package installs (they run the packages' own install scripts), in any spelling the tool takes: its reason.
fn installs(prog: &str, args: &[Word]) -> Option<String> {
    // The subcommand, and the word after it (one global option's value may come first).
    let words: Vec<&str> = args.iter().map(|a| a.text.as_str()).take_while(|t| *t != "--").filter(|t| !t.starts_with('-')).take(2).collect();
    let any = |subs: &[&str]| words.iter().any(|w| subs.contains(w));
    let hit = match prog {
        "npm" => any(&[
            "i", "in", "ins", "inst", "insta", "instal", "install", "isnt", "isnta", "isntal", "isntall", "add", "ci", "clean-install", "ic", "install-clean",
            "isntall-clean", "install-test", "it", "install-ci-test", "cit", "clean-install-test", "sit", "update", "up", "upgrade", "udpate", "rebuild", "rb",
            "link", "ln",
        ]),
        "pnpm" => any(&["i", "install", "add", "update", "up", "upgrade", "rebuild", "rb", "link", "ln", "dlx", "install-test", "it"]),
        "yarn" => words.is_empty() || any(&["install", "add", "upgrade", "up", "upgrade-interactive", "dlx", "link"]),
        "bun" => any(&["i", "install", "add", "a", "update", "upgrade", "link", "x", "create"]),
        "pip" | "pip3" => any(&["install", "download", "wheel"]),
        "pipx" => any(&["install", "inject", "upgrade", "upgrade-all", "reinstall", "reinstall-all", "run"]),
        "uv" => any(&["add", "sync", "lock"]) || (words.first() == Some(&"pip") && any(&["install", "sync", "compile"])) || (words.first() == Some(&"tool") && any(&["install", "run", "upgrade"])),
        "cargo" | "cargo-binstall" => any(&["install", "binstall"]),
        "gem" => any(&["install", "update"]),
        "go" => any(&["install", "get"]),
        "brew" => any(&["install", "upgrade", "reinstall", "tap", "bundle"]),
        "apt" | "apt-get" | "dnf" | "yum" | "zypper" | "apk" | "snap" | "flatpak" | "port" | "pkg" => any(&["install", "add", "upgrade", "update", "reinstall", "dist-upgrade"]),
        "pacman" | "yay" | "paru" => args.iter().any(|a| a.text.starts_with("-S") || a.text.starts_with("-U") || a.text == "--sync" || a.text == "--upgrade"),
        "poetry" | "pdm" => any(&["install", "add", "sync", "update", "lock"]),
        "bundle" | "bundler" => any(&["install", "add", "update"]),
        "composer" => any(&["install", "require", "update", "create-project"]),
        "conda" | "mamba" | "micromamba" => any(&["install", "create", "update", "env"]),
        "rustup" => any(&["install", "update", "toolchain", "component", "target"]),
        "npx" | "bunx" | "pnpx" => false,
        _ => false,
    };
    hit.then(|| format!("{prog} installs packages, which run their own install code"))
}

/// A program the reader judges (its options and what it touches known).
fn knows(prog: &str) -> bool {
    read_spec(prog).is_some()
        || change_spec(prog).is_some()
        || NO_PATHS.contains(&prog)
        || TOOLS.contains(&prog)
        || matches!(prog, "git" | "find" | "sed" | "curl" | "wget" | "docker" | "podman" | "tar" | "tee" | "kill" | "hostname" | "ps")
}

/// `kill`: every signal spelling read (`-9`, `-KILL`, `-SIGKILL`, `-s kill`, `-sKILL`, `-n 9`, `--signal=9`). KILL, a
/// process group (a negative pid) or every process (`-1`) is dangerous; any other signal to plain pids is a change.
fn kill(text: &str, args: &[Word], out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    let mut sig: Option<String> = None;
    let mut pids: Vec<&str> = Vec::new();
    let mut i = 0;
    let mut rest = false;
    while i < args.len() {
        let t = args[i].text.as_str();
        if rest || !t.starts_with('-') || t == "-" {
            pids.push(t);
        } else if t == "--" {
            rest = true;
        } else if matches!(t, "-l" | "-L" | "--list" | "--table") {
            out.push(verdict(text, Risk::SafeRead, "", Cover::SafeReads));
            return Ok(());
        } else if matches!(t, "-s" | "-n" | "--signal") {
            i += 1;
            sig = Some(args.get(i).ok_or("kill -s with no signal")?.text.clone());
        } else if let Some(v) = t.strip_prefix("--signal=") {
            sig = Some(v.to_owned());
        } else if let Some(v) = t.strip_prefix("-s").or_else(|| t.strip_prefix("-n")).filter(|v| !v.is_empty() && sig.is_none() && pids.is_empty()) {
            sig = Some(v.to_owned());
        } else if sig.is_none() && pids.is_empty() {
            sig = Some(t[1..].to_owned());
        } else {
            // After the signal, `-N` is a process group.
            pids.push(t);
        }
        i += 1;
    }
    let sig = sig.unwrap_or_else(|| "TERM".into()).to_ascii_uppercase();
    let sig = sig.strip_prefix("SIG").unwrap_or(&sig).to_owned();
    if pids.is_empty() {
        return Err("kill with no process".into());
    }
    for p in &pids {
        // Read as the kernel does: a sign, then a number (leading zeros and all).
        let (neg, digits) = match p.as_bytes().first() {
            Some(b'-') => (true, &p[1..]),
            Some(b'+') => (false, &p[1..]),
            _ => (false, *p),
        };
        if digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
            return Err(format!("kill {p}"));
        }
        let n: u64 = digits.parse().map_err(|_| format!("kill {p}"))?;
        if neg || n == 0 {
            out.push(danger(text, "signals a whole process group, or every process"));
            return Ok(());
        }
    }
    let sig = sig.strip_prefix('+').unwrap_or(&sig).to_owned();
    let number = if !sig.is_empty() && sig.chars().all(|c| c.is_ascii_digit()) { Some(sig.parse::<u64>().map_err(|_| format!("kill with signal {sig}"))?) } else { None };
    if number == Some(9) || sig == "KILL" {
        out.push(danger(text, "kill -KILL"));
        return Ok(());
    }
    if number.is_none() && !(!sig.is_empty() && sig.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '+' || c == '-')) {
        return Err(format!("kill with signal {sig}"));
    }
    out.push(verdict(text, Risk::Changes, "signals a process", Cover::Never));
    Ok(())
}

/// `p` with `.` and `..` taken off as text, the way the shell's `cd` does by default.
fn lexical(p: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for c in p.components() {
        match c {
            Component::Normal(n) => out.push(n),
            Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    out
}

/// `cd`: only a plain `cd <folder>` at the top of a `;` / `&&` chain moves where later parts run. Its target is
/// resolved both as the shell does (`..` as text first) and as the kernel does; outside your projects either way is
/// outside.
fn cd(text: &str, prog: &str, args: &[Word], p: &Simple, ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    if prog != "cd" {
        return Err(format!("{prog} keeps a folder stack"));
    }
    if ctx.sub || p.piped_in || matches!(p.then.as_str(), "|" | "|&" | "&" | "||") {
        return Err("cd in a pipe, in the background, before || or inside ( )".into());
    }
    let mut physical_only = false;
    let mut operands: Vec<&Word> = Vec::new();
    for a in args {
        match a.text.as_str() {
            "-L" => physical_only = false,
            "-P" => physical_only = true,
            "--" => {}
            t if t.starts_with('-') && t != "-" => return Err(format!("cd {t}")),
            _ => operands.push(a),
        }
    }
    if operands.len() > 1 {
        return Err("cd with more than one folder".into());
    }
    let target = match operands.first() {
        None => ctx.places.home.display().to_string(),
        Some(a) if a.glob => return Err("cd to a wildcard".into()),
        Some(a) if a.text == "-" => return Err("cd - goes where the shell last was".into()),
        Some(a) if a.tilde => path_of(a, &ctx.cwd, &ctx.places.home).ok_or("cd to a folder known only when it runs")?.display().to_string(),
        Some(a) => a.text.clone(),
    };
    let physical = resolved(&ctx.cwd.join(&target));
    let (new, lnew) = if physical_only {
        (physical.clone(), physical.clone())
    } else {
        let l = lexical(&ctx.lcwd.join(&target));
        (resolved(&l), l)
    };
    if p.then == ";" && !new.is_dir() {
        return Err("cd to a folder that isn't there, and the next part runs anyway".into());
    }
    let mut both = vec![new.clone()];
    if physical != new {
        both.push(physical);
    }
    ctx.moved |= new != ctx.places.cwd;
    ctx.cwd = new;
    ctx.lcwd = lnew;
    out.push(reads_with(text, both, ctx.places, ctx.phase1));
    Ok(())
}

/// curl and wget: a read of the network, to the screen or a file. Sending anything (a body, an upload, a method
/// other than GET or HEAD) is dangerous; a file it downloads makes running a file later in the command unclear.
fn fetch(text: &str, prog: &str, args: &[Word], ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    let curl = prog == "curl";
    let body: &[&str] = if curl {
        &["-d", "--data", "--data-binary", "--data-raw", "--data-urlencode", "--data-ascii", "--json", "-F", "--form", "--form-string", "-T", "--upload-file", "-G", "--get", "--post301", "--post302", "--post303", "--mail-from", "--mail-rcpt"]
    } else {
        &["--post-data", "--post-file", "--body-data", "--body-file"]
    };
    if let Some(o) = uses(args, body) {
        out.push(danger(text, format!("{prog} {o} sends data")));
        return Ok(());
    }
    let method: &[&str] = if curl { &["-X", "--request"] } else { &["--method"] };
    if let Some(m) = values_of(args, method).into_iter().find(|m| !matches!(m.text.to_ascii_uppercase().as_str(), "GET" | "HEAD")) {
        out.push(danger(text, format!("{prog} sends a {} request", m.text)));
        return Ok(());
    }
    let spec = if curl {
        Spec {
            short: "sSLfIivOJgqRZ",
            val: "oHAmwreuxbcDEX",
            long: &[
                "silent", "show-error", "location", "location-trusted", "fail", "fail-with-body", "head", "include", "verbose", "remote-name", "remote-name-all",
                "remote-header-name", "compressed", "globoff", "http1.0", "http1.1", "http2", "http2-prior-knowledge", "http3", "no-progress-meter", "progress-bar",
                "create-dirs", "ipv4", "ipv6", "no-buffer", "raw", "remote-time", "parallel", "no-keepalive", "tcp-nodelay", "ssl-reqd", "tlsv1.2", "tlsv1.3",
                "fail-early", "path-as-is",
            ],
            long_val: &[
                "output", "header", "user-agent", "max-time", "write-out", "range", "referer", "user", "proxy", "cookie", "cookie-jar", "dump-header",
                "connect-timeout", "retry", "retry-delay", "retry-max-time", "max-filesize", "limit-rate", "cacert", "cert", "key", "resolve", "url", "time-cond",
                "output-dir", "stderr", "trace", "trace-ascii", "netrc-file", "oauth2-bearer", "proto", "proto-redir", "max-redirs", "connect-to", "request",
            ],
            pat: &[
                "-H", "--header", "-A", "--user-agent", "-m", "--max-time", "-w", "--write-out", "-r", "--range", "-e", "--referer", "-u", "--user", "-x", "--proxy",
                "--connect-timeout", "--retry", "--retry-delay", "--retry-max-time", "--max-filesize", "--limit-rate", "--resolve", "--url", "--time-cond", "--proto",
                "--proto-redir", "--oauth2-bearer", "--max-redirs", "--connect-to", "-X", "--request",
            ],
            paths: &["--cacert", "--cert", "-E", "--key", "--netrc-file"],
            ops: Ops::None,
            ..SPEC
        }
    } else {
        Spec {
            short: "qvcNnS",
            val: "OoaPTtU",
            long: &["quiet", "verbose", "no-verbose", "continue", "spider", "timestamping", "no-clobber", "server-response", "show-progress", "content-disposition"],
            long_val: &[
                "output-document", "output-file", "append-output", "directory-prefix", "tries", "timeout", "user-agent", "header", "max-redirect", "wait",
                "read-timeout", "connect-timeout", "method", "progress",
            ],
            pat: &["-T", "-t", "-U", "--tries", "--timeout", "--user-agent", "--header", "--max-redirect", "--wait", "--read-timeout", "--connect-timeout", "--method", "--progress"],
            ops: Ops::None,
            ..SPEC
        }
    };
    let parsed = parse(args, &spec).map_err(|o| format!("{prog} {o}"))?;
    let writes: &[&str] = if curl { &["-o", "--output", "-D", "--dump-header", "-c", "--cookie-jar", "--trace", "--trace-ascii", "--stderr"] } else { &["-O", "--output-document", "-o", "--output-file", "-a", "--append-output"] };
    let mut v = verdict(text, Risk::Changes, format!("{prog} reads from the network"), Cover::Never);
    // A download must name its file: one named from the address or the server (wget's way, curl -O, -J,
    // --content-disposition) could be any file, .bashrc or .envrc included.
    let mut named = false;
    let mut stdout = curl;
    let mut read_paths: Vec<PathBuf> = Vec::new();
    // Addresses: only http and https (file:, gopher:, dict:, ftp: … reach what a web address shouldn't).
    let address = |t: &str| -> Result<(), Unclear> {
        let t = t.to_ascii_lowercase();
        match t.split_once("://") {
            Some((scheme, _)) if !matches!(scheme, "http" | "https") => Err(format!("{prog} with a {scheme}:// address")),
            None if t.contains(':') && !t.split('/').next().unwrap_or("").contains('.') => Err(format!("{prog} with an address it doesn't read as the web")),
            _ => Ok(()),
        }
    };
    for a in &parsed {
        match a {
            Arg::Opt(n, None) if matches!(n.as_str(), "-O" | "--remote-name" | "--remote-name-all" | "-J" | "--remote-header-name" | "--content-disposition") => {
                return Err(format!("{prog} {n} lets the address name the file"));
            }
            Arg::Opt(n, Some(val)) if writes.contains(&n.as_str()) => {
                match write_to(text, val, ctx)? {
                    Some(w) => {
                        merge(&mut v, w);
                        if matches!(n.as_str(), "-o" | "--output" | "-O" | "--output-document") {
                            named = true;
                        }
                    }
                    None if !curl && matches!(n.as_str(), "-O" | "--output-document") => stdout = true,
                    None => {}
                }
            }
            Arg::Opt(n, None) if n == "--spider" => stdout = true,
            Arg::Opt(n, Some(val)) if n == "--url" => address(&val.text)?,
            Arg::Opt(n, Some(val)) if (n == "-H" || n == "--header") && val.text.starts_with('@') => {
                out.push(danger(text, format!("{prog} sends a file's contents as headers")));
                return Ok(());
            }
            Arg::Opt(n, Some(val)) if (n == "-w" || n == "--write-out") && (val.text.starts_with('@') || val.text.contains("%output{") || val.text.contains("%{stderr}")) => {
                return Err(format!("{prog} -w can write a file"));
            }
            Arg::Opt(n, Some(val)) if matches!(n.as_str(), "--output-dir" | "-P" | "--directory-prefix") => {
                if let Some(w) = write_to(text, val, ctx)? {
                    merge(&mut v, w);
                }
            }
            Arg::Opt(n, Some(val)) => {
                // Cookie and certificate files are read.
                let file = if spec.paths.contains(&n.as_str()) || ((n == "-b" || n == "--cookie") && !val.text.contains('=')) { Some(val.clone()) } else { None };
                if let Some(f) = file.filter(|f| f.text != "-") {
                    read_paths.extend(paths_of(&f, &ctx.cwd, ctx.places)?);
                }
            }
            Arg::Operand(u) => address(&u.text)?,
            _ => {}
        }
    }
    if !stdout && !named {
        return Err(format!("{prog} lets the address name the file"));
    }
    if !read_paths.is_empty() {
        let r = reads_with(text, read_paths, ctx.places, ctx.phase1);
        if r.risk != Risk::SafeRead {
            merge(&mut v, r);
        }
    }
    if named {
        ctx.taint("downloads into a file");
    }
    out.push(v);
    Ok(())
}

/// docker and podman: a container run, a build, a look at what is running. A run that reaches the host (privileged, a
/// host folder mounted, the host's network or processes, added capabilities or devices) is dangerous.
fn docker(text: &str, prog: &str, args: &[Word], ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    let k = subcommand_at(prog, args)?;
    let sub = args.get(k).map(|a| a.text.as_str()).ok_or(format!("{prog} with no subcommand"))?;
    let rest = &args[k + 1..];
    let rule = |v: Verdict| v;
    match sub {
        "run" | "create" => {
            let spec = Spec {
                short: "itdP",
                val: "evpwulhm",
                long: &["rm", "interactive", "tty", "detach", "init", "privileged", "read-only", "publish-all", "no-healthcheck"],
                long_val: &[
                    "name", "env", "env-file", "volume", "publish", "workdir", "user", "label", "hostname", "memory", "cpus", "platform", "pull", "entrypoint", "network",
                    "net", "mount", "gpus", "cap-add", "cap-drop", "device", "pid", "ipc", "uts", "userns", "security-opt", "volumes-from", "add-host", "dns", "restart",
                    "stop-signal", "shm-size", "tmpfs", "ulimit", "log-driver", "log-opt", "cgroupns", "group-add",
                ],
                paths: &["--env-file"],
                ..SPEC
            };
            let (parsed, image) = wrapped(&format!("{prog} {sub}"), rest, &spec)?;
            if image.is_empty() {
                return Err(format!("{prog} {sub} with no image"));
            }
            let v = verdict(text, Risk::Changes, "runs a container", Cover::Rule { norm: vec![prog.to_owned(), sub.to_owned()] });
            for a in &parsed {
                let Arg::Opt(n, val) = a else { continue };
                let word = val.clone();
                let val = val.as_ref().map(|x| x.text.as_str()).unwrap_or("");
                let host = matches!(n.as_str(), "--pid" | "--ipc" | "--uts" | "--userns" | "--cgroupns") && val == "host";
                let net = matches!(n.as_str(), "--network" | "--net") && (val == "host" || val.starts_with("container:"));
                let mount = n == "--mount" && (val.contains("type=bind") || val.split(',').any(|kv| (kv.starts_with("source=") || kv.starts_with("src=")) && kv.contains('/')));
                let reach = matches!(n.as_str(), "--privileged" | "--cap-add" | "--device" | "--security-opt" | "--volumes-from");
                if host || net || mount || reach {
                    out.push(danger(text, format!("{prog} {sub} {n} reaches the host")));
                    return Ok(());
                }
                // Only a few options are read clearly; anything else can reach past the container.
                match n.as_str() {
                    "--rm" | "-i" | "-t" | "--interactive" | "--tty" | "--name" | "-w" | "--workdir" => {}
                    "-e" | "--env" => {
                        let (key, value) = val.split_once('=').ok_or(format!("{prog} {sub} {n} {val} passes your own setting in"))?;
                        let literal = word.as_ref().is_some_and(|w| !w.expands && !w.glob && !w.brace);
                        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') || !literal || value.contains(['$', '`']) {
                            return Err(format!("{prog} {sub} {n} {val}"));
                        }
                    }
                    "-v" | "--volume" => {
                        let mut parts = val.split(':');
                        let source = parts.next().unwrap_or("");
                        let _inside = parts.next().ok_or(format!("{prog} {sub} {n} {val}"))?;
                        let mode = parts.next();
                        if parts.next().is_some() || mode.is_some_and(|m| !matches!(m, "ro" | "rw")) {
                            return Err(format!("{prog} {sub} {n} {val}"));
                        }
                        // A folder of the project, named from here; a named volume or a host path is not read clearly.
                        if !(source.starts_with("./") || source == ".") {
                            if source.starts_with('/') || source.starts_with('~') || source.starts_with("..") {
                                out.push(danger(text, format!("{prog} {sub} {n} reaches the host")));
                                return Ok(());
                            }
                            return Err(format!("{prog} {sub} {n} {val}"));
                        }
                        // A mount is a recursive write: the container can write anywhere in it (.git/hooks, .envrc, ...).
                        if mode != Some("ro") {
                            return Err(format!("{prog} {sub} {n} {val}: a writable mount, the container can change anything in it"));
                        }
                        let w = Word { text: source.to_owned(), lit: vec![true; source.chars().count()], ..Default::default() };
                        let path = resolved(&path_of(&w, &ctx.cwd, &ctx.places.home).ok_or("a mount known only when it runs")?);
                        if !ctx.places.inside(&path) {
                            out.push(danger(text, format!("{prog} {sub} {n} reaches {}, outside your projects", path.display())));
                            return Ok(());
                        }
                        // Read-only, of a folder with nothing sensitive in it: the container only reads the project.
                        if let Some(x) = sensitive_under(&path, ctx.places, ctx.walk_budget)? {
                            return Err(format!("{prog} {sub} {n} {val} hands the container {x}"));
                        }
                    }
                    _ => return Err(format!("{prog} {sub} {n}")),
                }
            }
            out.push(rule(v));
            Ok(())
        }
        "build" => {
            let spec = Spec {
                short: "q",
                val: "tf",
                long: &["no-cache", "pull", "quiet", "rm", "force-rm", "load"],
                long_val: &["tag", "file", "build-arg", "target", "platform", "progress", "label", "cache-from"],
                pat: &["-t", "--tag", "--build-arg", "--target", "--platform", "--progress", "--label", "--cache-from"],
                ..SPEC
            };
            parse(rest, &spec).map_err(|o| format!("{prog} build {o}"))?;
            let v = verdict(text, Risk::Changes, "builds an image", Cover::Rule { norm: vec![prog.to_owned(), sub.to_owned()] });
            out.push(paths_checked(v, rest, ctx)?);
            Ok(())
        }
        "ps" | "images" | "version" | "info" | "logs" | "inspect" => {
            let spec = Spec { short: "aqf", val: "n", long: &["all", "quiet", "follow", "timestamps", "no-trunc"], long_val: &["format", "tail", "since", "until", "filter"], pat: &["--format", "--tail", "--since", "--until", "--filter"], ops: Ops::None, ..SPEC };
            parse(rest, &spec).map_err(|o| format!("{prog} {sub} {o}"))?;
            out.push(verdict(text, Risk::Changes, format!("{prog} {sub}"), Cover::Rule { norm: vec![prog.to_owned(), sub.to_owned()] }));
            Ok(())
        }
        "exec" => {
            let spec = Spec { short: "itd", val: "euw", long: &["interactive", "tty", "detach"], long_val: &["env", "user", "workdir", "env-file"], ..SPEC };
            let (_, after) = wrapped(&format!("{prog} exec"), rest, &spec)?;
            let inner = after.get(1..).filter(|r| !r.is_empty()).ok_or(format!("{prog} exec with nothing to run"))?;
            // What runs in the container is judged as if here: a container's folders may be yours.
            let sub = Simple { words: inner.to_vec(), text: text.to_owned(), ..Default::default() };
            let at = out.len();
            let mut inner_ctx = Ctx { depth: ctx.depth + 1, ..ctx.clone() };
            judge_simple(inner, &sub, &mut inner_ctx, out)?;
            for v in out[at..].iter_mut() {
                if !v.risk.always_asks() {
                    v.risk = Risk::Changes;
                    v.cover = Cover::Never;
                    v.reason = format!("runs a command in a container ({prog} exec)");
                }
            }
            Ok(())
        }
        _ => Err(format!("{prog} {sub}")),
    }
}

/// tar: a list or a create, with its archive named by `-f`. Extracting can't be read clearly: where its members land
/// is in the archive, not the command.
fn tar(text: &str, args: &[Word], ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    let mut words: Vec<Word> = args.to_vec();
    // The old style: `tar cvf x.tar src` is `tar -cvf x.tar src`.
    if let Some(first) = words.first_mut().filter(|f| !f.text.starts_with('-')) {
        first.text = format!("-{}", first.text);
    }
    let spec = Spec { short: "ctvzjJa", val: "f", long: &["create", "list", "verbose", "gzip", "bzip2", "xz", "auto-compress", "zstd", "force-local"], long_val: &["file", "exclude"], pat: &["--exclude"], ..SPEC };
    let parsed = parse(&words, &spec).map_err(|o| format!("tar {o}"))?;
    let create = parsed.iter().any(|a| matches!(a, Arg::Opt(n, _) if n == "-c" || n == "--create"));
    let list = parsed.iter().any(|a| matches!(a, Arg::Opt(n, _) if n == "-t" || n == "--list"));
    let file = parsed.iter().find_map(|a| match a {
        Arg::Opt(n, Some(v)) if n == "-f" || n == "--file" => Some(v.clone()),
        _ => None,
    });
    let file = file.ok_or("tar with no -f archive")?;
    // `host:path` is an archive on another machine, reached through rsh or ssh.
    let local = parsed.iter().any(|a| matches!(a, Arg::Opt(n, _) if n == "--force-local"));
    if file.text.contains(':') && !local {
        out.push(danger(text, "tar reaches another machine (an archive named host:path)"));
        return Ok(());
    }
    let operands: Vec<&Word> = parsed.iter().filter_map(|a| if let Arg::Operand(w) = a { Some(*w) } else { None }).collect();
    match (create, list) {
        (true, false) => {
            let mut paths = Vec::new();
            for o in &operands {
                paths.extend(paths_of(o, &ctx.cwd, ctx.places)?);
            }
            let mut v = verdict(text, Risk::Changes, "writes an archive (tar)", Cover::Never);
            let r = reads_with(text, paths, ctx.places, ctx.phase1);
            if r.risk != Risk::SafeRead {
                merge(&mut v, r);
            }
            if let Some(w) = write_to(text, &file, ctx)? {
                merge(&mut v, w);
            }
            out.push(v);
        }
        (false, true) => out.push(reads_with(text, paths_of(&file, &ctx.cwd, ctx.places)?, ctx.places, ctx.phase1)),
        _ => return Err("tar in a mode other than create or list".into()),
    }
    Ok(())
}

/// The file-changing programs the reader knows, with every option they take.
fn change_spec(prog: &str) -> Option<Spec> {
    Some(match prog {
        "cp" => Spec {
            short: "rRfinvpaulsPLdTxbH",
            val: "tS",
            long: &[
                "recursive", "force", "interactive", "no-clobber", "verbose", "archive", "link", "symbolic-link", "no-dereference", "dereference", "parents",
                "no-target-directory", "one-file-system", "remove-destination", "strip-trailing-slashes", "attributes-only", "debug",
            ],
            long_val: &["target-directory", "suffix", "no-preserve", "sparse"],
            long_opt: &["preserve", "update", "backup", "reflink"],
            pat: &["-S", "--suffix", "--no-preserve", "--sparse"],
            ..SPEC
        },
        "mv" => Spec {
            short: "finvuTb",
            val: "tS",
            long: &["force", "interactive", "no-clobber", "verbose", "no-target-directory", "strip-trailing-slashes", "debug", "no-copy"],
            long_val: &["target-directory", "suffix"],
            long_opt: &["update", "backup"],
            pat: &["-S", "--suffix"],
            ..SPEC
        },
        "mkdir" => Spec { short: "pv", val: "m", long: &["parents", "verbose"], long_val: &["mode"], pat: &["-m", "--mode"], ..SPEC },
        "touch" => Spec { short: "acmhf", val: "dtr", long: &["no-create", "no-dereference"], long_val: &["date", "time", "reference"], pat: &["-d", "-t", "--date", "--time"], paths: &["-r", "--reference"], ..SPEC },
        "ln" => Spec {
            short: "sfnrTvLPib",
            val: "tS",
            long: &["symbolic", "force", "no-dereference", "relative", "verbose", "logical", "physical", "interactive", "no-target-directory"],
            long_val: &["target-directory", "suffix"],
            long_opt: &["backup"],
            pat: &["-S", "--suffix"],
            ..SPEC
        },
        "chmod" => Spec { short: "vcfR", long: &["verbose", "changes", "silent", "quiet", "recursive", "preserve-root"], long_val: &["reference"], paths: &["--reference"], ..SPEC },
        _ => return None,
    })
}

/// A known file-changing program: what it writes (a wildcard there can't be read clearly), what it reads, each
/// checked; a change inside your projects, dangerous outside them or into a sensitive file.
fn change(text: &str, prog: &str, args: &[Word], spec: &Spec, ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    // chmod's symbolic modes look like options (`-x`, `-w`).
    let words: Vec<Word> = if prog == "chmod" {
        args.iter().map(|a| if a.text.len() > 1 && a.text.starts_with('-') && a.text[1..].chars().all(|c| "rwxXstugoa+-=,".contains(c)) { Word { text: format!("={}", a.text), ..a.clone() } } else { a.clone() }).collect()
    } else {
        args.to_vec()
    };
    let parsed = parse(&words, spec).map_err(|o| format!("{prog} {o}"))?;
    let mut operands: Vec<&Word> = Vec::new();
    let mut target_dir: Option<Word> = None;
    let mut reads_from: Vec<Word> = Vec::new();
    let mut symbolic = false;
    let mut relative = false;
    let mut recursive = false;
    for a in &parsed {
        match a {
            Arg::Operand(w) => operands.push(w),
            Arg::Opt(n, _) if prog == "ln" && (n == "-r" || n == "--relative") => relative = true,
            Arg::Opt(n, _) if prog == "cp" && matches!(n.as_str(), "-r" | "-R" | "-a" | "--recursive" | "--archive") => recursive = true,
            Arg::Opt(n, _) if prog == "cp" && (n == "-s" || n == "--symbolic-link") => symbolic = true,
            Arg::Opt(n, Some(v)) if n == "-t" || n == "--target-directory" => target_dir = Some(v.clone()),
            Arg::Opt(n, Some(v)) if spec.paths.contains(&n.as_str()) => reads_from.push(v.clone()),
            Arg::Opt(n, _) if n == "-s" || n == "--symbolic" => symbolic = true,
            Arg::Opt(n, _) if prog == "chmod" && (n == "-R" || n == "--recursive") => {
                out.push(danger(text, "chmod -R"));
                return Ok(());
            }
            _ => {}
        }
    }
    let mut written_words: Vec<Word> = Vec::new();
    let mut sources: Vec<&Word> = Vec::new();
    match prog {
        "cp" | "ln" => {
            let (dest, srcs) = match &target_dir {
                Some(t) => (Some(t.clone()), operands.clone()),
                None if operands.len() >= 2 => (Some(operands[operands.len() - 1].clone()), operands[..operands.len() - 1].to_vec()),
                // `ln -s target`: the link is made here, named as the target.
                None if prog == "ln" => (Some(Word { text: ".".into(), ..Default::default() }), operands.clone()),
                None => return Err(format!("{prog} with one operand")),
            };
            if let Some(d) = dest {
                written_words.push(d);
            }
            sources = srcs;
        }
        "mv" => {
            if let Some(t) = &target_dir {
                written_words.push(t.clone());
            }
            written_words.extend(operands.iter().map(|w| (*w).clone()));
        }
        "chmod" => {
            let files = if reads_from.is_empty() { operands.get(1..).unwrap_or(&[]) } else { &operands[..] };
            written_words.extend(files.iter().map(|w| (*w).clone()));
        }
        _ => written_words.extend(operands.iter().map(|w| (*w).clone())),
    }
    if written_words.is_empty() {
        return Err(format!("{prog} with nothing to change"));
    }
    let mut v = verdict(text, Risk::Changes, if prog == "mv" { "moves files" } else { "" }, if prog == "mv" { Cover::Never } else { Cover::Rule { norm: vec![prog.to_owned()] } });
    for w in &written_words {
        if let Some(x) = write_to(text, w, ctx)? {
            merge(&mut v, x);
        }
    }
    // A symlink: what later parts reach through it is not what they show, so they can't be read clearly.
    if symbolic {
        ctx.taint("makes a symlink");
    }
    // A symlink's target is read from the link's own folder (with -r, from here: ln makes it relative itself).
    if prog == "ln" && symbolic {
        let dest = written_words[0].clone();
        let dest_path = path_of(&dest, &ctx.cwd, &ctx.places.home).ok_or("a link known only when it runs")?;
        let link_dir = if relative {
            ctx.cwd.clone()
        } else if target_dir.is_some() || sources.len() > 1 || dest_path.is_dir() {
            dest_path.clone()
        } else {
            dest_path.parent().map(Path::to_path_buf).unwrap_or(dest_path.clone())
        };
        for s in &sources {
            if s.glob {
                return Err("a link to a wildcard".into());
            }
            let to = path_of(s, &link_dir, &ctx.places.home).ok_or("a link to a place known only when it runs")?;
            if !ctx.places.inside(&to) {
                merge(&mut v, danger(text, format!("links to {}, outside your projects", to.display())));
            } else if let Some(x) = sensitive(&to, ctx.places) {
                merge(&mut v, danger(text, format!("links to {x}")));
            }
        }
    } else {
        reads_from.extend(sources.iter().map(|w| (*w).clone()));
    }
    for r in &reads_from {
        for p in paths_of(r, &ctx.cwd, ctx.places)? {
            if !ctx.places.inside(&p) {
                merge(&mut v, danger(text, format!("{} is outside your projects", p.display())));
            } else if let Some(x) = sensitive(&p, ctx.places) {
                merge(&mut v, danger(text, format!("touches {x}")));
            } else if recursive && p.is_dir() {
                // A recursive copy reads through the links in it.
                if let Some(o) = links_out(&p, ctx.places, ctx.walk_budget)?.first() {
                    merge(&mut v, danger(text, format!("copies through a link to {}, outside your projects", o.display())));
                }
            }
        }
    }
    out.push(v);
    Ok(())
}

/// Build and test tools (a subcommand, and the options each takes).
const TOOLS: &[&str] = &["cargo", "npm", "pnpm", "yarn", "bun", "npx", "bunx", "pnpx", "uv", "poetry", "pdm", "hatch", "make", "gmake", "go", "pytest", "pip", "pip3", "uvx", "pipx"];

const CARGO_LONG: &[&str] = &[
    "quiet", "verbose", "release", "all-targets", "all-features", "no-default-features", "workspace", "all", "lib", "bins", "tests", "examples", "benches",
    "locked", "offline", "frozen", "no-run", "no-fail-fast", "doc", "keep-going", "ignore-rust-version", "check", "no-deps", "duplicates", "no-dedupe", "fix",
    "allow-dirty", "allow-staged", "open",
];
const CARGO_VAL: &[&str] = &[
    "package", "features", "target", "bin", "example", "test", "bench", "profile", "jobs", "target-dir", "manifest-path", "color", "message-format", "exclude",
    "depth", "prefix", "edges", "invert", "format-version", "precise",
];

fn cargo_spec(sub: &str) -> Option<Spec> {
    matches!(sub, "build" | "b" | "check" | "c" | "test" | "t" | "run" | "r" | "clippy" | "doc" | "d" | "bench" | "clean" | "tree" | "metadata" | "fmt" | "update" | "fetch")
        .then_some(Spec { short: "qvr", val: "pjFei", long: CARGO_LONG, long_val: CARGO_VAL, long_opt: &["timings"], pat: &["-p", "--package", "-F", "--features", "--bin", "--example", "--test", "--bench", "--profile", "--color", "--message-format", "--exclude", "--target", "-e", "--edges", "-i", "--invert", "--prefix", "--precise"], ..SPEC })
}

const NPM_SPEC: Spec = Spec {
    short: "syr",
    val: "wFC",
    long: &["silent", "if-present", "ignore-scripts", "workspaces", "include-workspace-root", "json", "parseable", "long", "all", "yes", "no-workspaces", "recursive"],
    long_val: &["workspace", "prefix", "filter", "loglevel", "dir"],
    pat: &["-w", "--workspace", "-F", "--filter", "--loglevel"],
    ..SPEC
};

/// Whether `name` is a program of the project's own (`node_modules/.bin`, `.venv/bin`), looked for from the folder up
/// to the project's top.
fn local_bin(name: &str, ctx: &Ctx, dirs: &[&str]) -> bool {
    if name.contains('/') || name.is_empty() {
        return false;
    }
    let mut d = ctx.cwd.clone();
    loop {
        if !ctx.places.inside(&d) {
            return false;
        }
        // The program itself must be in the project, not a link out of it.
        if let Some(found) = dirs.iter().map(|b| d.join(b).join(name)).find(|f| f.is_file()) {
            return ctx.places.inside(&resolved(&found));
        }
        if !d.pop() {
            return false;
        }
    }
}

/// What a runner runs: judged as itself when the reader knows it, else run as the project's own program when it is
/// one; a program that would be downloaded can't be read clearly.
fn run_inner(text: &str, runner: &str, inner: &[Word], norm: Vec<String>, bins: &[&str], ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    let first = inner.first().ok_or(format!("{runner} with nothing to run"))?;
    let name = program_of(first).0;
    let sub = Simple { words: inner.to_vec(), text: text.to_owned(), ..Default::default() };
    let mut probe = Vec::new();
    let mut inner_ctx = Ctx { depth: ctx.depth + 1, ..ctx.clone() };
    match judge_simple(inner, &sub, &mut inner_ctx, &mut probe) {
        Ok(()) => {
            if let Some(d) = probe.into_iter().find(|v| v.risk.always_asks()) {
                out.push(d);
                return Ok(());
            }
        }
        Err(e) if e.starts_with(UNKNOWN) && local_bin(&name, ctx, bins) => {}
        Err(e) if e.starts_with(UNKNOWN) => return Err(format!("{runner} may download and run {name}")),
        Err(e) => return Err(e),
    }
    let v = verdict(text, Risk::Changes, format!("runs {name} through {runner}"), Cover::Rule { norm });
    out.push(paths_checked(v, &inner[1..], ctx)?);
    Ok(())
}

/// Build and test tools: each subcommand the reader knows, with its own options; anything else is unclear.
fn tool(text: &str, prog: &str, args: &[Word], ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    let plain = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "-_:.".contains(c));
    match prog {
        "make" | "gmake" => {
            make_args(args)?;
            let targets: Vec<String> = args.iter().filter(|a| !a.text.starts_with('-') && is_assignment(a).is_none()).map(|a| a.text.clone()).collect();
            if let Some(t) = targets.iter().find(|t| !plain(t)) {
                return Err(format!("make {}", shown(t)));
            }
            // A rule names its exact targets.
            let norm = std::iter::once(prog.to_owned()).chain(targets).collect();
            out.push(paths_checked(verdict(text, Risk::Changes, "", Cover::Rule { norm }), args, ctx)?);
            Ok(())
        }
        "cargo" => {
            let k = subcommand_at(prog, args)?;
            let sub = args.get(k).map(|a| a.text.clone()).ok_or("cargo with no subcommand")?;
            let spec = cargo_spec(&sub).ok_or(format!("cargo {}", shown(&sub)))?;
            parse(&args[k + 1..], &spec).map_err(|o| format!("cargo {sub} {o}"))?;
            out.push(paths_checked(verdict(text, Risk::Changes, "", Cover::Rule { norm: vec![prog.to_owned(), sub] }), &args[k + 1..], ctx)?);
            Ok(())
        }
        "npm" | "pnpm" | "yarn" | "bun" => {
            let k = subcommand_at(prog, args)?;
            let sub = args.get(k).map(|a| a.text.clone()).ok_or(format!("{prog} with no subcommand"))?;
            let rest = &args[k + 1..];
            match sub.as_str() {
                "run" | "run-script" | "rum" | "urn" => {
                    let (_, after) = wrapped(&format!("{prog} run"), rest, &NPM_SPEC)?;
                    let script = after.first().ok_or(format!("{prog} run with no script"))?;
                    if !plain(&script.text) {
                        return Err(format!("{prog} run {}", shown(&script.text)));
                    }
                    parse(&after[1..], &NPM_SPEC).map_err(|o| format!("{prog} run {o}"))?;
                    let norm = vec![prog.to_owned(), "run".into(), script.text.clone()];
                    out.push(paths_checked(verdict(text, Risk::Changes, "", Cover::Rule { norm }), rest, ctx)?);
                    Ok(())
                }
                "test" | "t" | "tst" | "start" | "ls" | "list" | "outdated" | "why" | "explain" => {
                    parse(rest, &NPM_SPEC).map_err(|o| format!("{prog} {sub} {o}"))?;
                    out.push(paths_checked(verdict(text, Risk::Changes, "", Cover::Rule { norm: vec![prog.to_owned(), sub] }), rest, ctx)?);
                    Ok(())
                }
                "exec" | "x" if prog != "bun" => {
                    let spec = Spec { short: "yq", long: &["yes", "no", "quiet"], ..SPEC };
                    let (_, inner) = wrapped(&format!("{prog} exec"), rest, &spec)?;
                    let name = inner.first().map(|w| program_of(w).0).unwrap_or_default();
                    run_inner(text, &format!("{prog} exec"), inner, vec![prog.to_owned(), sub, name], &["node_modules/.bin"], ctx, out)
                }
                _ => Err(format!("{prog} {}", shown(&sub))),
            }
        }
        "npx" | "bunx" | "pnpx" => {
            let spec = Spec { short: "yq", long: &["yes", "no", "quiet", "no-install", "prefer-offline", "offline"], ..SPEC };
            let (_, inner) = wrapped(prog, args, &spec)?;
            let name = inner.first().map(|w| program_of(w).0).unwrap_or_default();
            run_inner(text, prog, inner, vec![prog.to_owned(), name], &["node_modules/.bin"], ctx, out)
        }
        "uv" | "poetry" | "pdm" | "hatch" => {
            let k = subcommand_at(prog, args)?;
            let sub = args.get(k).map(|a| a.text.clone()).ok_or(format!("{prog} with no subcommand"))?;
            let rest = &args[k + 1..];
            let spec = Spec {
                short: "qv",
                long: &["quiet", "verbose", "frozen", "locked", "offline", "no-sync", "all-extras", "no-dev", "isolated", "no-cache"],
                long_val: &["extra", "group", "package", "directory", "project"],
                pat: &["--extra", "--group", "--package"],
                paths: &["--directory", "--project"],
                ..SPEC
            };
            match sub.as_str() {
                "run" => {
                    let (opts, inner) = wrapped(&format!("{prog} run"), rest, &spec)?;
                    for o in opts {
                        if let Arg::Opt(n, Some(v)) = o {
                            if spec.paths.contains(&n.as_str()) {
                                let p = path_of(&v, &ctx.cwd, &ctx.places.home).ok_or("a folder known only when it runs")?;
                                if !ctx.places.inside(&p) {
                                    out.push(danger(text, format!("{prog} run in {}, outside your projects", p.display())));
                                    return Ok(());
                                }
                            }
                        }
                    }
                    let name = inner.first().map(|w| program_of(w).0).unwrap_or_default();
                    run_inner(text, &format!("{prog} run"), inner, vec![prog.to_owned(), "run".into(), name], &[".venv/bin", "venv/bin"], ctx, out)
                }
                "lock" | "tree" | "venv" | "version" | "check" | "show" => {
                    parse(rest, &spec).map_err(|o| format!("{prog} {sub} {o}"))?;
                    out.push(paths_checked(verdict(text, Risk::Changes, "", Cover::Rule { norm: vec![prog.to_owned(), sub] }), rest, ctx)?);
                    Ok(())
                }
                _ => Err(format!("{prog} {}", shown(&sub))),
            }
        }
        "uvx" | "pipx" => Err(format!("{prog} downloads and runs a package")),
        "go" => go(text, args, ctx, out),
        "pytest" => {
            let spec = Spec {
                short: "qvxsl",
                val: "kmr",
                long: &["lf", "ff", "last-failed", "failed-first", "exitfirst", "verbose", "quiet", "no-header", "collect-only", "co", "sw", "stepwise", "showlocals", "strict-markers", "disable-warnings", "new-first", "nf"],
                long_val: &["tb", "maxfail", "durations", "capture", "junitxml", "junit-xml", "ignore", "deselect", "import-mode", "rootdir"],
                pat: &["-k", "-m", "-r", "--tb", "--maxfail", "--durations", "--capture", "--import-mode"],
                ..SPEC
            };
            parse(args, &spec).map_err(|o| format!("pytest {o}"))?;
            out.push(paths_checked(verdict(text, Risk::Changes, "", Cover::Rule { norm: vec![prog.to_owned()] }), args, ctx)?);
            Ok(())
        }
        "pip" | "pip3" => {
            let sub = args.first().map(|a| a.text.clone()).unwrap_or_default();
            if !matches!(sub.as_str(), "list" | "show" | "freeze" | "check") {
                return Err(format!("{prog} {}", shown(&sub)));
            }
            let spec = Spec { short: "o", long: &["outdated", "uptodate", "user", "local", "not-required", "files", "verbose"], long_val: &["format"], ops: Ops::None, ..SPEC };
            parse(&args[1..], &spec).map_err(|o| format!("{prog} {sub} {o}"))?;
            out.push(verdict(text, Risk::Changes, "", Cover::Rule { norm: vec![prog.to_owned(), sub] }));
            Ok(())
        }
        _ => Err(format!("{UNKNOWN}{prog}")),
    }
}

/// go: its build, test and tidy-up subcommands, each flag known (single dash, `=` or the next word for a value).
fn go(text: &str, args: &[Word], ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    const FLAGS: &[&str] = &["v", "x", "n", "a", "race", "msan", "asan", "short", "cover", "failfast", "json", "trimpath", "benchmem", "modcacherw", "i", "work", "m", "u"];
    const VALUED: &[&str] = &[
        // Not -ldflags, -gcflags, -asmflags, -toolexec, -exec, -overlay, -modfile, -pgo: each can run or load other code.
        "count", "run", "skip", "tags", "timeout", "bench", "benchtime", "cpu", "parallel", "coverprofile", "o", "p", "mod", "covermode", "coverpkg", "shuffle",
        "cpuprofile", "memprofile", "blockprofile", "mutexprofile", "trace", "outputdir", "buildvcs", "list", "fuzz", "fuzztime", "f",
    ];
    const WRITES: &[&str] = &["o", "coverprofile", "cpuprofile", "memprofile", "blockprofile", "mutexprofile", "trace", "outputdir"];
    let sub = args.first().map(|a| a.text.clone()).ok_or("go with no subcommand")?;
    let mut norm = vec!["go".to_owned(), sub.clone()];
    let mut k = 1;
    match sub.as_str() {
        "build" | "test" | "vet" | "fmt" | "run" | "list" | "version" | "doc" | "clean" => {}
        "env" if !args.iter().any(|a| a.text == "-w" || a.text == "-u") => {}
        "mod" => {
            let m = args.get(1).map(|a| a.text.clone()).unwrap_or_default();
            if !matches!(m.as_str(), "tidy" | "download" | "verify" | "graph" | "why") {
                return Err(format!("go mod {}", shown(&m)));
            }
            norm.push(m);
            k = 2;
        }
        _ => return Err(format!("go {}", shown(&sub))),
    }
    let mut v = verdict(text, Risk::Changes, "", Cover::Rule { norm });
    let mut i = k;
    while i < args.len() {
        let t = args[i].text.as_str();
        if t == "-args" || t == "--" {
            break;
        }
        if t.starts_with('-') && t != "-" {
            let body = t.trim_start_matches('-');
            let (name, val) = body.split_once('=').map_or((body, None), |(n, v)| (n, Some(v.to_owned())));
            if FLAGS.contains(&name) && val.is_none() {
            } else if VALUED.contains(&name) {
                let val = match val {
                    Some(v) => Word { text: v, ..args[i].clone() },
                    None => {
                        i += 1;
                        args.get(i).ok_or(format!("go -{name} with no value"))?.clone()
                    }
                };
                if WRITES.contains(&name) {
                    if let Some(w) = write_to(text, &val, ctx)? {
                        merge(&mut v, w);
                    }
                }
            } else {
                return Err(format!("go -{name}"));
            }
        }
        i += 1;
    }
    out.push(paths_checked(v, &args[k..], ctx)?);
    Ok(())
}

/// make's options: only those that change neither which makefile nor which shell runs; a variable set on its command
/// line only to a plain number.
fn make_args(args: &[Word]) -> Result<(), Unclear> {
    for a in args {
        let t = a.text.as_str();
        if let Some(name) = is_assignment(a).filter(|_| !t.starts_with('-')) {
            let value = &t[name.len() + 1..];
            if !value.chars().all(|c| c.is_ascii_digit()) {
                return Err(format!("make {name}= changes what make runs"));
            }
        } else if t.starts_with('-') {
            let ok = matches!(t, "-k" | "-s" | "-B" | "-n" | "-q" | "-w" | "-i" | "--keep-going" | "--silent" | "--quiet" | "--always-make" | "--dry-run" | "--just-print" | "--no-print-directory" | "--print-directory")
                || t.strip_prefix("-j").is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()))
                || t.strip_prefix("--jobs").is_some_and(|n| n.is_empty() || n.strip_prefix('=').is_some_and(|n| n.chars().all(|c| c.is_ascii_digit())));
            if !ok {
                return Err(format!("make {t}"));
            }
        }
    }
    Ok(())
}

/// An interpreter: a script in your projects is a program; code written inline, or piped in, can't be read.
fn interpreter(text: &str, prog: &str, args: &[Word], piped_in: bool, ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    let mut i = 0;
    while i < args.len() {
        let a = args[i].text.as_str();
        if matches!(a, "-c" | "-e" | "-E" | "--eval" | "-p" | "--print" | "-r" | "--require" | "--import" | "--loader" | "-i") || (a.starts_with("-c") && prog.starts_with("python")) || a.starts_with("--eval=") {
            return Err(format!("{prog} runs code written inline"));
        }
        if a == "-m" && prog.starts_with("python") {
            let Some(module) = args.get(i + 1) else { break };
            if !module.text.chars().all(|c| c.is_ascii_alphanumeric() || "_.".contains(c)) {
                return Err("python -m with an odd module".into());
            }
            if matches!(module.text.as_str(), "pip" | "pip3" | "ensurepip") && args[i + 2..].iter().any(|a| matches!(a.text.as_str(), "install" | "download" | "wheel")) {
                out.push(danger(text, "pip installs packages, which run their own install code"));
                return Ok(());
            }
            // Only modules that check or test the project; others serve, unpack, install or run what they're given.
            if !PYTHON_MODULES.contains(&module.text.as_str()) {
                return Err(format!("{prog} -m {}", module.text));
            }
            let v = verdict(text, Risk::Changes, "runs a module", Cover::Rule { norm: vec![prog.to_owned(), "-m".into(), module.text.clone()] });
            out.push(paths_checked(v, &args[i + 2..], ctx)?);
            return Ok(());
        }
        if a == "-" {
            break;
        }
        if !a.starts_with('-') {
            return match path_of(&args[i], &ctx.cwd, &ctx.places.home) {
                Some(path) if ctx.places.inside(&path) && !args[i].glob && sensitive(&path, ctx.places).is_none() => {
                    let v = verdict(text, Risk::Changes, "runs a script in your projects", Cover::Rule { norm: vec![prog.to_owned(), args[i].text.clone()] });
                    out.push(paths_checked(v, &args[i + 1..], ctx)?);
                    Ok(())
                }
                _ => {
                    out.push(danger(text, format!("runs {}, outside your projects", args[i].text)));
                    Ok(())
                }
            };
        }
        // Options before the script: only those that change nothing it runs.
        if !matches!(a, "-u" | "-B" | "-O" | "-OO" | "-q" | "-s" | "-S" | "-I" | "-v" | "-b" | "-bb" | "-W" | "-X" | "--no-warnings" | "--enable-source-maps" | "-w") {
            return Err(format!("{prog} {a}"));
        }
        if matches!(a, "-W" | "-X") {
            i += 1;
        }
        i += 1;
    }
    let _ = piped_in;
    Err(format!("{prog} with no script reads its code from its input"))
}

/// sed: a plain substitution, deletion or print reads (or, with `-i`, edits the files it names); a script that can run
/// commands or write files (`e`, `w`, `r`, …) can't be read.
fn sed(text: &str, args: &[Word], ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    let spec = Spec {
        short: "nErsuz",
        val: "ef",
        opt: "i",
        long: &["quiet", "silent", "regexp-extended", "separate", "unbuffered", "null-data", "posix", "debug", "sandbox", "follow-symlinks"],
        long_val: &["expression", "file", "line-length"],
        long_opt: &["in-place"],
        ..SPEC
    };
    let parsed = parse(args, &spec).map_err(|o| format!("sed {o}"))?;
    let mut scripts: Vec<String> = Vec::new();
    let mut operands: Vec<&Word> = Vec::new();
    let mut in_place = false;
    for a in &parsed {
        match a {
            Arg::Opt(n, Some(v)) if n == "-e" || n == "--expression" => scripts.push(v.text.clone()),
            Arg::Opt(n, _) if n == "-f" || n == "--file" => return Err("sed -f runs a script file".into()),
            Arg::Opt(n, v) if n == "-i" || n == "--in-place" => {
                // A backup suffix with a `/` or `*` names where the backup goes.
                if v.as_ref().is_some_and(|v| v.text.contains(['/', '*'])) {
                    return Err("sed -i with a backup path".into());
                }
                in_place = true;
            }
            Arg::Operand(w) => operands.push(w),
            _ => {}
        }
    }
    if scripts.is_empty() {
        if operands.is_empty() {
            return Err("sed with no script".into());
        }
        scripts.push(operands.remove(0).text.clone());
    }
    for s in &scripts {
        if !plain_sed(s) {
            return Err("a sed script that can run commands or write files".into());
        }
    }
    if !in_place {
        let mut paths = Vec::new();
        for o in &operands {
            paths.extend(paths_of(o, &ctx.cwd, ctx.places)?);
        }
        out.push(reads_with(text, paths, ctx.places, ctx.phase1));
        return Ok(());
    }
    if operands.is_empty() {
        return Err("sed -i with no file".into());
    }
    let mut v = verdict(text, Risk::Changes, "edits files (sed -i)", Cover::Never);
    for o in operands {
        if let Some(w) = write_to(text, o, ctx)? {
            merge(&mut v, w);
        }
    }
    out.push(v);
    Ok(())
}

/// `s/a/b/flags` (flags only g, i, I, p, digits), or an address with `d`, `p` or `q`, joined by `;`.
fn plain_sed(script: &str) -> bool {
    script.split([';', '\n']).map(str::trim).filter(|c| !c.is_empty()).all(|cmd| {
        let c: Vec<char> = cmd.chars().collect();
        if c.first() == Some(&'s') && c.len() > 1 {
            let d = c[1];
            if d.is_alphanumeric() || d == '\\' || d == ' ' {
                return false;
            }
            let mut parts = 0;
            let mut k = 2;
            while k < c.len() && parts < 2 {
                if c[k] == '\\' {
                    k += 2;
                    continue;
                }
                if c[k] == d {
                    parts += 1;
                }
                k += 1;
            }
            parts == 2 && c[k..].iter().all(|f| "giIp0123456789".contains(*f))
        } else {
            let addr: String = cmd.chars().take_while(|ch| ch.is_ascii_digit() || matches!(ch, ',' | '$')).collect();
            matches!(&cmd[addr.len()..], "d" | "p" | "q" | "") && !(addr.is_empty() && cmd.is_empty())
        }
    })
}

/// The options a subcommand program may be given before its subcommand without asking (each takes a value when it
/// says `=`). Anything else before the subcommand: unclear.
fn global_opts(prog: &str) -> (&'static [&'static str], &'static [&'static str]) {
    match prog {
        "cargo" => (&["-q", "--quiet", "-v", "-vv", "--verbose", "--locked", "--offline", "--frozen"], &["--color"]),
        "npm" | "pnpm" | "yarn" | "bun" => (&["-s", "--silent", "-r", "--recursive"], &["-w", "--workspace", "--prefix", "-C", "--dir", "--filter", "-F"]),
        "uv" | "poetry" | "pdm" | "hatch" => (&["-q", "--quiet", "-v", "--verbose", "--no-cache", "--offline", "--frozen", "--locked"], &["--directory", "--project"]),
        _ => (&[], &[]),
    }
}

/// Where the subcommand is: after the program's known options before it. `Err`: an option it doesn't know there.
fn subcommand_at(prog: &str, args: &[Word]) -> Result<usize, Unclear> {
    let (plain, valued) = global_opts(prog);
    let mut i = 0;
    while i < args.len() {
        let t = args[i].text.as_str();
        if (prog == "cargo" || prog == "rustup") && t.starts_with('+') && t[1..].chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c)) {
            i += 1;
            continue;
        }
        if !t.starts_with('-') {
            return Ok(i);
        }
        if plain.contains(&t) {
            i += 1;
        } else if valued.contains(&t) {
            i += 2;
        } else if valued.iter().any(|v| v.starts_with("--") && t.strip_prefix(v).is_some_and(|r| r.starts_with('='))) {
            i += 1;
        } else {
            return Err(format!("{prog} {t} before the subcommand"));
        }
    }
    Ok(args.len())
}

/// A part that changes something, with every path it names checked (operands, `--x=v`, `-xVALUE`, `k=v`, wildcards
/// expanded): outside your projects, or into a sensitive folder or file, it is dangerous.
fn paths_checked(mut v: Verdict, args: &[Word], ctx: &Ctx) -> Result<Verdict, Unclear> {
    for a in args {
        let t = a.text.as_str();
        let mut candidates: Vec<Word> = Vec::new();
        if let Some(long) = t.strip_prefix("--") {
            if let Some((_, val)) = long.split_once('=') {
                candidates.push(Word { text: val.to_owned(), tilde: val.starts_with('~'), glob: a.glob && is_glob(val), ..a.clone() });
            }
        } else if t.starts_with('-') && t.len() > 2 {
            // `-xVALUE`, and a single-dash long option's `-flag=value` (go's way).
            let rest = &t[2..];
            candidates.push(Word { text: rest.to_owned(), tilde: rest.starts_with('~'), glob: a.glob && is_glob(rest), ..a.clone() });
            if let Some((_, val)) = t.split_once('=') {
                candidates.push(Word { text: val.to_owned(), tilde: val.starts_with('~'), glob: a.glob && is_glob(val), ..a.clone() });
            }
        } else if !t.starts_with('-') {
            candidates.push(a.clone());
            if let Some(name) = is_assignment(a) {
                let val = &t[name.len() + 1..];
                candidates.push(Word { text: val.to_owned(), tilde: val.starts_with('~'), glob: a.glob && is_glob(val), ..a.clone() });
            }
        }
        for c in candidates {
            if !looks_like_path(&c) || c.text.contains("://") {
                continue;
            }
            for p in paths_of(&c, &ctx.cwd, ctx.places)? {
                if !ctx.places.inside(&p) {
                    return Ok(danger(&v.text, format!("{} is outside your projects", c.text)));
                }
                if let Some(s) = sensitive(&p, ctx.places) {
                    return Ok(danger(&v.text, format!("touches {s}")));
                }
            }
        }
        // A wildcard at a word's start could turn into options.
        if a.glob && a.wild_start() {
            v.cover = Cover::Never;
            if v.reason.is_empty() {
                v.reason = "a wildcard could turn into options".into();
            }
        }
    }
    Ok(v)
}

/// The symlinks under `root` (not followed) that lead outside your projects: a read that follows links reaches them.
/// Always recurses into subfolders; exceeding the entry limit or optional time budget fails closed (`Err`).
fn links_out(root: &Path, places: &Places, budget: Option<std::time::Duration>) -> Result<Vec<PathBuf>, Unclear> {
    let start = std::time::Instant::now();
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    let mut out = Vec::new();
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > 50_000 || (seen % 64 == 0 && budget.is_some_and(|b| start.elapsed() > b)) {
                return Err(format!("{WALK_LIMIT_PREFIX} where their links lead"));
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_symlink() {
                let r = resolved(&e.path());
                if !places.inside(&r) {
                    out.push(r);
                }
            } else if ft.is_dir() {
                stack.push(e.path());
            }
        }
    }
    Ok(out)
}

/// The first sensitive entry under `root`, its links' targets included: a mount of it hands the container all of it.
/// Always recurses into subfolders; exceeding the entry limit or optional time budget fails closed (`Err`).
fn sensitive_under(root: &Path, places: &Places, budget: Option<std::time::Duration>) -> Result<Option<String>, Unclear> {
    let extra = |p: &Path| budget.and_then(|_| phase1_extra_secret(p));
    if let Some(x) = sensitive(root, places).or_else(|| extra(root)) {
        return Ok(Some(x));
    }
    let start = std::time::Instant::now();
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > 50_000 || (seen % 64 == 0 && budget.is_some_and(|b| start.elapsed() > b)) {
                return Err(format!("{WALK_LIMIT_PREFIX} what a mount hands over"));
            }
            let Ok(ft) = e.file_type() else { continue };
            let path = e.path();
            if let Some(x) = sensitive(&path, places).or_else(|| extra(&path)) {
                return Ok(Some(x));
            }
            if ft.is_symlink() {
                let r = resolved(&path);
                if !places.inside(&r) {
                    return Ok(Some(format!("a link to {}, outside your projects", r.display())));
                }
                if let Some(x) = sensitive(&r, places).or_else(|| extra(&r)) {
                    return Ok(Some(x));
                }
            } else if ft.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(None)
}

/// A program on the safe-read list: safe inside your projects with only its own options; reading outside them is
/// allowed folder by folder. An option not on its list: not a safe read (it asks, with no rule).
fn safe_read(text: &str, prog: &str, args: &[Word], spec: &Spec, ctx: &Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    // An option not on its list: what it does is not known.
    let parsed = parse(args, spec).map_err(|o| format!("{prog} {o}"))?;
    // date: any word that isn't +FORMAT or an option's value sets the clock.
    if prog == "date" {
        let mut prev = "";
        for a in args {
            let t = a.text.as_str();
            if !t.starts_with('-') && !t.starts_with('+') && !matches!(prev, "-d" | "-r" | "--date" | "--reference" | "--rfc-3339") {
                out.push(verdict(text, Risk::Changes, "date with a date to set", Cover::Never));
                return Ok(());
            }
            prev = t;
        }
    }
    let mut operands: Vec<&Word> = Vec::new();
    let mut pattern_given = false;
    let mut files_only = false;
    let mut follows = false;
    let mut recursive = false;
    let mut opt_values: Vec<Word> = Vec::new();
    for a in &parsed {
        match a {
            Arg::Opt(n, v) => {
                let n = n.as_str();
                if matches!(n, "-e" | "--regexp" | "-f" | "--file") && spec.ops == Ops::PatternThenPaths {
                    pattern_given = true;
                }
                if matches!(n, "--files" | "--type-list") && prog == "rg" {
                    files_only = true;
                }
                if matches!(n, "-c" | "--check") && matches!(prog, "sha256sum" | "md5sum" | "sha1sum" | "sha512sum" | "b2sum" | "cksum") {
                    return Err(format!("{prog} -c reads the files its list names"));
                }
                // Reads that follow symlinks as they go.
                follows |= match prog {
                    "grep" | "egrep" | "fgrep" => matches!(n, "-R" | "--dereference-recursive"),
                    "rg" | "fd" | "fdfind" => matches!(n, "-L" | "--follow"),
                    "ls" => matches!(n, "-L" | "--dereference"),
                    "tree" => n == "-l",
                    "du" => matches!(n, "-L" | "--dereference"),
                    _ => false,
                };
                recursive |= matches!((prog, n), ("ls", "-R" | "--recursive"));
                // Every recursive read checks the links it may pass, whether or not the program says it follows them.
                follows |= match prog {
                    "grep" | "egrep" | "fgrep" => matches!(n, "-r" | "--recursive") || (matches!(n, "-d" | "--directories") && v.as_ref().is_some_and(|v| v.text == "recurse")),
                    "diff" => matches!(n, "-r" | "--recursive"),
                    "ls" => matches!(n, "-R" | "--recursive"),
                    _ => false,
                };
                if let Some(v) = v {
                    if spec.paths.contains(&n) || (!spec.pat.contains(&n) && looks_like_path(v)) {
                        opt_values.push(v.clone());
                    }
                }
            }
            Arg::Operand(w) => operands.push(w),
        }
    }
    if prog == "ls" {
        follows &= recursive;
    }
    // uniq writes its second file.
    if prog == "uniq" && operands.len() > 1 {
        let mut v = verdict(text, Risk::Changes, "uniq writes its second file", Cover::Never);
        if let Some(w) = write_to(text, operands[1], ctx)? {
            merge(&mut v, w);
        }
        for p in paths_of(operands[0], &ctx.cwd, ctx.places)? {
            if !ctx.places.inside(&p) || secret_with(&p, ctx.places, ctx.phase1).is_some() {
                merge(&mut v, read_outside_with(text, vec![p], ctx.places, ctx.phase1));
            }
        }
        if operands.len() > 2 {
            return Err("uniq with more than two files".into());
        }
        out.push(v);
        return Ok(());
    }
    let paths: Vec<&Word> = match spec.ops {
        Ops::None => Vec::new(),
        Ops::Paths => operands.clone(),
        Ops::PatternThenPaths => operands.iter().copied().skip(if pattern_given || files_only { 0 } else { 1 }).collect(),
    };
    // A wildcard at an operand's start could turn into options.
    if paths.iter().any(|a| a.glob && a.wild_start()) && !args.iter().any(|a| a.text == "--") {
        out.push(verdict(text, Risk::Changes, "a wildcard could turn into options", Cover::Never));
        return Ok(());
    }
    let mut all: Vec<PathBuf> = Vec::new();
    if paths.is_empty() && spec.ops != Ops::None {
        all.push(ctx.cwd.clone());
    }
    for a in paths.into_iter().chain(opt_values.iter()) {
        all.extend(paths_of(a, &ctx.cwd, ctx.places)?);
    }
    if follows {
        let mut more = Vec::new();
        for p in all.iter().filter(|p| ctx.places.inside(p) && p.is_dir()) {
            more.extend(links_out(p, ctx.places, ctx.walk_budget)?);
        }
        all.extend(more);
    }
    out.push(reads_with(text, all, ctx.places, ctx.phase1));
    Ok(())
}

fn find(text: &str, args: &[Word], ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    const NO_ARG: &[&str] = &[
        "-print", "-print0", "-ls", "-empty", "-prune", "-o", "-or", "-a", "-and", "-not", "!", "(", ")", ",", "-follow", "-xdev", "-mount", "-depth",
        "-nouser", "-nogroup", "-readable", "-writable", "-executable", "-true", "-false", "-quit", "-daystart", "-noleaf", "-ignore_readdir_race",
    ];
    const ONE_ARG: &[&str] = &[
        "-name", "-iname", "-path", "-ipath", "-wholename", "-iwholename", "-regex", "-iregex", "-type", "-xtype", "-maxdepth", "-mindepth", "-size",
        "-mtime", "-mmin", "-atime", "-amin", "-ctime", "-cmin", "-perm", "-user", "-group", "-uid", "-gid", "-links", "-inum", "-printf", "-regextype",
        "-fstype", "-lname", "-ilname", "-used", "-newer", "-anewer", "-cnewer", "-samefile", "-newermt",
    ];
    let lead = args.iter().take_while(|a| matches!(a.text.as_str(), "-L" | "-H" | "-P")).count();
    let mut follows = args[..lead].iter().any(|a| a.text == "-L");
    let args = &args[lead..];
    let n = args.iter().take_while(|a| !(a.text.starts_with('-') || a.text == "(" || a.text == "!" || a.text == ")")).count();
    let (roots, expr) = args.split_at(n);
    if args.iter().any(|a| a.glob && !a.quoted) {
        out.push(verdict(text, Risk::Changes, "a wildcard could turn into options", Cover::Never));
        return Ok(());
    }
    let mut not_safe: Option<String> = None;
    let mut read_values: Vec<Word> = Vec::new();
    let mut i = 0;
    while i < expr.len() {
        let t = expr[i].text.as_str();
        match t {
            "-delete" => {
                out.push(danger(text, "find -delete deletes files"));
                return Ok(());
            }
            "-exec" | "-execdir" | "-ok" | "-okdir" => return Err(format!("find {t} runs a command on each file found")),
            "-fprint" | "-fprint0" | "-fls" | "-fprintf" => return Err(format!("find {t} writes a file")),
            "-follow" => {
                follows = true;
                i += 1;
            }
            _ if NO_ARG.contains(&t) => i += 1,
            _ if ONE_ARG.contains(&t) => {
                if matches!(t, "-newer" | "-anewer" | "-cnewer" | "-samefile") {
                    if let Some(v) = expr.get(i + 1) {
                        read_values.push(v.clone());
                    }
                }
                i += 2;
            }
            _ => {
                not_safe.get_or_insert(format!("find {t} is not a safe read"));
                i += 1;
            }
        }
    }
    let roots: Vec<Word> = if roots.is_empty() { vec![Word { text: ".".into(), ..Default::default() }] } else { roots.to_vec() };
    let mut all = Vec::new();
    for r in roots.iter().chain(read_values.iter()) {
        all.extend(paths_of(r, &ctx.cwd, ctx.places)?);
    }
    if follows {
        let mut more = Vec::new();
        for p in all.iter().filter(|p| ctx.places.inside(p) && p.is_dir()) {
            more.extend(links_out(p, ctx.places, ctx.walk_budget)?);
        }
        all.extend(more);
    }
    let mut v = reads_with(text, all, ctx.places, ctx.phase1);
    if let Some(why) = not_safe {
        if !v.risk.always_asks() {
            v.risk = v.risk.max(Risk::Changes);
            v.cover = Cover::Never;
            v.reason = why;
        }
    }
    out.push(v);
    Ok(())
}

/// Whether a plain `git push` (no force, no delete, no mirror) is a routine change. The owner's approved permissions
/// page (#rule-on-the-card): "even if `git push …` is allowed, `git push --force` still stops and asks", so a plain
/// push is a change a saved rule may cover; force, delete and mirror, in any spelling, stay dangerous.
const PLAIN_PUSH_IS_ROUTINE: bool = true;

/// A git subcommand that changes something, and every option it takes (long ones by any unique abbreviation, as git
/// takes them).
fn git_change_spec(sub: &str) -> Option<Spec> {
    Some(match sub {
        "add" => Spec {
            short: "AvnfuNp",
            long: &["all", "update", "verbose", "dry-run", "force", "intent-to-add", "patch", "no-all", "ignore-removal", "ignore-errors", "renormalize", "sparse"],
            long_val: &["chmod", "pathspec-from-file"],
            pat: &["--chmod"],
            paths: &["--pathspec-from-file"],
            ..SPEC
        },
        "commit" => Spec {
            short: "aqvsn",
            val: "mFC",
            opt: "u",
            long: &[
                "all", "quiet", "verbose", "signoff", "no-verify", "verify", "amend", "no-edit", "allow-empty", "allow-empty-message", "dry-run", "short", "porcelain",
                "only", "include", "reset-author", "no-signoff", "no-gpg-sign", "no-status", "status", "patch",
            ],
            long_val: &["message", "file", "reuse-message", "author", "date", "fixup", "squash", "cleanup", "trailer", "pathspec-from-file"],
            long_opt: &["untracked-files"],
            pat: &["-m", "--message", "-C", "--reuse-message", "--author", "--date", "--fixup", "--squash", "--cleanup", "--trailer"],
            paths: &["-F", "--file", "--pathspec-from-file"],
            ..SPEC
        },
        "push" => Spec {
            short: "fnuvqd",
            long: &[
                "force", "force-if-includes", "delete", "mirror", "all", "tags", "follow-tags", "dry-run", "set-upstream", "verbose", "quiet", "prune", "no-verify",
                "verify", "atomic", "porcelain", "no-force-with-lease",
            ],
            // Not -o/--push-option (the remote's hooks act on it), --receive-pack/--exec (run a program on the remote).
            long_val: &["repo"],
            long_opt: &["force-with-lease"],
            ..SPEC
        },
        "reset" => Spec { short: "qpN", long: &["soft", "mixed", "hard", "merge", "keep", "quiet", "patch", "no-refresh", "intent-to-add"], long_val: &["pathspec-from-file"], paths: &["--pathspec-from-file"], ..SPEC },
        "checkout" => Spec {
            short: "qfmpl",
            val: "bB",
            long: &["quiet", "force", "merge", "detach", "track", "no-track", "ours", "theirs", "patch", "guess", "no-guess", "ignore-other-worktrees", "overwrite-ignore", "progress"],
            long_val: &["orphan", "conflict"],
            pat: &["-b", "-B", "--orphan", "--conflict"],
            ..SPEC
        },
        "switch" => Spec {
            short: "dfmq",
            val: "cC",
            long: &["detach", "discard-changes", "force", "merge", "track", "no-track", "guess", "no-guess", "quiet", "progress"],
            long_val: &["create", "force-create", "orphan", "conflict"],
            pat: &["-c", "-C", "--create", "--force-create", "--orphan", "--conflict"],
            ..SPEC
        },
        "restore" => Spec {
            short: "SWpqm",
            val: "s",
            long: &["staged", "worktree", "patch", "quiet", "ours", "theirs", "merge", "ignore-unmerged", "overlay", "no-overlay", "progress"],
            long_val: &["source", "conflict", "pathspec-from-file"],
            pat: &["-s", "--source", "--conflict"],
            paths: &["--pathspec-from-file"],
            ..SPEC
        },
        "rm" => Spec { short: "rfnq", long: &["cached", "force", "dry-run", "quiet", "ignore-unmatch", "sparse"], ..SPEC },
        "mv" => Spec { short: "fknv", long: &["force", "dry-run", "verbose"], ..SPEC },
        "clean" => Spec { short: "fndxXqi", val: "e", long: &["force", "dry-run", "quiet", "interactive"], long_val: &["exclude"], pat: &["-e", "--exclude"], ..SPEC },
        "branch" => Spec {
            short: "dDfmMcCrlavq",
            val: "u",
            long: &["delete", "force", "move", "copy", "list", "all", "remotes", "verbose", "quiet", "show-current", "no-track", "unset-upstream", "edit-description"],
            long_val: &["set-upstream-to", "sort", "format", "points-at"],
            long_opt: &["track", "merged", "no-merged", "contains", "no-contains", "color", "column"],
            pat: &["-u", "--set-upstream-to", "--sort", "--format", "--points-at"],
            ..SPEC
        },
        "merge" => Spec {
            short: "qv",
            val: "msX",
            long: &[
                "no-ff", "ff", "ff-only", "squash", "no-squash", "commit", "no-commit", "abort", "continue", "quit", "no-edit", "stat", "no-stat", "no-verify", "verify",
                "allow-unrelated-histories", "autostash", "no-autostash", "signoff", "quiet", "verbose",
            ],
            long_val: &["message", "strategy", "strategy-option", "into-name"],
            long_opt: &["log"],
            pat: &["-m", "--message", "-s", "--strategy", "-X", "--strategy-option", "--into-name"],
            ..SPEC
        },
        "rebase" => Spec {
            short: "iqv",
            long: &[
                "interactive", "continue", "abort", "skip", "quit", "autosquash", "no-autosquash", "autostash", "no-autostash", "root", "keep-empty", "update-refs",
                "no-verify", "verify", "quiet", "verbose", "stat", "no-stat", "edit-todo",
            ],
            long_val: &["onto", "strategy", "strategy-option"],
            pat: &["--strategy", "--strategy-option"],
            ..SPEC
        },
        "stash" => Spec {
            short: "upkqaS",
            val: "m",
            long: &["include-untracked", "keep-index", "no-keep-index", "patch", "quiet", "all", "staged", "index"],
            long_val: &["message", "pathspec-from-file"],
            pat: &["-m", "--message"],
            paths: &["--pathspec-from-file"],
            ..SPEC
        },
        "tag" => Spec { short: "asfldnv", val: "mF", long: &["annotate", "sign", "force", "delete", "list", "verify"], long_val: &["message", "file"], pat: &["-m", "--message"], paths: &["-F", "--file"], ..SPEC },
        "fetch" => Spec {
            short: "qvptaf",
            long: &["all", "prune", "prune-tags", "tags", "no-tags", "quiet", "verbose", "force", "dry-run", "unshallow", "append", "multiple", "progress", "no-recurse-submodules"],
            long_val: &["depth", "deepen", "shallow-since", "jobs"],
            long_opt: &["recurse-submodules"],
            pat: &["--depth", "--deepen", "--shallow-since", "--jobs"],
            ..SPEC
        },
        "pull" => Spec {
            short: "qv",
            long: &[
                "no-rebase", "ff", "no-ff", "ff-only", "squash", "no-commit", "commit", "all", "tags", "prune", "quiet", "verbose", "autostash", "no-autostash", "no-edit",
                "verify", "no-verify", "stat", "no-stat",
            ],
            long_val: &["depth", "strategy", "strategy-option"],
            long_opt: &["rebase"],
            pat: &["--depth", "--strategy", "--strategy-option"],
            ..SPEC
        },
        "init" => Spec { short: "q", val: "b", long: &["quiet", "bare"], long_val: &["initial-branch", "object-format"], pat: &["-b", "--initial-branch", "--object-format"], ..SPEC },
        "clone" => Spec {
            short: "qn",
            val: "boj",
            long: &["quiet", "no-checkout", "bare", "mirror", "recursive", "shallow-submodules", "single-branch", "no-tags"],
            long_val: &["depth", "branch", "origin", "filter", "jobs"],
            long_opt: &["recurse-submodules"],
            pat: &["-b", "--branch", "-o", "--origin", "--depth", "--filter", "-j", "--jobs"],
            ..SPEC
        },
        "worktree" => Spec { short: "fd", val: "bB", long: &["force", "detach", "checkout", "no-checkout", "lock", "track", "no-track", "guess-remote", "porcelain"], long_val: &["reason"], pat: &["-b", "-B", "--reason"], ..SPEC },
        "cherry-pick" | "revert" => Spec {
            short: "nxs",
            val: "mX",
            long: &["no-commit", "continue", "abort", "skip", "quit", "signoff", "ff", "allow-empty", "allow-empty-message", "keep-redundant-commits", "no-edit"],
            long_val: &["mainline", "strategy", "strategy-option", "cleanup"],
            pat: &["-m", "--mainline", "-X", "--strategy", "--strategy-option", "--cleanup"],
            ..SPEC
        },
        "gc" => Spec { short: "q", long: &["aggressive", "auto", "quiet", "no-prune"], long_opt: &["prune"], ..SPEC },
        _ => return None,
    })
}

/// Extended git read-only subcommand specs for `harness-phase1-permissions` (including `git -C <outside>`):
/// covers `grep`, `ls-tree`, `cat-file`, `merge-base`, `describe`, `shortlog` in addition to [`git_read_spec`].
/// Explicitly excludes `--no-index`, `-O`/`--open-files-in-pager`, `--output`, `--textconv`, `--filters`.
fn git_read_spec_phase1(sub: &str) -> Option<Spec> {
    if let Some(s) = git_read_spec(sub) {
        return Some(s);
    }
    Some(match sub {
        "grep" => Spec {
            short: "iIwvFxEcclLnnhHoqza",
            val: "mABCef",
            long: &[
                "ignore-case", "word-regexp", "invert-match", "fixed-strings", "extended-regexp", "basic-regexp",
                "perl-regexp", "count", "files-with-matches", "name-only", "files-without-match", "line-number",
                "column", "full-name", "cached", "untracked", "quiet", "heading", "break", "show-function",
                "function-context", "and", "or", "not", "all-match", "color", "no-color", "recurse-submodules",
            ],
            long_val: &["max-count", "after-context", "before-context", "context", "max-depth", "threads", "color"],
            pat: &[
                "-e", "--regexp", "-m", "--max-count", "-A", "-B", "-C", "--after-context", "--before-context",
                "--context", "--max-depth", "--threads", "--color",
            ],
            paths: &["-f"],
            ops: Ops::PatternThenPaths,
            digits: true,
            ..SPEC
        },
        "ls-tree" => Spec {
            short: "drtlz",
            long: &["name-only", "name-status", "full-name", "full-tree", "long", "object-only", "abbrev"],
            long_val: &["abbrev", "format"],
            pat: &["--abbrev", "--format"],
            ..SPEC
        },
        "cat-file" => Spec {
            short: "tsep",
            long: &["batch", "batch-check", "allow-unknown-type", "buffer", "unordered", "follow-symlinks", "batch-all-objects"],
            long_opt: &["batch", "batch-check"],
            ops: Ops::None,
            ..SPEC
        },
        "merge-base" => Spec {
            short: "a",
            long: &["is-ancestor", "all", "octopus", "independent", "fork-point"],
            ops: Ops::None,
            ..SPEC
        },
        "describe" => Spec {
            long: &["all", "tags", "contains", "exact-match", "always", "long", "first-parent", "dirty", "broken"],
            long_val: &["abbrev", "candidates", "match", "exclude"],
            long_opt: &["abbrev", "dirty", "broken"],
            pat: &["--abbrev", "--candidates", "--match", "--exclude", "--dirty", "--broken"],
            ops: Ops::None,
            ..SPEC
        },
        "shortlog" => Spec {
            short: "nsecw",
            val: "n",
            long: &["numbered", "summary", "email", "committer", "all", "no-merges", "merges", "reverse"],
            long_val: &["group", "format", "since", "until", "after", "before", "max-count"],
            pat: &["--group", "--format", "--since", "--until", "--after", "--before", "--max-count", "-n"],
            digits: true,
            ..SPEC
        },
        _ => return None,
    })
}

/// Pure read-only git subcommand check for `git -C <outside>` under `harness-phase1-permissions`.
/// Returns `Ok(Some(Risk::Changes))` (with `Cover::ReadIn([cwd])`) for verified read-only subcommands on non-secret
/// targets, `Ok(Some(Risk::Dangerous))` if any target path is secret, or `Ok(None)` if not a read-only subcommand
/// (caller keeps mutating `git -C <outside>` strictly `Risk::Dangerous`).
fn git_read_phase1(text: &str, s: &str, rest: &[Word], cwd: &Path, ctx: &Ctx) -> Result<Option<Verdict>, Unclear> {
    if let Some(sec) = secret_with(cwd, ctx.places, true).or_else(|| phase1_extra_secret(cwd)) {
        return Ok(Some(danger(text, format!("git in {sec}, outside your projects"))));
    }
    let plain: Vec<&Word> = rest.iter().filter(|a| !a.text.starts_with('-')).collect();
    let first_plain = plain.first().map(|a| a.text.as_str());
    let simple_read = match s {
        "branch" => {
            let spec = Spec {
                short: "arvql",
                long: &["all", "remotes", "verbose", "quiet", "list", "show-current", "merged", "no-merged", "contains", "no-contains", "color", "no-color"],
                long_val: &["sort", "format", "points-at", "merged", "no-merged", "contains", "no-contains", "color"],
                long_opt: &["merged", "no-merged", "contains", "no-contains", "color", "column"],
                pat: &["--sort", "--format", "--points-at", "--merged", "--no-merged", "--contains", "--no-contains", "--color", "--column"],
                ops: Ops::None,
                ..SPEC
            };
            parse(rest, &spec).ok().is_some_and(|parsed| {
                let has_list = parsed.iter().any(|a| matches!(a, Arg::Opt(n, _) if n == "-l" || n == "--list"));
                let has_operand = parsed.iter().any(|a| matches!(a, Arg::Operand(_)));
                !has_operand || has_list
            })
        }
        "tag" => {
            let spec = Spec {
                short: "ln",
                long: &["list", "merged", "no-merged", "contains", "no-contains", "color", "no-color"],
                long_val: &["sort", "format", "points-at", "merged", "no-merged", "contains", "no-contains", "color"],
                long_opt: &["merged", "no-merged", "contains", "no-contains", "color", "column"],
                pat: &["--sort", "--format", "--points-at", "--merged", "--no-merged", "--contains", "--no-contains", "--color", "--column"],
                ops: Ops::None,
                ..SPEC
            };
            parse(rest, &spec).ok().is_some_and(|parsed| {
                let has_list = parsed.iter().any(|a| matches!(a, Arg::Opt(n, _) if n == "-l" || n == "--list"));
                let has_operand = parsed.iter().any(|a| matches!(a, Arg::Operand(_)));
                !has_operand || has_list
            })
        }
        "remote" => {
            rest.is_empty()
                || rest.iter().all(|a| matches!(a.text.as_str(), "-v" | "--verbose"))
                || (first_plain == Some("show") && rest.iter().all(|a| !a.text.starts_with('-') || a.text == "-n"))
                || (first_plain == Some("get-url") && rest.iter().all(|a| !a.text.starts_with('-') || matches!(a.text.as_str(), "--push" | "--all")))
        }
        "worktree" => {
            first_plain == Some("list")
                && plain.len() == 1
                && rest.iter().all(|a| !a.text.starts_with('-') || matches!(a.text.as_str(), "--porcelain" | "-v" | "--verbose" | "-z"))
        }
        "stash" => first_plain == Some("list") && plain.len() == 1 && rest.len() == 1,
        _ => false,
    };
    if simple_read {
        return Ok(Some(if ctx.places.inside(cwd) {
            verdict(text, Risk::Changes, "git in another folder", Cover::Never)
        } else {
            read_outside_with(text, vec![cwd.to_path_buf()], ctx.places, true)
        }));
    }
    let Some(spec) = git_read_spec_phase1(s) else { return Ok(None) };
    let Ok(parsed) = parse(rest, &spec) else { return Ok(None) };
    let mut pattern_given = false;
    let mut operands: Vec<&Word> = Vec::new();
    let mut opt_paths: Vec<Word> = Vec::new();
    for a in &parsed {
        match a {
            Arg::Opt(n, v) => {
                if matches!(n.as_str(), "-e" | "--regexp" | "-f") && spec.ops == Ops::PatternThenPaths {
                    pattern_given = true;
                }
                if let Some(val) = v {
                    if spec.paths.contains(&n.as_str()) || (!spec.pat.contains(&n.as_str()) && looks_like_path(val)) {
                        opt_paths.push(val.clone());
                    }
                }
            }
            Arg::Operand(w) => operands.push(*w),
        }
    }
    let path_operands: Vec<&Word> = match spec.ops {
        Ops::None => Vec::new(),
        Ops::Paths => operands,
        Ops::PatternThenPaths => operands.into_iter().skip(if pattern_given { 0 } else { 1 }).collect(),
    };
    let mut all = vec![cwd.to_path_buf()];
    for w in path_operands.into_iter().chain(opt_paths.iter()) {
        if w.glob && !w.quoted {
            return Ok(None);
        }
        if looks_like_path(w) {
            all.extend(paths_of(w, cwd, ctx.places)?);
        }
    }
    if let Some(sec) = all.iter().find_map(|p| secret_with(p, ctx.places, true).or_else(|| phase1_extra_secret(p))) {
        return Ok(Some(danger(text, format!("reads {sec} outside your projects"))));
    }
    if ctx.places.inside(cwd) {
        Ok(Some(reads_with(text, all, ctx.places, true)))
    } else {
        Ok(Some(read_outside_with(text, vec![cwd.to_path_buf()], ctx.places, true)))
    }
}

/// A git read with its own options: a safe read. `None`: not one.
fn git_read(text: &str, s: &str, rest: &[Word], cwd: &Path, ctx: &Ctx) -> Result<Option<Verdict>, Unclear> {
    let plain: Vec<&Word> = rest.iter().filter(|a| !a.text.starts_with('-')).collect();
    let first_plain = plain.first().map(|a| a.text.as_str());
    let listing = |extra: &[&str]| plain.is_empty() && rest.iter().all(|a| !a.text.starts_with('-') || extra.contains(&a.text.as_str()) || a.text.starts_with("--format=") || a.text.starts_with("--sort=") || a.text.starts_with("--color"));
    let simple_read = match s {
        "branch" => listing(&["-a", "-r", "-v", "-vv", "--list", "-l", "--all", "--remotes", "--show-current", "--verbose"]),
        "tag" => listing(&["-l", "--list", "-n"]),
        "remote" => rest.iter().all(|a| a.text == "-v" || a.text == "--verbose") || (first_plain == Some("get-url") && rest.len() == 2),
        "stash" => first_plain == Some("list") && rest.len() == 1,
        "worktree" => first_plain == Some("list") && rest.iter().all(|a| a.text == "list" || a.text == "--porcelain"),
        "config" => rest.iter().all(|a| matches!(a.text.as_str(), "--get" | "--list" | "-l" | "--get-all" | "--show-origin")),
        _ => false,
    };
    if simple_read {
        return Ok(Some(verdict(text, Risk::SafeRead, "", Cover::SafeReads)));
    }
    let Some(spec) = git_read_spec(s) else { return Ok(None) };
    let Ok(parsed) = parse(rest, &spec) else { return Ok(None) };
    let mut all = Vec::new();
    for a in &parsed {
        let w = match a {
            Arg::Operand(w) => *w,
            Arg::Opt(n, Some(v)) if !spec.pat.contains(&n.as_str()) && looks_like_path(v) => v,
            _ => continue,
        };
        if w.glob && !w.quoted {
            return Ok(None);
        }
        if looks_like_path(w) {
            all.extend(paths_of(w, cwd, ctx.places)?);
        }
    }
    Ok(Some(reads_with(text, all, ctx.places, ctx.phase1)))
}

fn git(text: &str, args: &[Word], ctx: &mut Ctx, out: &mut Vec<Verdict>) -> Result<(), Unclear> {
    let mut i = 0;
    let mut cwd = ctx.cwd.clone();
    while i < args.len() && args[i].text.starts_with('-') {
        match args[i].text.as_str() {
            "-C" => {
                let d = args.get(i + 1).ok_or("git -C with no folder")?;
                cwd = path_of(d, &cwd, &ctx.places.home).ok_or("git -C to a folder known only when it runs")?;
                i += 1;
            }
            t if ctx.phase1 && t.starts_with("-C") && t.len() > 2 => {
                let rest = &t[2..];
                let d = Word { text: rest.to_owned(), tilde: rest.starts_with('~'), glob: args[i].glob && is_glob(rest), ..args[i].clone() };
                cwd = path_of(&d, &cwd, &ctx.places.home).ok_or("git -C to a folder known only when it runs")?;
            }
            "--no-pager" | "-P" | "--no-optional-locks" => {}
            other => return Err(format!("git {other} before the subcommand")),
        }
        i += 1;
    }
    if !ctx.places.inside(&cwd) {
        if ctx.phase1 {
            if let Some(sub) = args.get(i) {
                if !sub.text.is_empty() && sub.text.chars().all(|c| c.is_ascii_lowercase() || c == '-') {
                    if let Some(v) = git_read_phase1(text, &sub.text, &args[i + 1..], &cwd, ctx)? {
                        out.push(v);
                        return Ok(());
                    }
                }
            }
        }
        out.push(danger(text, format!("git in {}, outside your projects", cwd.display())));
        return Ok(());
    }
    let Some(sub) = args.get(i) else {
        out.push(verdict(text, Risk::SafeRead, "", Cover::SafeReads));
        return Ok(());
    };
    if !sub.text.chars().all(|c| c.is_ascii_lowercase() || c == '-') || sub.text.is_empty() {
        return Err(format!("git {}", shown(&sub.text)));
    }
    let s = sub.text.as_str();
    let rest = &args[i + 1..];
    // What git brings in can be anything a later part then runs.
    if matches!(s, "clone" | "pull" | "fetch" | "submodule") || (s == "remote" && rest.iter().any(|a| a.text == "update")) {
        ctx.taint("fetches with git");
    }
    let same_place = !ctx.moved && cwd == ctx.cwd;
    // Reads, with only their own options (in another folder a git can run that folder's hooks and config).
    if same_place {
        if let Some(v) = git_read(text, s, rest, &cwd, ctx)? {
            out.push(v);
            return Ok(());
        }
    }
    let plain: Vec<&Word> = rest.iter().filter(|a| !a.text.starts_with('-')).collect();
    let first_plain = plain.first().map(|a| a.text.as_str());
    let whole = match s {
        "read-tree" | "checkout-index" => Some("overwrites your files from git's store"),
        "filter-branch" | "filter-repo" => Some("rewrites history"),
        "update-ref" => Some("changes a ref directly"),
        "reflog" if first_plain.is_some_and(|w| w == "expire" || w == "delete") => Some("deletes history"),
        "config" => Some("changes git's config"),
        "stash" if first_plain == Some("drop") || first_plain == Some("clear") => Some("deletes a stash"),
        "worktree" if first_plain == Some("remove") || first_plain == Some("prune") => Some("deletes a worktree"),
        _ => None,
    };
    if let Some(why) = whole {
        out.push(danger(text, why));
        return Ok(());
    }
    let spec = git_change_spec(s).ok_or(format!("git {s}"))?;
    let parsed = parse(rest, &spec).map_err(|o| format!("git {s} {o}"))?;
    let has = |names: &[&str]| parsed.iter().any(|a| matches!(a, Arg::Opt(n, _) if names.contains(&n.as_str())));
    let operands: Vec<&Word> = parsed.iter().filter_map(|a| if let Arg::Operand(w) = a { Some(*w) } else { None }).collect();
    let after_dashes = rest.iter().position(|a| a.text == "--").is_some_and(|k| k + 1 < rest.len());
    let exists = |w: &Word| path_of(w, &cwd, &ctx.places.home).is_some_and(|p| p.exists() && p != cwd) || w.text == "." || w.glob;
    // A remote helper address (`ext::…` and the like) runs a program here.
    if s == "push" && (operands.iter().any(|a| a.text.contains("::")) || parsed.iter().any(|a| matches!(a, Arg::Opt(n, Some(v)) if n == "--repo" && v.text.contains("::")))) {
        return Err("git push to a remote helper address".into());
    }
    let dangerous: Option<&str> = match s {
        "push" if has(&["--force", "-f", "--force-with-lease", "--force-if-includes"]) || operands.iter().any(|a| a.text.starts_with('+')) => Some("force push"),
        "push" if has(&["--delete", "-d", "--prune"]) || operands.iter().any(|a| a.text.starts_with(':') && a.text.len() > 1) => Some("deletes on the remote"),
        "push" if has(&["--mirror"]) => Some("mirrors every ref to the remote"),
        "push" if !PLAIN_PUSH_IS_ROUTINE => Some("sends your commits to another machine"),
        "commit" | "merge" | "rebase" | "pull" | "push" if has(&["--no-verify"]) || (s == "commit" && has(&["-n"])) => Some("skips the hooks' checks"),
        "reset" if has(&["--hard", "--merge", "--keep"]) => Some("git reset --hard throws away changes"),
        "clean" if has(&["-f", "--force"]) => Some("git clean -f deletes files"),
        "checkout"
            if has(&["-f", "--force", "-B", "--ours", "--theirs", "--merge", "-m", "-p", "--patch", "--pathspec-from-file"])
                || after_dashes
                || operands.len() > 1
                || operands.iter().any(|a| exists(a) || a.text.starts_with(['.', ':']) || a.text.contains(['*', '?', '[', '\\'])) =>
        {
            Some("throws away changes")
        }
        "switch" if has(&["-f", "--force", "--discard-changes", "-C", "--force-create"]) => Some("throws away changes"),
        "restore" if !has(&["--staged", "-S"]) || has(&["--worktree", "-W"]) => Some("throws away changes"),
        "rm" if !has(&["--cached", "-n", "--dry-run"]) => Some("git rm deletes files"),
        "branch" if has(&["-D", "-M", "-C"]) || (has(&["-d", "--delete", "-m", "--move", "-c", "--copy"]) && has(&["-f", "--force"])) || (has(&["-f", "--force"]) && !operands.is_empty()) => Some("deletes or overwrites a branch"),
        "tag" if has(&["-d", "--delete", "-f", "--force"]) => Some("deletes or moves a tag"),
        "worktree" if has(&["-B", "-f", "--force"]) => Some("overwrites a branch or a folder"),
        "gc" if has(&["--prune"]) => Some("deletes unreachable history"),
        "stash" if first_plain.is_some_and(|w| w == "pop" || w == "apply") && has(&["--index"]) => None,
        _ => None,
    };
    if let Some(why) = dangerous {
        out.push(danger(text, why));
        return Ok(());
    }
    if s == "push" {
        // Reached only when a plain push is routine.
        out.push(verdict(text, Risk::Changes, "sends your commits", Cover::Rule { norm: vec!["git".into(), "push".into()] }));
        return Ok(());
    }
    if s == "merge" || s == "pull" || s == "rebase" {
        let strategy = parsed.iter().find_map(|a| match a {
            Arg::Opt(n, Some(v)) if n == "-s" || n == "--strategy" => Some(v.text.clone()),
            _ => None,
        });
        if let Some(st) = strategy.filter(|st| !matches!(st.as_str(), "ort" | "recursive" | "resolve" | "octopus" | "ours" | "subtree")) {
            return Err(format!("git {s} -s {st} runs a program of that name"));
        }
    }
    let mut ctx2 = ctx.clone();
    ctx2.cwd = cwd.clone();
    let wildcard = rest.iter().any(|a| a.glob && !a.quoted);
    let why = if wildcard {
        "a wildcard could turn into options"
    } else if !same_place {
        // A git in another folder can run that folder's hooks.
        "git in another folder"
    } else {
        ""
    };
    let cover = if why.is_empty() { Cover::Rule { norm: vec!["git".to_owned(), s.to_owned()] } } else { Cover::Never };
    let v = verdict(text, Risk::Changes, why, cover);
    out.push(paths_checked(v, rest, &ctx2)?);
    Ok(())
}

// ---- What Always allow saves ----

/// The chips for one part: the default first among those offered.
fn chips(v: &Verdict, home: &Path) -> Vec<RuleChip> {
    if v.risk.always_asks() {
        return Vec::new();
    }
    match &v.cover {
        Cover::SafeReads => vec![RuleChip { label: "safe reads".into(), scope: Scope::SafeReads, disabled: false }],
        Cover::Rule { norm } => {
            let prog = norm.first().cloned().unwrap_or_default();
            let exact = Scope::Exact { command: exact_words(&v.text) };
            // Never a rule on a bare program, shell, interpreter, awk, or runner (`cargo …`, `npx …`, `nodejs …`): exact only.
            if norm.len() == 1 && (no_widen_prog(&prog) || SUBCOMMANDS.contains(&prog.as_str()) || TOOLS.contains(&prog.as_str())) {
                return vec![RuleChip { label: "this exact command".into(), scope: exact, disabled: false }];
            }
            let mut out = vec![RuleChip { label: format!("{} …", norm.join(" ")), scope: Scope::Prefix { words: norm.clone() }, disabled: false }];
            if norm.len() > 1 {
                out.push(RuleChip { label: format!("{prog} …"), scope: Scope::Prefix { words: vec![prog.clone()] }, disabled: no_widen_prog(&prog) || SUBCOMMANDS.contains(&prog.as_str()) });
            }
            out.push(RuleChip { label: "this exact command".into(), scope: exact, disabled: false });
            out
        }
        Cover::ReadIn(paths) => {
            let Some(mut dir) = common_folder(paths) else { return Vec::new() };
            let mut out = Vec::new();
            loop {
                // Never your home folder or above it, nor a dot-folder like `~/.local` / `~/.local/share` / `~/.config`.
                if dir.parent().is_none() || home.starts_with(&dir) {
                    break;
                }
                if dir
                    .strip_prefix(home)
                    .ok()
                    .and_then(|r| r.components().next())
                    .is_some_and(|c| c.as_os_str().to_string_lossy().starts_with('.'))
                    && !is_pioneer_home_path(&dir, home)
                {
                    break;
                }
                let shown = dir.display().to_string();
                out.push(RuleChip { label: shown.clone(), scope: Scope::ReadFolder { folder: shown }, disabled: false });
                match dir.parent() {
                    Some(p) => dir = p.to_path_buf(),
                    None => break,
                }
            }
            out
        }
        Cover::Edits => vec![RuleChip { label: "edits in projects".into(), scope: Scope::Edits, disabled: false }],
        Cover::Mcp { server, tool } => vec![
            RuleChip { label: format!("{server} / {tool}"), scope: Scope::McpTool { server: server.clone(), tool: tool.clone() }, disabled: false },
            RuleChip { label: format!("all tools on {server}"), scope: Scope::McpServer { server: server.clone() }, disabled: false },
        ],
        Cover::Never => Vec::new(),
    }
}

/// The folder all of `paths` are in (a file's folder, a folder itself).
fn common_folder(paths: &[PathBuf]) -> Option<PathBuf> {
    let folder = |p: &PathBuf| if p.is_dir() { p.clone() } else { p.parent().map(Path::to_path_buf).unwrap_or_else(|| p.clone()) };
    let mut it = paths.iter().map(folder);
    let mut common = it.next()?;
    for p in it {
        while !p.starts_with(&common) {
            common = common.parent()?.to_path_buf();
        }
    }
    Some(common)
}

/// A part's words as they run, for an exact rule.
pub fn exact_words(text: &str) -> String {
    match split(text) {
        Ok(pieces) if pieces.len() == 1 => pieces[0].words.iter().map(|w| w.text.clone()).collect::<Vec<_>>().join(" "),
        _ => text.split_whitespace().collect::<Vec<_>>().join(" "),
    }
}

// ---- Covered by Pioneer's rules ----

/// The rule that covers this part for `agent`, in the table's words. A prefix rule covers a part whose program and
/// subcommand (as judged: every other word a known option or a checked path, or it would not be a plain change) are
/// exactly its words (a make rule its exact targets); an exact rule only the same words.
pub fn covered_by(v: &Verdict, p: &Permissions, agent: &AgentId) -> Option<String> {
    covered_by_with(v, p, agent, false)
}

/// [`covered_by`] with `phase1` (`harness-phase1-permissions`): matches legacy `Scope::Command` at read time
/// (rollback-safe, never rewriting `permissions.json`), plus `Scope::Edits` and `Scope::McpTool` / `Scope::McpServer`.
pub fn covered_by_with(v: &Verdict, p: &Permissions, agent: &AgentId, phase1: bool) -> Option<String> {
    if v.risk.always_asks() {
        return None;
    }
    let rows = || p.rows.iter().filter(|r| r.covers(agent));
    let hit = match &v.cover {
        Cover::SafeReads => rows().find(|r| r.scope == Scope::SafeReads),
        Cover::Rule { norm } => {
            let exact = exact_words(&v.text);
            rows().find(|r| match &r.scope {
                Scope::Prefix { words } => !words.is_empty() && norm == words,
                Scope::Exact { command } => *command == exact,
                Scope::Command { command } if phase1 => exact_words(command) == exact || command.trim() == v.text.trim(),
                _ => false,
            })
        }
        Cover::ReadIn(paths) => rows().find(|r| match &r.scope {
            Scope::ReadFolder { folder } => paths.iter().all(|x| x.starts_with(folder)),
            _ => false,
        }),
        Cover::Edits => rows().find(|r| r.scope == Scope::Edits),
        Cover::Mcp { server, tool } => rows().find(|r| match &r.scope {
            Scope::McpTool { server: s, tool: t } => s == server && t == tool,
            Scope::McpServer { server: s } => s == server,
            _ => false,
        }),
        Cover::Never => None,
    };
    hit.map(|r| wire::perms::rule_words(&r.scope))
}

/// The card's view of a judged command.
pub fn card(j: &Judged, p: &Permissions, agent: &AgentId) -> RiskCard {
    card_with(j, p, agent, false)
}

pub fn card_with(j: &Judged, p: &Permissions, agent: &AgentId, phase1: bool) -> RiskCard {
    let pieces = j
        .parts
        .iter()
        .map(|v| {
            // A command that can't be read clearly asks as a whole: no part of it counts as allowed.
            let allowed_by = if j.unclear.is_some() { None } else { covered_by_with(v, p, agent, phase1) };
            let chips = if allowed_by.is_some() || j.unclear.is_some() { Vec::new() } else { v.chips.clone() };
            RiskPiece { text: v.text.clone(), risk: v.risk, reason: v.reason.clone(), allowed_by, chips, chosen: 0, is_read_only: v.risk == Risk::SafeRead }
        })
        .collect();
    RiskCard { risk: j.risk(), reason: j.reason(), badge: None, pieces }
}

// ---- A permission request, judged ----

/// What a request asks to run or read, for judging by risk.
#[derive(Debug, Clone, PartialEq)]
pub enum Subject {
    /// A shell command (from the request's own input: what runs).
    Command(String),
    /// The agent's own file read or search tool, at these paths.
    Read(Vec<PathBuf>),
    /// Project file edits (`harness-phase1-permissions`), at these paths.
    Edit(Vec<PathBuf>),
    /// An MCP tool call (`harness-phase1-permissions`), offering tool- and server-level chips.
    Mcp { server: String, tool: String },
}

fn key_of(k: &str) -> String {
    k.chars().filter(|c| *c != '_' && *c != '-').collect::<String>().to_lowercase()
}

/// Keys that carry the command.
const COMMAND_KEYS: &[&str] = &["commandline", "command", "cmd", "args", "argv", "script", "code", "shellcommand", "bashcommand", "input"];
/// Keys that say where the command starts.
const START_KEYS: &[&str] = &["cwd", "workdir", "workingdirectory"];
/// Keys that change nothing about what runs or where. Any other key can't be read clearly.
const PLAIN_KEYS: &[&str] = &["description", "timeout", "timeoutms", "waitmsbeforeasync", "toolsummary", "runinbackground", "title"];
/// Additional benign harness wrapper metadata keys accepted under `harness-phase1-permissions`.
const PHASE1_PLAIN_KEYS: &[&str] = &["bypasssandbox", "isdaemon", "notificationtimeoutseconds", "safetoautorun"];
/// Case-insensitive key fragments that could alter command execution semantics.
/// Even under a live OS sandbox with `security-postures-preview` enabled, unknown command input
/// keys matching any of these fragments ALWAYS fail closed.
const EXEC_ALTERING_KEY_FRAGMENTS: &[&str] = &[
    "env",
    "environment",
    "shell",
    "interpreter",
    "stdin",
    "user",
    "priv",
    "host",
    "container",
    "sudo",
    "elevat",
    "remote",
];

/// A command value as the shell would run it: a string, or an argument list quoted word by word.
fn command_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(c) if !c.trim().is_empty() => Some(c.trim().to_owned()),
        serde_json::Value::Array(words) if !words.is_empty() && words.iter().all(|w| w.is_string()) => Some(words.iter().filter_map(|w| w.as_str()).map(quoted).collect::<Vec<_>>().join(" ")),
        _ => None,
    }
}

/// What the standard request says it runs or reads: `None` when it is neither a command nor a read (an MCP tool, an
/// edit: judged as before); `Some(Err)` a command that can't be read clearly (it always asks): its command in no
/// readable form, in more than one key that disagree, or a start folder under a key the reader doesn't know.
/// `exact`: the command a Pioneer rule would have matched exactly, when there is one.
pub fn subject(request: &agent_client_protocol_schema::v1::RequestPermissionRequest, exact: Option<&Scope>) -> Option<Result<Subject, String>> {
    subject_with(request, exact, false)
}

pub fn subject_with(request: &agent_client_protocol_schema::v1::RequestPermissionRequest, exact: Option<&Scope>, phase1: bool) -> Option<Result<Subject, String>> {
    subject_with_posture(request, exact, phase1, false).map(|r| r.map(|(s, _)| s))
}

/// Extract the permission request's [`Subject`] together with any unknown scalar metadata key names
/// allowed under a live OS sandbox (`allow_unknown_scalar_keys == true`).
///
/// Even when `allow_unknown_scalar_keys` is true, fails closed on:
/// - unreadable or conflicting command keys,
/// - unknown or conflicting folder-bearing keys,
/// - unknown keys matching execution-altering fragments (`env`, `shell`, `stdin`, `sudo`, etc.),
/// - any unknown non-scalar (`Object` or `Array`) value.
pub fn subject_with_posture(
    request: &agent_client_protocol_schema::v1::RequestPermissionRequest,
    exact: Option<&Scope>,
    phase1: bool,
    allow_unknown_scalar_keys: bool,
) -> Option<Result<(Subject, Vec<String>), String>> {
    use agent_client_protocol_schema::v1::ToolKind;
    let f = &request.tool_call.fields;
    if phase1 {
        if let Some(Scope::McpTool { server, tool }) = exact {
            return Some(Ok((Subject::Mcp { server: server.clone(), tool: tool.clone() }, Vec::new())));
        }
    }
    if matches!(exact, Some(Scope::McpTool { .. } | Scope::McpServer { .. } | Scope::Tool { .. })) {
        return None;
    }
    let obj = f.raw_input.as_ref().and_then(|v| v.as_object());
    let is_command = f.kind == Some(ToolKind::Execute) || matches!(exact, Some(Scope::Command { .. }));
    if is_command {
        // An MCP tool says its server and tool: not a shell command.
        if obj.is_some_and(|o| o.keys().any(|k| matches!(key_of(k).as_str(), "servername" | "server"))) && exact.is_none() {
            return None;
        }
        let found: Vec<(&String, &serde_json::Value)> = obj.map(|o| o.iter().filter(|(k, _)| COMMAND_KEYS.contains(&key_of(k).as_str())).collect()).unwrap_or_default();
        let mut texts: Vec<String> = Vec::new();
        for (_, v) in &found {
            match command_text(v) {
                Some(t) => texts.push(t),
                None => return Some(Err("its command can't be read".into())),
            }
        }
        if let Some(Scope::Command { command }) = exact {
            texts.push(command.clone());
        }
        texts.dedup();
        if texts.len() > 1 && texts.iter().any(|t| t != &texts[0]) {
            return Some(Err("its input names more than one command".into()));
        }
        let mut allowed_unknown_keys: Vec<String> = Vec::new();
        if let Some(o) = obj {
            for (k, v) in o {
                let key = key_of(k);
                let folderish = ["cwd", "dir", "folder", "path", "location", "root", "chdir"].iter().any(|w| key.contains(w));
                if folderish && !START_KEYS.contains(&key.as_str()) {
                    return Some(Err(format!("its input names a folder under {k}")));
                }
                let is_plain = PLAIN_KEYS.contains(&key.as_str()) || (phase1 && PHASE1_PLAIN_KEYS.contains(&key.as_str()));
                if !COMMAND_KEYS.contains(&key.as_str()) && !START_KEYS.contains(&key.as_str()) && !is_plain {
                    if allow_unknown_scalar_keys {
                        let k_lower = k.to_ascii_lowercase();
                        if EXEC_ALTERING_KEY_FRAGMENTS
                            .iter()
                            .any(|frag| key.contains(frag) || k_lower.contains(frag))
                        {
                            return Some(Err(format!("its input carries an execution-sensitive key ({k})")));
                        }
                        match v {
                            serde_json::Value::String(_)
                            | serde_json::Value::Number(_)
                            | serde_json::Value::Bool(_)
                            | serde_json::Value::Null => {
                                allowed_unknown_keys.push(k.clone());
                            }
                            serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
                                return Some(Err(format!("its input carries a structured key ({k})")));
                            }
                        }
                    } else {
                        return Some(Err(format!("its input says more than the command ({k})")));
                    }
                }
            }
            let starts: Vec<&serde_json::Value> = o.iter().filter(|(k, _)| START_KEYS.contains(&key_of(k).as_str())).map(|(_, v)| v).collect();
            if starts.iter().any(|v| *v != starts[0]) {
                return Some(Err("its input names more than one start folder".into()));
            }
        }
        return Some(
            texts
                .into_iter()
                .next()
                .map(|c| (Subject::Command(c), allowed_unknown_keys))
                .ok_or_else(|| "its command can't be read".to_owned()),
        );
    }
    match f.kind {
        Some(ToolKind::Read | ToolKind::Search) => {
            let mut paths: Vec<PathBuf> = f.locations.as_ref().map(|l| l.iter().map(|x| x.path.clone()).collect()).unwrap_or_default();
            if paths.is_empty() {
                for (k, v) in obj.into_iter().flatten() {
                    let key = key_of(k);
                    if !["path", "directory", "dir", "file", "uri", "folder"].iter().any(|w| key.contains(w)) {
                        continue;
                    }
                    let Some(t) = v.as_str().map(str::trim).filter(|t| !t.is_empty()) else { return None };
                    paths.push(PathBuf::from(t.strip_prefix("file://").unwrap_or(t)));
                }
            }
            (!paths.is_empty() && paths.iter().all(|p| p.is_absolute())).then_some(Ok((Subject::Read(paths), Vec::new())))
        }
        Some(ToolKind::Edit | ToolKind::Delete | ToolKind::Move) if phase1 => {
            let mut paths: Vec<PathBuf> = f.locations.as_ref().map(|l| l.iter().map(|x| x.path.clone()).collect()).unwrap_or_default();
            if let Some(raw) = f.raw_input.as_ref() {
                for p in crate::sandbox::extract_path_bearing_values(raw) {
                    if !paths.contains(&p) {
                        paths.push(p);
                    }
                }
            }
            (!paths.is_empty()).then_some(Ok((Subject::Edit(paths), Vec::new())))
        }
        Some(ToolKind::Other) | None if phase1 => {
            let mut paths: Vec<PathBuf> = f.locations.as_ref().map(|l| l.iter().map(|x| x.path.clone()).collect()).unwrap_or_default();
            if let Some(raw) = f.raw_input.as_ref() {
                for p in crate::sandbox::extract_path_bearing_values(raw) {
                    if !paths.contains(&p) {
                        paths.push(p);
                    }
                }
            }
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
            let touches_security_cfg = paths.iter().any(|p| {
                let probe = if p.is_absolute() { p.clone() } else { PathBuf::from("/").join(p) };
                crate::sandbox::is_security_config_path(&crate::sandbox::resolve_path_strict(&probe), &home).is_some()
            });
            touches_security_cfg.then_some(Ok((Subject::Edit(paths), Vec::new())))
        }
        _ => None,
    }
}

/// A word quoted for the shell, as it is.
fn quoted(w: &str) -> String {
    if !w.is_empty() && w.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c)) {
        w.to_owned()
    } else {
        format!("'{}'", w.replace('\'', "'\\''"))
    }
}

/// The agent's own reads at `paths`: safe inside your projects, else allowed folder by folder.
pub fn judge_reads(paths: &[PathBuf], places: &Places) -> Judged {
    judge_reads_with(paths, places, false)
}

/// [`judge_reads`] with `phase1` (`harness-phase1-permissions`): non-sensitive reads outside projects stay
/// `Risk::Changes` (so they pass under Accept all), while `.env` / private keys / secrets halt as `Risk::Dangerous`.
pub fn judge_reads_with(paths: &[PathBuf], places: &Places, phase1: bool) -> Judged {
    let resolved: Vec<PathBuf> = paths.iter().map(|p| resolved(p)).collect();
    let text = paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
    if phase1 {
        if let Some(name) = resolved.iter().find_map(|p| phase1_extra_secret(p)) {
            return Judged { parts: vec![danger(&format!("read {text}"), format!("reads sensitive file {name}"))], unclear: None };
        }
    }
    let outside: Vec<PathBuf> = resolved.into_iter().filter(|p| !places.inside(p)).collect();
    let mut v = if outside.is_empty() {
        verdict(&format!("read {text}"), Risk::SafeRead, "", Cover::SafeReads)
    } else {
        read_outside_with(&format!("read {text}"), outside, places, phase1)
    };
    v.chips = chips(&v, &places.home);
    Judged { parts: vec![v], unclear: None }
}

/// Judge project file edits (`harness-phase1-permissions`): normal project edits are `Risk::Changes` with
/// `Scope::Edits`; edits to protected/sensitive files or any path outside projects (including Pioneer's
/// Gateway-owned mailbox folder — agents use MCP `mail_send`) stay `Risk::Dangerous`.
pub fn judge_edits(paths: &[PathBuf], places: &Places) -> Judged {
    let text = paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", ");
    for p in paths {
        let abs = if p.is_absolute() { p.clone() } else { places.cwd.join(p) };
        let r = resolved(&abs);
        if let Some(why) = sensitive(&r, places).or_else(|| phase1_extra_secret(&r)) {
            return Judged { parts: vec![danger(&format!("edit {text}"), format!("writes to {why}"))], unclear: None };
        }
        if !places.inside(&r) {
            return Judged { parts: vec![danger(&format!("edit {text}"), format!("edits {}, outside your projects", r.display()))], unclear: None };
        }
    }
    let mut v = verdict(&format!("edit {text}"), Risk::Changes, "", Cover::Edits);
    v.chips = chips(&v, &places.home);
    Judged { parts: vec![v], unclear: None }
}

/// Judge an MCP tool call (`harness-phase1-permissions`): offers both tool-level and server-level Always-allow chips.
pub fn judge_mcp(server: &str, tool: &str) -> Judged {
    let mut v = verdict(&format!("{server} / {tool}"), Risk::Changes, "", Cover::Mcp { server: server.to_owned(), tool: tool.to_owned() });
    v.chips = chips(&v, Path::new("/"));
    Judged { parts: vec![v], unclear: None }
}

/// Mtime fingerprint of a repo's `.git/worktrees` (and `.git` entry) so new/removed worktrees invalidate immediately.
fn git_worktrees_stamp(folder: &Path) -> Option<std::time::SystemTime> {
    let mut cur = Some(folder);
    while let Some(d) = cur {
        let dot_git = d.join(".git");
        if dot_git.is_dir() {
            return std::fs::metadata(dot_git.join("worktrees"))
                .or_else(|_| std::fs::metadata(&dot_git))
                .and_then(|m| m.modified())
                .ok();
        }
        if dot_git.is_file() {
            if let Ok(text) = std::fs::read_to_string(&dot_git) {
                if let Some(gitdir) = text.trim().strip_prefix("gitdir:").map(str::trim) {
                    let g = if Path::new(gitdir).is_absolute() { PathBuf::from(gitdir) } else { d.join(gitdir) };
                    // Linked worktree gitdir is `<common>/worktrees/<name>`: parent is `worktrees/`.
                    let wt_dir = g.parent().unwrap_or(&g);
                    return std::fs::metadata(wt_dir)
                        .or_else(|_| std::fs::metadata(&g))
                        .and_then(|m| m.modified())
                        .ok();
                }
            }
            return std::fs::metadata(&dot_git).and_then(|m| m.modified()).ok();
        }
        cur = d.parent();
    }
    None
}

/// Cached `worktrees(folder)` (30s TTL, immediately invalidated when `.git/worktrees` mtime changes)
/// so `git worktree list` is not spawned synchronously on every permission card.
pub fn worktrees_cached(folder: &Path) -> Vec<PathBuf> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant, SystemTime};
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Instant, Option<SystemTime>, Vec<PathBuf>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = folder.to_path_buf();
    let stamp = git_worktrees_stamp(folder);
    let now = Instant::now();
    if let Ok(g) = cache.lock() {
        if let Some((at, prev_stamp, list)) = g.get(&key) {
            if *prev_stamp == stamp && now.duration_since(*at) < Duration::from_secs(30) {
                return list.clone();
            }
        }
    }
    let fresh = worktrees(folder);
    if let Ok(mut g) = cache.lock() {
        g.insert(key, (now, stamp, fresh.clone()));
    }
    fresh
}

/// The git worktrees of the repository `folder` is in (each its folder), none when it is not one.
pub fn worktrees(folder: &Path) -> Vec<PathBuf> {
    let out = crate::git::hardened_git(folder)
        .args(["worktree", "list", "--porcelain"])
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).lines().filter_map(|l| l.strip_prefix("worktree ")).map(PathBuf::from).collect(),
        _ => Vec::new(),
    }
}

/// Where a request's command starts: its own `cwd` (or `workdir`) when it names one, else the chat's folder. `Err`: a
/// start folder that isn't a full path.
pub fn start_folder(request: &agent_client_protocol_schema::v1::RequestPermissionRequest, folder: &Path) -> Result<PathBuf, String> {
    let starts: Vec<serde_json::Value> = request.tool_call.fields.raw_input.as_ref().and_then(|v| v.as_object()).map(|o| o.iter().filter(|(k, _)| START_KEYS.contains(&key_of(k).as_str())).map(|(_, v)| v.clone()).collect()).unwrap_or_default();
    if starts.iter().any(|v| *v != starts[0]) {
        return Err("its input names more than one start folder".into());
    }
    match starts.into_iter().next() {
        None => Ok(folder.to_path_buf()),
        Some(serde_json::Value::String(s)) if Path::new(&s).is_absolute() => Ok(PathBuf::from(s)),
        Some(_) => Err("its start folder isn't a full path".into()),
    }
}

#[cfg(test)]
mod tests;
