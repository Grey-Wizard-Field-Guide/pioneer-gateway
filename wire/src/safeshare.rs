//! Privacy mode (Safe-Share): controls what a masked window may draw.
//!
//! Two functions every place that draws asks: [`mask`] gives back the text with the private things
//! in it hidden (or the text itself, at no cost, in a window that is off), and [`private_of`] says
//! whether a chat or a folder belongs to a private project (absent, not masked, in a window that is
//! on). Display only: nothing here changes what agents get, what the memory keeps or any file.
//!
//! The mask reads its own output the same way (a token stays a token, a replacement stays itself),
//! so text masked once and read again comes out unchanged.

use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::HashMap,
};

use serde::{Deserialize, Serialize};

use crate::{Project, folder_within};

/// One word of the user's list: whole words, any case; `shows_as` blank shows `‹name›`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ShareWord {
    pub word: String,
    #[serde(default)]
    pub shows_as: String,
}

/// Settings › Safe-Share: the keys every window shares (`safe_share.words`, `safe_share.copy_real`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SafeShareSettings {
    pub words: Vec<ShareWord>,
    /// The Copy buttons of a window that is on give the real text.
    pub copy_real: bool,
}

/// `host/safe_share`: what the Gateway found on this machine, and whether any window is on (a
/// desktop notice belongs to no window, so it is masked while any is).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Found {
    /// The username the Gateway runs as.
    pub user: String,
    /// The home folder (as `HOME` names it, and its real place when that is a link).
    pub homes: Vec<String>,
    /// This machine's name, the tailnet's name and its machines' names.
    pub machines: Vec<String>,
    /// Any window is on now.
    pub any_on: bool,
}

/// One piece of masked text: as written, a token (`‹key›`, drawn quiet), or a replacement (drawn as
/// ordinary text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Token(String),
    Swap(String),
}

impl Piece {
    pub fn text(&self) -> &str {
        match self {
            Piece::Text(s) | Piece::Token(s) | Piece::Swap(s) => s,
        }
    }
}

/// What a window that is on masks with: the words, what was found on this machine, the private
/// projects. Token numbers are kept in it (the same value, the same token, while the window is open).
#[derive(Debug, Default)]
pub struct Masker {
    /// (word, shows_as), longest first.
    words: Vec<(String, String)>,
    /// Replacement words: a name made of them is shown again as itself (the mask reads its output).
    swaps: Vec<String>,
    user: String,
    homes: Vec<String>,
    machines: Vec<String>,
    private_folders: Vec<String>,
    /// Every project's folders: the person's own, never a system location.
    own_folders: Vec<String>,
    private_names: Vec<String>,
    /// Token numbers, by scope (a message or a card) and kind: counted within one scope only.
    numbers: RefCell<HashMap<(u64, &'static str), HashMap<String, usize>>>,
    /// The scope tokens are numbered in now, if one is entered.
    scope: Cell<Option<u64>>,
    next_scope: Cell<u64>,
}

/// While held, tokens are numbered in one scope (a message, a card); dropped, the scope before it is back.
pub struct Scope<'a> {
    m: &'a Masker,
    before: Option<u64>,
    fresh: Option<u64>,
}

impl Drop for Scope<'_> {
    fn drop(&mut self) {
        if let Some(id) = self.fresh {
            self.m.numbers.borrow_mut().retain(|(s, _), _| *s != id);
        }
        self.m.scope.set(self.before);
    }
}

/// The text a window may draw: `text` itself in a window that is off (`None`), at no cost; masked
/// in a window that is on.
pub fn mask<'a>(m: Option<&Masker>, text: &'a str) -> Cow<'a, str> {
    match m {
        None => Cow::Borrowed(text),
        Some(m) => m.mask(text),
    }
}

/// Whether a chat (by its id) or a folder belongs to a private project: on its list, or in one of its
/// folders (or a folder inside one). `folders` are where the chat lives: its folder, and its
/// repository's main folder when it is a copy. Being in a private project wins over any other.
pub fn private_of(projects: &[Project], chat: Option<&str>, folders: &[&str]) -> bool {
    projects.iter().filter(|p| p.private).any(|p| {
        chat.is_some_and(|c| !c.is_empty() && p.has(c)) || folders.iter().any(|f| !f.is_empty() && (p.holds(f) || copy_root(f).is_some_and(|r| p.holds(r))))
    })
}

/// The repository a copy (a worktree the Gateway made) belongs to: `<repository>-worktrees/<name>` beside it.
pub fn copy_root(folder: &str) -> Option<&str> {
    let i = folder.find("-worktrees/")?;
    Some(&folder[..i])
}

/// The unfinished last word of streaming text held back until it ends (a space or a new line), so
/// half a key or half a path is never drawn.
pub fn hold_unfinished(text: &str) -> &str {
    match text.rfind(|c: char| c.is_whitespace()) {
        Some(i) => &text[..i + text[i..].chars().next().map_or(1, |c| c.len_utf8())],
        None => "",
    }
}

const OPEN: char = '\u{2039}';
const CLOSE: char = '\u{203A}';

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
}

fn before(text: &str, i: usize) -> Option<char> {
    text[..i].chars().next_back()
}

fn after(text: &str, i: usize) -> Option<char> {
    text[i..].chars().next()
}

/// Whole-word, any-case places of `word` in `text` (spaces in the word match any run of spaces).
fn find_word(text: &str, word: &str) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let w: Vec<&str> = word.split_whitespace().collect();
    if w.is_empty() {
        return out;
    }
    let tb = text.as_bytes();
    let first = w[0].as_bytes();
    let mut i = 0;
    while i + first.len() <= tb.len() {
        if !text.is_char_boundary(i) || !tb[i..i + first.len()].eq_ignore_ascii_case(first) || before(text, i).is_some_and(is_word_char) {
            i += 1;
            continue;
        }
        let mut end = i + first.len();
        let mut ok = true;
        for part in &w[1..] {
            let ws = text[end..].len() - text[end..].trim_start().len();
            if ws == 0 {
                ok = false;
                break;
            }
            end += ws;
            let pb = part.as_bytes();
            if end + pb.len() > tb.len() || !tb[end..end + pb.len()].eq_ignore_ascii_case(pb) {
                ok = false;
                break;
            }
            end += pb.len();
        }
        if ok && text.is_char_boundary(end) && !after(text, end).is_some_and(is_word_char) {
            out.push((i, end));
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// The replacement in the original's case: all small, all capitals, else as written.
fn in_case(original: &str, shows_as: &str) -> String {
    let letters: Vec<char> = original.chars().filter(|c| c.is_alphabetic()).collect();
    if !letters.is_empty() && letters.iter().all(|c| c.is_lowercase()) {
        shows_as.to_lowercase()
    } else if letters.len() > 1 && letters.iter().all(|c| c.is_uppercase()) {
        shows_as.to_uppercase()
    } else {
        shows_as.to_owned()
    }
}

/// A file's kind: the part after the last dot, if short (up to 8 letters or digits).
fn kind_of(name: &str) -> Option<&str> {
    let (stem, k) = name.rsplit_once('.')?;
    (!stem.is_empty() && !k.is_empty() && k.len() <= 8 && k.chars().all(|c| c.is_ascii_alphanumeric())).then_some(k)
}

fn is_token(s: &str) -> bool {
    s.starts_with(OPEN) && s.contains(CLOSE)
}

/// Where a run of path or address characters ends.
fn run_stop(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>' | '|' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';' | '=' | '*' | '\u{2018}' | '\u{2019}' | '\u{201C}' | '\u{201D}')
}

/// A piece before its token has a number.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pre {
    Text(String),
    Token(String),
    Swap(String),
    Tok(&'static str, String),
}

/// One candidate: where, and what shows instead.
struct Hit {
    at: usize,
    end: usize,
    pieces: Vec<Pre>,
}

impl Masker {
    /// From the shared settings, what the Gateway found, and the projects (their private ones).
    pub fn new(settings: &SafeShareSettings, found: &Found, projects: &[Project]) -> Self {
        let mut words: Vec<(String, String)> = settings.words.iter().filter(|w| !w.word.trim().is_empty()).map(|w| (w.word.trim().to_owned(), w.shows_as.trim().to_owned())).collect();
        let private: Vec<&Project> = projects.iter().filter(|p| p.private).collect();
        // A private project's name joins the hidden words with no replacement.
        let private_names: Vec<String> = private.iter().map(|p| p.name.trim().to_owned()).filter(|n| !n.is_empty()).collect();
        for n in &private_names {
            words.push((n.clone(), String::new()));
            // Its name's parts that are not ordinary short words ("Talent — Riley": Riley).
        }
        words.sort_by_key(|(w, _)| std::cmp::Reverse(w.len()));
        let swaps = words.iter().filter(|(_, s)| !s.is_empty()).flat_map(|(_, s)| s.split_whitespace().map(|x| x.to_lowercase()).collect::<Vec<_>>()).collect();
        let mut machines: Vec<String> = found.machines.iter().map(|m| m.trim().trim_end_matches('.').to_owned()).filter(|m| m.len() > 1).collect();
        // A machine's full name and its first label both name it.
        let firsts: Vec<String> = machines.iter().filter(|m| !m.ends_with(".ts.net")).filter_map(|m| m.split_once('.').map(|(a, _)| a.to_owned())).filter(|a| a.len() > 1).collect();
        machines.extend(firsts);
        machines.sort_by_key(|m| std::cmp::Reverse(m.len()));
        machines.dedup();
        Self {
            words,
            swaps,
            user: found.user.trim().to_owned(),
            homes: found.homes.iter().map(|h| h.trim_end_matches('/').to_owned()).filter(|h| h.len() > 1).collect(),
            machines,
            private_folders: private.iter().flat_map(|p| p.folders.iter().cloned()).collect(),
            own_folders: projects.iter().flat_map(|p| p.folders.iter().cloned()).collect(),
            private_names,
            numbers: RefCell::new(HashMap::new()),
            scope: Cell::new(None),
            next_scope: Cell::new(1 << 40),
        }
    }

    /// Carry the token numbers of the masker this one replaces (a word or a project changed): numbers
    /// are kept while the window is open.
    pub fn keep_numbers(&self, from: &Masker) {
        *self.numbers.borrow_mut() = from.numbers.borrow().clone();
    }

    /// Number tokens within one scope while the guard is held: `Some(id)` a message or card the caller keeps
    /// apart by its id (the same value, the same token, every time it is drawn), `None` a scope of its own,
    /// forgotten when dropped. With none entered, each call is its own scope.
    pub fn enter(&self, scope: Option<u64>) -> Scope<'_> {
        let before = self.scope.get();
        let (id, fresh) = match scope {
            Some(id) => (id, None),
            None => {
                let id = self.next_scope.get();
                self.next_scope.set(id + 1);
                (id, Some(id))
            }
        };
        self.scope.set(Some(id));
        Scope { m: self, before, fresh }
    }

    /// A scope of its own for a public call when none is entered.
    fn own_scope(&self) -> Option<Scope<'_>> {
        self.scope.get().is_none().then(|| self.enter(None))
    }

    /// The token for a value of a kind: `‹kind›` for the first, `‹kind 2›` for a second, different one, counted
    /// within the scope (a message, a card), never across the window.
    pub fn token(&self, kind: &'static str, value: &str) -> String {
        let _own = self.own_scope();
        let scope = self.scope.get().unwrap_or(0);
        let mut n = self.numbers.borrow_mut();
        let m = n.entry((scope, kind)).or_default();
        let next = m.len() + 1;
        let k = *m.entry(value.to_owned()).or_insert(next);
        if k == 1 { format!("{OPEN}{kind}{CLOSE}") } else { format!("{OPEN}{kind} {k}{CLOSE}") }
    }

    /// The text as a window that is on draws it.
    pub fn mask<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let hits = self.hits(text, true);
        if hits.is_empty() {
            return Cow::Borrowed(text);
        }
        let _own = self.own_scope();
        let mut pre = vec![];
        let mut at = 0;
        for h in hits {
            pre.push(Pre::Text(text[at..h.at].to_owned()));
            pre.extend(h.pieces);
            at = h.end;
        }
        pre.push(Pre::Text(text[at..].to_owned()));
        Cow::Owned(self.resolve(pre).iter().map(|p| p.text()).collect())
    }

    /// Tokens get their numbers here, in the order they are drawn.
    fn resolve(&self, pre: Vec<Pre>) -> Vec<Piece> {
        pre.into_iter()
            .map(|p| match p {
                Pre::Text(s) => Piece::Text(s),
                Pre::Token(s) => Piece::Token(s),
                Pre::Swap(s) => Piece::Swap(s),
                Pre::Tok(kind, value) => Piece::Token(self.token(kind, &value)),
            })
            .collect()
    }

    /// The text in pieces: as written, tokens (drawn quiet) and replacements.
    pub fn pieces(&self, text: &str) -> Vec<Piece> {
        let _own = self.own_scope();
        let mut out = vec![];
        let mut at = 0;
        for h in self.hits(text, true) {
            if h.at > at {
                out.push(Pre::Text(text[at..h.at].to_owned()));
            }
            out.extend(h.pieces);
            at = h.end;
        }
        if at < text.len() {
            out.push(Pre::Text(text[at..].to_owned()));
        }
        self.resolve(out)
    }

    /// A path the Editor knows is one (a file link's, a tree's, a tab's), by the one rule for paths.
    /// `file`: its last name is a file (else a folder).
    pub fn mask_path(&self, path: &str, file: bool) -> String {
        let _own = self.own_scope();
        self.resolve(self.path_pieces(path, file)).iter().map(|p| p.text()).collect()
    }

    /// A path the Editor shows relative to a folder it knows (a commit's files, a tool's target): masked
    /// by the rule, its file numbered and a private project's folders known by where it really is.
    pub fn mask_rel(&self, folder: &str, rel: &str, file: bool) -> String {
        let full = if rel.starts_with('/') || folder.is_empty() { rel.to_owned() } else { format!("{}/{}", folder.trim_end_matches('/'), rel) };
        let _own = self.own_scope();
        self.resolve(self.path_pieces_at(rel, file, Some(&full))).iter().map(|p| p.text()).collect()
    }

    /// One name of a path the Editor knows (a tree's folder or file, a folder's name in a list), by the
    /// path rule: its replacement, its kind kept (`‹file 2›.rs`), or `‹path›` for a hidden folder.
    pub fn mask_name(&self, full: &str, file: bool) -> String {
        let _own = self.own_scope();
        let full = full.trim_end_matches('/');
        let name = full.rsplit('/').next().unwrap_or(full);
        let expanded = self.expand(full);
        let private = self.private_folders.iter().any(|f| folder_within(&expanded, f));
        let shown = if private { None } else if file { self.file_name(name) } else { self.shown_name(name) };
        match (shown, file) {
            (Some(p), _) => self.resolve(p).iter().map(|p| p.text()).collect(),
            (None, false) => format!("{OPEN}path{CLOSE}"),
            (None, true) => {
                let t = self.token("file", &expanded);
                match kind_of(name) {
                    Some(k) => format!("{t}.{k}"),
                    None => t,
                }
            }
        }
    }

    /// Whether the text holds anything the mask would change.
    pub fn changes(&self, text: &str) -> bool {
        !self.hits(text, true).is_empty()
    }

    fn hits(&self, text: &str, paths: bool) -> Vec<Hit> {
        let mut taken: Vec<Hit> = vec![];
        let add = |taken: &mut Vec<Hit>, found: Vec<Hit>| {
            for h in found {
                if h.end > h.at && !taken.iter().any(|t| h.at < t.end && t.at < h.end) {
                    taken.push(h);
                }
            }
        };
        add(&mut taken, self.key_blocks(text));
        if paths {
            add(&mut taken, self.addresses(text));
            add(&mut taken, self.paths(text));
        }
        add(&mut taken, self.assignments(text));
        add(&mut taken, self.key_shapes(text));
        add(&mut taken, self.emails(text));
        add(&mut taken, self.ips(text));
        add(&mut taken, self.phones(text));
        add(&mut taken, self.machine_names(text));
        add(&mut taken, self.listed(text));
        add(&mut taken, self.random_keys(text));
        taken.sort_by_key(|h| h.at);
        taken
    }

    fn tok(&self, kind: &'static str, value: &str, at: usize, end: usize) -> Hit {
        Hit { at, end, pieces: vec![Pre::Tok(kind, value.to_owned())] }
    }

    fn key_blocks(&self, text: &str) -> Vec<Hit> {
        let mut out = vec![];
        let mut from = 0;
        while let Some(i) = text[from..].find("-----BEGIN ") {
            let at = from + i;
            let head_end = text[at + 11..].find("-----").map(|j| at + 11 + j + 5);
            let Some(he) = head_end else { break };
            if !text[at..he].contains("PRIVATE KEY") {
                from = he;
                continue;
            }
            let end = text[he..].find("-----END ").and_then(|j| text[he + j + 9..].find("-----").map(|k| he + j + 9 + k + 5)).unwrap_or(text.len());
            out.push(self.tok("key", &text[at..end], at, end));
            from = end;
        }
        out
    }

    /// Web addresses: not paths; their private parts are hidden (`user:password@`, a key in the query,
    /// a machine's name, an address, an email, a listed word).
    fn addresses(&self, text: &str) -> Vec<Hit> {
        let mut out = vec![];
        let mut from = 0;
        while let Some(i) = text[from..].find("://") {
            let sep = from + i;
            let start = text[..sep].char_indices().rev().take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')).last().map_or(sep, |(j, _)| j);
            let mut end = text[sep..].char_indices().find(|(_, c)| c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '>')).map_or(text.len(), |(j, _)| sep + j);
            while end > sep + 3 && text[..end].ends_with(['.', ',', ';', ':', '!', '?', ')', ']', '}']) {
                end -= 1;
            }
            from = end.max(sep + 3);
            if start == sep {
                continue;
            }
            let scheme = &text[start..sep];
            if scheme.eq_ignore_ascii_case("file") {
                let p = &text[sep + 3..end];
                let mut pieces = vec![Pre::Text(text[start..sep + 3].to_owned())];
                pieces.extend(self.path_pieces(p, kind_of(p.rsplit('/').next().unwrap_or("")).is_some()));
                out.push(Hit { at: start, end, pieces });
                continue;
            }
            let url = &text[start..end];
            let mut pieces = vec![];
            let mut at = 0;
            // user:password@ before the host.
            let body = &url[sep - start + 3..];
            let host_end = body.find(['/', '?', '#']).unwrap_or(body.len());
            // An address on this machine or its network: `‹local›:PORT/` and its path by the path rule, so it
            // reads as the same page does as a relative link.
            if let Some(p) = self.local_address(body, host_end) {
                out.push(Hit { at: start, end, pieces: p });
                continue;
            }
            let mut skip = sep - start + 3;
            if let Some(a) = body[..host_end].rfind('@') {
                pieces.push(Pre::Text(url[..skip].to_owned()));
                pieces.push(Pre::Tok("key", body[..a].to_owned()));
                pieces.push(Pre::Text("@".into()));
                skip += a + 1;
                at = skip;
            }
            let rest = &url[skip..];
            let mut inner = self.hits(rest, false);
            // A key in the query (`?token=…`) is an assignment, found above.
            inner.sort_by_key(|h| h.at);
            if inner.is_empty() && at == 0 {
                continue;
            }
            if at == 0 {
                pieces.push(Pre::Text(url[..skip].to_owned()));
            }
            let mut j = 0;
            for h in inner {
                if h.at > j {
                    pieces.push(Pre::Text(rest[j..h.at].to_owned()));
                }
                pieces.extend(h.pieces);
                j = h.end;
            }
            if j < rest.len() {
                pieces.push(Pre::Text(rest[j..].to_owned()));
            }
            out.push(Hit { at: start, end, pieces });
        }
        out
    }

    /// `‹local›:PORT/…` for an address whose host is this machine or its network (loopback, private and
    /// tailnet ranges, this machine's and the tailnet's names); `None` for any other (shown as written).
    fn local_address(&self, body: &str, host_end: usize) -> Option<Vec<Pre>> {
        let hostport = &body[..host_end];
        let hostport = hostport.rsplit_once('@').map_or(hostport, |(_, h)| h);
        let (host, port) = if let Some(rest) = hostport.strip_prefix('[') {
            let (h, after) = rest.split_once(']')?;
            (h, after.strip_prefix(':'))
        } else {
            match hostport.rsplit_once(':') {
                Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
                _ => (hostport, None),
            }
        };
        if !self.local_host(host) {
            return None;
        }
        let mut out = vec![Pre::Token(format!("{OPEN}local{CLOSE}"))];
        if let Some(p) = port.filter(|p| !p.is_empty()) {
            out.push(Pre::Text(format!(":{p}")));
        }
        let rest = &body[host_end..];
        let q = rest.find(['?', '#']).unwrap_or(rest.len());
        let (path, tail) = rest.split_at(q);
        out.push(Pre::Text("/".into()));
        let rel = path.trim_start_matches('/');
        if !rel.is_empty() {
            let file = !rel.ends_with('/') && kind_of(rel.rsplit('/').next().unwrap_or("")).is_some();
            out.extend(self.path_pieces_at(rel, file, Some(rel)));
        }
        if !tail.is_empty() {
            let mut j = 0;
            for h in self.hits(tail, false) {
                if h.at > j {
                    out.push(Pre::Text(tail[j..h.at].to_owned()));
                }
                out.extend(h.pieces);
                j = h.end;
            }
            if j < tail.len() {
                out.push(Pre::Text(tail[j..].to_owned()));
            }
        }
        // Neighbouring plain text joined.
        let mut joined: Vec<Pre> = vec![];
        for p in out {
            match (joined.last_mut(), p) {
                (Some(Pre::Text(a)), Pre::Text(b)) => a.push_str(&b),
                (_, p) => joined.push(p),
            }
        }
        Some(joined)
    }

    /// This machine or its network: loopback, private, link-local and tailnet addresses, `localhost`, `.local`,
    /// `.ts.net`, this machine's and the tailnet's names.
    fn local_host(&self, host: &str) -> bool {
        let h = host.trim_end_matches('.').to_ascii_lowercase();
        if h.is_empty() {
            return false;
        }
        if h == "localhost" || h.ends_with(".localhost") || h.ends_with(".local") || h.ends_with(".ts.net") || h.ends_with(".lan") || h.ends_with(".internal") {
            return true;
        }
        if let Ok(ip) = h.parse::<std::net::Ipv4Addr>() {
            let o = ip.octets();
            return ip.is_loopback() || ip.is_unspecified() || ip.is_private() || ip.is_link_local() || (o[0] == 100 && (64..128).contains(&o[1]));
        }
        if let Ok(ip) = h.parse::<std::net::Ipv6Addr>() {
            let s0 = ip.segments()[0];
            return ip.is_loopback() || ip.is_unspecified() || (s0 & 0xfe00) == 0xfc00 || (s0 & 0xffc0) == 0xfe80;
        }
        self.machines.iter().any(|m| m.eq_ignore_ascii_case(&h))
    }

    /// Paths found by shape in any text: starting `/`, `~/`, `./` or `../`, or with a `/` in them and
    /// ending in a kind of file.
    fn paths(&self, text: &str) -> Vec<Hit> {
        let mut out = vec![];
        let mut i = 0;
        let b = text.as_bytes();
        while i < text.len() {
            let c = after(text, i).unwrap();
            if run_stop(c) {
                i += c.len_utf8();
                continue;
            }
            let start = i;
            let mut end = text[i..].char_indices().find(|(_, c)| run_stop(*c)).map_or(text.len(), |(j, _)| i + j);
            // A token drawn already (`‹file 3›`) is one name, its space included.
            while text[start..end].matches(OPEN).count() > text[start..end].matches(CLOSE).count() {
                let Some(c) = text[end..].find(CLOSE) else { break };
                let after_tok = end + c + CLOSE.len_utf8();
                end = text[after_tok..].char_indices().find(|(_, c)| run_stop(*c)).map_or(text.len(), |(j, _)| after_tok + j);
            }
            i = end;
            let mut s = &text[start..end];
            if !s.contains('/') || s.contains("://") || s.contains('@') && !s.contains(OPEN) && !s.starts_with(['/', '~', '.']) {
                continue;
            }
            // Trailing punctuation and a `:line:col` are not the path's.
            loop {
                let t = s.trim_end_matches(['.', ',', ':', '!', '?']);
                let t = match t.rsplit_once(':') {
                    Some((p, n)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => p,
                    _ => t,
                };
                if t.len() == s.len() {
                    break;
                }
                s = t;
            }
            end = start + s.len();
            if s.ends_with("...") || s.is_empty() {
                continue;
            }
            let _ = b;
            let last = s.trim_end_matches('/').rsplit('/').next().unwrap_or("");
            let names: Vec<&str> = s.split('/').filter(|n| !n.is_empty()).collect();
            let with_kind = kind_of(last).is_some_and(|k| k.chars().any(|c| c.is_ascii_alphabetic())) || (last.starts_with('.') && last.len() > 1 && !last[1..].contains('.'));
            let shaped = if s.starts_with("//") {
                false
            } else if s.starts_with('/') {
                names.len() >= 2 || (names.len() == 1 && with_kind)
            } else if s.starts_with("~/") || s.starts_with("./") || s.starts_with("../") {
                names.len() >= 2
            } else {
                // A relative path: a kind of file at its end, or a trailing `/`, or three names, or two of
                // which one is plainly a file system name (`_`, `-`, `.`, or letters and digits together).
                // "and/or", "km/h", "TCP/IP", "3/4" stay words.
                let named = |n: &&str| n.contains(['_', '-', '.']) || (n.chars().any(|c| c.is_ascii_digit()) && n.chars().any(|c| c.is_alphabetic()));
                names.len() >= 1
                    && names.iter().all(|n| !n.chars().all(|c| c.is_ascii_digit()))
                    // Each name starts as a name does (not `:9080/`, the tail of an address drawn apart).
                    && names.iter().all(|n| n.chars().next().is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '.' | OPEN)))
                    && ((with_kind && names.len() >= 2) || s.ends_with('/') || names.len() >= 3 || (names.len() == 2 && names.iter().any(named)))
            };
            if !shaped {
                continue;
            }
            let file = with_kind && !s.ends_with('/');
            let pieces = self.path_pieces(s, file);
            if pieces.len() == 1 && pieces[0] == Pre::Text(s.to_owned()) {
                continue;
            }
            out.push(Hit { at: start, end, pieces });
        }
        out
    }

    /// The one rule for paths: each name masked on its own; a name with a replaced word (and nothing
    /// else private) shows with its replacement; every other name hidden, a run of hidden folders one
    /// `‹path›`; the file's kind kept; inside a private project's folders, hidden whole.
    fn path_pieces(&self, path: &str, file: bool) -> Vec<Pre> {
        self.path_pieces_at(path, file, None)
    }

    /// As [`Self::path_pieces`], for a path shown relative to a folder: `full` is where it is (for a
    /// private project's folders and the file's number).
    fn path_pieces_at(&self, path: &str, file: bool, full: Option<&str>) -> Vec<Pre> {
        enum Item {
            Hidden,
            Shown(Vec<Pre>),
        }
        let full = full.map(|f| self.expand(f)).unwrap_or_else(|| self.expand(path));
        let in_private = self.private_folders.iter().any(|f| folder_within(&full, f) || copy_root(&full).is_some_and(|r| folder_within(r, f)));
        // A system location (`/dev/null`, `/usr/bin/git`, `/etc/hosts`, `/tmp/x`) carries nothing of the person's:
        // shown as written, a listed word or a key in it masked as anywhere. Not the home folder, a project's
        // folder or anything inside them, wherever they are.
        if path.starts_with('/') && !in_private && self.system(&full) {
            let mut out = vec![];
            let mut at = 0;
            for h in self.hits(path, false) {
                if h.at > at {
                    out.push(Pre::Text(path[at..h.at].to_owned()));
                }
                out.extend(h.pieces);
                at = h.end;
            }
            if at < path.len() {
                out.push(Pre::Text(path[at..].to_owned()));
            }
            return out;
        }
        let absolute = path.starts_with('/');
        let trailing = path.len() > 1 && path.ends_with('/');
        let names: Vec<&str> = path.split('/').filter(|n| !n.is_empty()).collect();
        let path_tok = format!("{OPEN}path{CLOSE}");
        let mut items: Vec<Item> = vec![];
        for (i, name) in names.iter().enumerate() {
            let is_file = file && !trailing && i + 1 == names.len();
            let shown = if is_file {
                if in_private { None } else { self.file_name(name) }
            } else if in_private || matches!(*name, "~" | "." | "..") || *name == path_tok {
                None
            } else if name.starts_with(OPEN) && name.contains(CLOSE) {
                // A token already drawn (`‹local›:9080`): the mask reading its own output.
                Some(vec![Pre::Text((*name).to_owned())])
            } else {
                self.shown_name(name)
            };
            match (shown, is_file) {
                (Some(p), _) => items.push(Item::Shown(p)),
                (None, false) => items.push(Item::Hidden),
                (None, true) => {
                    let mut v = vec![Pre::Tok("file", full.clone())];
                    if let Some(k) = kind_of(name) {
                        v.push(Pre::Text(format!(".{k}")));
                    }
                    items.push(Item::Shown(v));
                }
            }
        }
        // The root of an absolute path is a folder like any other.
        if absolute && !matches!(items.first(), Some(Item::Shown(_))) {
            items.insert(0, Item::Hidden);
        }
        let mut out: Vec<Pre> = vec![];
        let sep = |out: &mut Vec<Pre>| match out.last_mut() {
            Some(Pre::Text(t)) => t.push('/'),
            _ => out.push(Pre::Text("/".into())),
        };
        if absolute && matches!(items.first(), Some(Item::Shown(_))) {
            out.push(Pre::Text("/".into()));
        }
        let mut prev_hidden = false;
        for (i, it) in items.into_iter().enumerate() {
            match it {
                Item::Hidden if prev_hidden => continue,
                Item::Hidden => {
                    if i > 0 {
                        sep(&mut out);
                    }
                    out.push(Pre::Token(path_tok.clone()));
                    prev_hidden = true;
                }
                Item::Shown(p) => {
                    if i > 0 {
                        sep(&mut out);
                    }
                    for x in p {
                        match (out.last_mut(), x) {
                            (Some(Pre::Text(a)), Pre::Text(b)) => a.push_str(&b),
                            (_, x) => out.push(x),
                        }
                    }
                    prev_hidden = false;
                }
            }
        }
        if trailing {
            sep(&mut out);
        }
        out
    }

    /// A system location: under one of the folders the system keeps (devices, the running system, programs,
    /// libraries, configuration, scratch files), and not the home folder or a project's folder. The roots a
    /// drive or a person's folder is mounted on (`/mnt`, `/media`, `/home`, `/Users`, `/srv`, `/opt`'s
    /// neighbours) are not system: below them is the person's. A bare root alone (`/mnt`) is not a path
    /// (one name, no kind) and shows as written.
    fn system(&self, full: &str) -> bool {
        const SYSTEM: [&str; 19] = ["/dev", "/proc", "/sys", "/run", "/tmp", "/var/tmp", "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/etc", "/boot", "/var/lib", "/var/log", "/var/cache", "/nix", "/snap"];
        SYSTEM.iter().any(|r| folder_within(full, r))
            && !self.homes.iter().any(|h| folder_within(full, h))
            && !self.own_folders.iter().any(|f| folder_within(full, f))
    }

    /// `~/x` as its full path, for knowing a private project's folder and numbering a file by its path.
    fn expand(&self, path: &str) -> String {
        match (path.strip_prefix("~/"), self.homes.first()) {
            (Some(rest), Some(h)) => format!("{h}/{rest}"),
            _ => path.to_owned(),
        }
    }

    fn file_name(&self, name: &str) -> Option<Vec<Pre>> {
        if is_token(name) {
            return Some(vec![Pre::Token(name.split(CLOSE).next().map(|x| format!("{x}{CLOSE}")).unwrap_or_default()), Pre::Text(name.split_once(CLOSE).map(|(_, r)| r.to_owned()).unwrap_or_default())]);
        }
        // A name that is only a kind (`.env`, `.gitignore`) stays.
        if name.starts_with('.') && name.len() > 1 && !name[1..].contains('.') && self.hits(name, false).is_empty() {
            return Some(vec![Pre::Text(name.to_owned())]);
        }
        self.shown_name(name)
    }

    fn shown_name(&self, name: &str) -> Option<Vec<Pre>> {
        let hits = self.hits(name, false);
        if !hits.is_empty() {
            if hits.iter().any(|h| h.pieces.iter().any(|p| !matches!(p, Pre::Swap(_)))) {
                return None;
            }
            let mut out = vec![];
            let mut at = 0;
            for h in hits {
                if h.at > at {
                    out.push(Pre::Text(name[at..h.at].to_owned()));
                }
                out.extend(h.pieces);
                at = h.end;
            }
            if at < name.len() {
                out.push(Pre::Text(name[at..].to_owned()));
            }
            return Some(out);
        }
        // Made of a replacement already (the mask reading its own output).
        let shown = self.swaps.iter().any(|s| !find_word(name, s).is_empty());
        shown.then(|| vec![Pre::Text(name.to_owned())])
    }

    /// `NAME=value`, `"token": "value"`: a value set to a name with KEY, TOKEN, SECRET, PASSWORD or AUTH.
    fn assignments(&self, text: &str) -> Vec<Hit> {
        let mut out = vec![];
        let b = text.as_bytes();
        let mut i = 0;
        while i < b.len() {
            if !(b[i].is_ascii_alphanumeric() || b[i] == b'_') || (i > 0 && (b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_' || b[i - 1] == b'-')) {
                i += 1;
                continue;
            }
            let s = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || matches!(b[i], b'_' | b'-' | b'.')) {
                i += 1;
            }
            let name = text[s..i].to_ascii_uppercase();
            if !["KEY", "TOKEN", "SECRET", "PASSWORD", "PASSWD", "AUTH"].iter().any(|k| name.contains(k)) {
                continue;
            }
            let mut j = i;
            if j < b.len() && matches!(b[j], b'"' | b'\'') {
                j += 1;
            }
            while j < b.len() && b[j] == b' ' {
                j += 1;
            }
            if j >= b.len() || !matches!(b[j], b'=' | b':') {
                continue;
            }
            j += 1;
            if j < b.len() && b[j] == b'=' {
                // `==` is a comparison.
                continue;
            }
            while j < b.len() && b[j] == b' ' {
                j += 1;
            }
            if j < b.len() && matches!(b[j], b'"' | b'\'') {
                j += 1;
            }
            let vs = j;
            while j < b.len() && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'_' | b'-' | b'+' | b'/' | b'=' | b'.' | b'~' | b'$' | b'!' | b'#' | b'%' | b'^' | b'&' | b'*' | b'@')) {
                j += 1;
            }
            let v = &text[vs..j];
            if j < b.len() && b[j] == b'(' {
                continue;
            }
            let digit = v.chars().any(|c| c.is_ascii_digit());
            let mixed = v.chars().any(|c| c.is_ascii_uppercase()) && v.chars().any(|c| c.is_ascii_lowercase());
            let plain = ["null", "true", "false", "none", "undefined", "required", "optional", "string", "bearer", "basic"].contains(&v.to_ascii_lowercase().as_str());
            if v.len() >= 6 && (digit || mixed || v.len() >= 16) && !plain {
                out.push(self.tok("key", v, vs, j));
            }
            i = j.max(i);
        }
        out
    }

    /// The known key shapes.
    fn key_shapes(&self, text: &str) -> Vec<Hit> {
        const PREFIXES: [&str; 17] = ["sk-", "sk_live_", "sk_test_", "rk_live_", "ghp_", "gho_", "ghu_", "ghs_", "ghr_", "github_pat_", "xoxb-", "xoxp-", "xoxa-", "xoxs-", "hf_", "glpat-", "npm_"];
        let mut out = vec![];
        let b = text.as_bytes();
        let tok_char = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-');
        for (i, _) in text.char_indices() {
            if i > 0 && (tok_char(b[i - 1]) || b[i - 1] == b'.') {
                continue;
            }
            let rest = &text[i..];
            let mut hit: Option<usize> = None;
            for p in PREFIXES {
                if rest.starts_with(p) {
                    let n = rest[p.len()..].bytes().take_while(|c| tok_char(*c)).count();
                    if n >= 8 {
                        hit = Some(p.len() + n);
                    }
                }
            }
            for p in ["AKIA", "ASIA"] {
                if rest.starts_with(p) {
                    let n = rest[4..].bytes().take_while(|c| c.is_ascii_uppercase() || c.is_ascii_digit()).count();
                    if n >= 16 {
                        hit = Some(4 + n);
                    }
                }
            }
            if rest.starts_with("AIza") {
                let n = rest[4..].bytes().take_while(|c| tok_char(*c)).count();
                if n >= 20 {
                    hit = Some(4 + n);
                }
            }
            if rest.starts_with("eyJ") {
                let n = rest.bytes().take_while(|c| tok_char(*c) || *c == b'.').count();
                if n >= 20 {
                    hit = Some(n);
                }
            }
            if rest.starts_with("Bearer ") || rest.starts_with("bearer ") {
                let n = rest[7..].bytes().take_while(|c| tok_char(*c) || matches!(c, b'.' | b'+' | b'/' | b'=')).count();
                if n >= 8 && !rest[7..].starts_with(OPEN) {
                    out.push(self.tok("key", &rest[7..7 + n], i + 7, i + 7 + n));
                    continue;
                }
            }
            if let Some(n) = hit {
                let end = i + n;
                if !after(text, end).is_some_and(|c| c.is_ascii_alphanumeric()) {
                    out.push(self.tok("key", &text[i..end], i, end));
                }
            }
        }
        out
    }

    fn emails(&self, text: &str) -> Vec<Hit> {
        let mut out = vec![];
        let local = |c: char| c.is_alphanumeric() || matches!(c, '.' | '_' | '+' | '-' | '%');
        for (at, _) in text.match_indices('@') {
            let s = text[..at].char_indices().rev().take_while(|(_, c)| local(*c)).last().map(|(j, _)| j);
            let Some(s) = s else { continue };
            let s = s + text[s..at].len() - text[s..at].trim_start_matches(['.', '-', '+']).len();
            let dom: usize = text[at + 1..].char_indices().take_while(|(_, c)| c.is_alphanumeric() || matches!(c, '.' | '-')).last().map_or(0, |(j, c)| j + c.len_utf8());
            let d = text[at + 1..at + 1 + dom].trim_end_matches(['.', '-']);
            if s >= at || !d.contains('.') || d.starts_with('.') || d.rsplit('.').next().is_none_or(|t| t.len() < 2 || !t.chars().all(|c| c.is_alphabetic())) {
                continue;
            }
            let end = at + 1 + d.len();
            out.push(self.tok("email", &text[s..end].to_lowercase(), s, end));
        }
        out
    }

    fn ips(&self, text: &str) -> Vec<Hit> {
        let mut out = vec![];
        let b = text.as_bytes();
        let mut i = 0;
        while i < b.len() {
            // IPv4: four numbers up to 255, not inside a longer dotted run.
            if b[i].is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'.')) {
                let mut j = i;
                let mut parts = 0;
                let mut ok = true;
                loop {
                    let s = j;
                    while j < b.len() && b[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j == s || j - s > 3 || text[s..j].parse::<u32>().map_or(true, |n| n > 255) {
                        ok = false;
                        break;
                    }
                    parts += 1;
                    if parts == 4 || j >= b.len() || b[j] != b'.' || !b.get(j + 1).is_some_and(|c| c.is_ascii_digit()) {
                        break;
                    }
                    j += 1;
                }
                let longer = j < b.len() && (b[j].is_ascii_alphanumeric() || (b[j] == b'.' && b.get(j + 1).is_some_and(|c| c.is_ascii_digit())));
                if ok && parts == 4 && !longer {
                    let ip = &text[i..j];
                    if !(ip.starts_with("127.") || ip == "0.0.0.0") {
                        out.push(self.tok("ip", ip, i, j));
                    }
                    i = j;
                    continue;
                }
                while i < b.len() && (b[i].is_ascii_digit() || b[i] == b'.') {
                    i += 1;
                }
                continue;
            }
            // IPv6: hex groups with colons, holding a `::` or seven colons, and a letter or `::`.
            if (b[i].is_ascii_hexdigit() || b[i] == b':') && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b':')) {
                let mut j = i;
                while j < b.len() && (b[j].is_ascii_hexdigit() || b[j] == b':' || b[j] == b'.') {
                    j += 1;
                }
                let mut s = &text[i..j];
                s = s.trim_end_matches(['.', ':']);
                let colons = s.matches(':').count();
                let groups_ok = s.split(':').all(|g| g.len() <= 4 || g.contains('.'));
                let real = (s.contains("::") && colons >= 2 || colons == 7) && groups_ok && s.len() >= 3;
                if real && !(j < b.len() && b[j].is_ascii_alphanumeric()) && !matches!(s, "::" | "::1") && s.chars().any(|c| c.is_ascii_hexdigit()) {
                    out.push(self.tok("ip", s, i, i + s.len()));
                    i += s.len().max(1);
                    continue;
                }
                i = j.max(i + 1);
                continue;
            }
            i += 1;
        }
        out
    }

    fn phones(&self, text: &str) -> Vec<Hit> {
        let mut out = vec![];
        let b = text.as_bytes();
        let mut i = 0;
        while i < b.len() {
            let at_start = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || matches!(b[i - 1], b'.' | b'-' | b'/' | b'+'));
            if at_start && (b[i] == b'+' || b[i] == b'(' || b[i].is_ascii_digit()) {
                let mut j = i;
                let mut digits = 0;
                let mut groups = 0;
                let mut in_group = false;
                while j < b.len() && (b[j].is_ascii_digit() || matches!(b[j], b' ' | b'-' | b'(' | b')' | b'.' | b'+')) {
                    if b[j] == b'+' && j != i {
                        break;
                    }
                    if b[j].is_ascii_digit() {
                        digits += 1;
                        if !in_group {
                            groups += 1;
                            in_group = true;
                        }
                    } else {
                        in_group = false;
                        if b[j] == b' ' && !b.get(j + 1).is_some_and(|c| c.is_ascii_digit() || *c == b'(') {
                            break;
                        }
                    }
                    j += 1;
                }
                while j > i && !b[j - 1].is_ascii_digit() {
                    j -= 1;
                }
                let s = &text[i..j];
                let plus = s.starts_with('+') && digits >= 8 && digits <= 15;
                let paren = s.starts_with('(') && digits == 10 && s.as_bytes().get(4) == Some(&b')');
                let us = !s.starts_with(['+', '(']) && digits == 10 && groups == 3 && {
                    let g: Vec<&str> = s.split(['-', '.', ' ']).collect();
                    g.len() == 3 && g[0].len() == 3 && g[1].len() == 3 && g[2].len() == 4 && s.matches('-').count() + s.matches('.').count() + s.matches(' ').count() == 2 && (s.matches('-').count() == 2 || s.matches('.').count() == 2)
                };
                let ends = !(j < b.len() && (b[j].is_ascii_alphanumeric()));
                if (plus || paren || us) && ends {
                    out.push(self.tok("phone", &s.chars().filter(|c| c.is_ascii_digit()).collect::<String>(), i, j));
                    i = j;
                    continue;
                }
                i = j.max(i + 1);
                continue;
            }
            i += 1;
        }
        out
    }

    fn machine_names(&self, text: &str) -> Vec<Hit> {
        let mut out = vec![];
        // Any name ending in `.ts.net`.
        let mut from = 0;
        while let Some(i) = text[from..].find(".ts.net") {
            let at = from + i;
            let end = at + 7;
            let s = text[..at].char_indices().rev().take_while(|(_, c)| c.is_ascii_alphanumeric() || matches!(c, '-' | '.')).last().map_or(at, |(j, _)| j);
            if s < at && !after(text, end).is_some_and(|c| c.is_ascii_alphanumeric()) {
                out.push(self.tok("machine", &text[s..end].to_lowercase(), s, end));
            }
            from = end;
        }
        for m in &self.machines {
            for (a, e) in find_word(text, m) {
                out.push(self.tok("machine", &m.to_lowercase(), a, e));
            }
        }
        if !self.user.is_empty() {
            for (a, e) in find_word(text, &self.user) {
                out.push(self.tok("user", &self.user, a, e));
            }
        }
        out
    }

    fn listed(&self, text: &str) -> Vec<Hit> {
        let mut out: Vec<Hit> = vec![];
        for (w, shows_as) in &self.words {
            for (a, e) in find_word(text, w) {
                if out.iter().any(|h| a < h.end && h.at < e) {
                    continue;
                }
                let pieces = if shows_as.is_empty() { vec![Pre::Tok("name", w.to_lowercase())] } else { vec![Pre::Swap(in_case(&text[a..e], shows_as))] };
                out.push(Hit { at: a, end: e, pieces });
            }
        }
        let _ = &self.private_names;
        out
    }

    /// A long run of letters and digits that looks random (commit ids and checksums, all hex digits,
    /// and ids of digits and dashes, are left alone).
    fn random_keys(&self, text: &str) -> Vec<Hit> {
        let mut out = vec![];
        let run = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+' | '/' | '=');
        let mut i = 0;
        while i < text.len() {
            let c = after(text, i).unwrap();
            if !run(c) {
                i += c.len_utf8();
                continue;
            }
            let s = i;
            while i < text.len() && after(text, i).is_some_and(run) {
                i += 1;
            }
            let w = text[s..i].trim_end_matches('=');
            // A path's names are each looked at on their own.
            for part in w.split('/') {
                let off = s + (part.as_ptr() as usize - w.as_ptr() as usize);
                if part.len() < 24 {
                    continue;
                }
                let core = part.trim_matches(['-', '_', '+']);
                let hexish = core.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
                let digits_dashes = core.chars().all(|c| c.is_ascii_digit() || c == '-' || c == '_');
                if hexish || digits_dashes {
                    continue;
                }
                let (mut digits, mut letters, mut switches) = (0, 0, 0);
                let mut prev = 0u8;
                for ch in core.chars() {
                    let k = if ch.is_ascii_digit() { 1 } else if ch.is_ascii_lowercase() { 2 } else if ch.is_ascii_uppercase() { 3 } else { 0 };
                    if k == 1 {
                        digits += 1;
                    }
                    if k >= 2 {
                        letters += 1;
                    }
                    if k != 0 {
                        if prev != 0 && prev != k {
                            switches += 1;
                        }
                        prev = k;
                    }
                }
                if digits >= 2 && letters >= 4 && switches * 4 >= core.len() {
                    out.push(self.tok("key", part, off, off + part.len()));
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masker() -> Masker {
        let settings = SafeShareSettings {
            words: vec![
                ShareWord { word: "Northwind".into(), shows_as: "Acme".into() },
                ShareWord { word: "Jordan Lee".into(), shows_as: "Sam".into() },
                ShareWord { word: "Falcon".into(), shows_as: String::new() },
            ],
            copy_real: false,
        };
        let found = Found { user: "alex".into(), homes: vec!["/home/alex".into()], machines: vec!["workbox".into(), "tail1234.ts.net".into()], any_on: true };
        let riley = Project { id: "p-riley".into(), name: "Talent — Riley".into(), folders: vec!["/home/alex/talent/riley-reel".into()], private: true, ..Default::default() };
        Masker::new(&settings, &found, &[riley])
    }

    /// The page's table, read as one view, top to bottom.
    #[test]
    fn paths_read_as_the_pages_table() {
        let m = masker();
        // One message: tokens counted within it.
        let _s = m.enter(Some(1));
        let rows = [
            ("/home/alex/work/northwind-site/.env", "‹path›/acme-site/.env"),
            ("/srv/deploy/prod.env", "‹path›/‹file›.env"),
            ("/home/alex/Pictures/deploy-error.png", "‹path›/‹file 2›.png"),
            ("/home/alex/work/northwind-site/docs/northwind-brief.pdf", "‹path›/acme-site/‹path›/acme-brief.pdf"),
            ("/home/alex/work/northwind-site/notes.md", "‹path›/acme-site/‹file 3›.md"),
            ("/home/alex/work/falcon/plan.md", "‹path›/‹file 4›.md"),
            ("/home/alex/talent/riley-reel/northwind-cut.mp4", "‹path›/‹file 5›.mp4"),
        ];
        for (p, want) in rows {
            assert_eq!(m.mask(p), want, "{p}");
        }
    }

    #[test]
    fn the_path_rule_in_text_and_known_places() {
        let m = masker();
        // One message: tokens counted within it.
        let _s = m.enter(Some(1));
        assert_eq!(m.mask("opened /home/alex/Pictures/deploy-error.png."), "opened ‹path›/‹file›.png.");
        assert_eq!(Masker::new(&Default::default(), &Default::default(), &[]).mask("see ~/notes/a.md:12 now"), "see ‹path›/‹file›.md:12 now");
        // A name with something else private in it is hidden, even with a replaced word.
        assert_eq!(m.mask("/x/northwind-jordan@example.com.txt"), "‹path›/‹file 2›.txt");
        // A folder alone, with its replaced names.
        assert_eq!(m.mask_path("/home/alex/work/northwind-site", false), "‹path›/acme-site");
        assert_eq!(m.mask_path("/home/alex/work", false), "‹path›");
        // No `~`, ever.
        assert!(!m.mask("~/work/northwind-site/.env").contains('~'));
        assert_eq!(m.mask("~/work/northwind-site/.env"), "‹path›/acme-site/.env");
        // `./` and `../` read from ‹path›.
        assert_eq!(m.mask("../src/main.rs"), "‹path›/‹file 3›.rs");
        // A name with no kind, where the Editor knows it is a file.
        assert_eq!(m.mask_path("/home/alex/work/Makefile", true), "‹path›/‹file 4›");
        // The same file is the same token; archive.tar.gz is a .gz.
        assert_eq!(m.mask("/srv/a/archive.tar.gz and /srv/a/archive.tar.gz"), "‹path›/‹file 5›.gz and ‹path›/‹file 5›.gz");
        // Web addresses are not paths; slash commands and fractions are not paths.
        assert_eq!(m.mask("https://example.com/docs/guide.html"), "https://example.com/docs/guide.html");
        assert_eq!(m.mask("run /compact, 3/4 of it, and/or"), "run /compact, 3/4 of it, and/or");
        // A relative path keeps a replaced first folder.
        assert_eq!(m.mask("northwind-site/notes.md"), "acme-site/‹file 6›.md");
    }

    /// System locations carry nothing of the person's: shown as written (a listed word or a key in one still
    /// masked); the home folder, a project's folder and mounted drives are the person's, wherever they are.
    #[test]
    fn system_paths_show_as_written() {
        let m = masker();
        // One message: tokens counted within it.
        let _s = m.enter(Some(1));
        for keep in ["git remote -v 2>/dev/null", "cat /etc/hosts", "ls /usr/bin/git /proc/self/status", "rm -f /tmp/build.log", "up to mount point /mnt", "tail /var/log/syslog"] {
            assert_eq!(m.mask(keep), keep, "{keep}");
        }
        assert_eq!(m.mask("cp /tmp/northwind-export.csv here"), "cp /tmp/acme-export.csv here");
        assert_eq!(m.mask("/data/work/plan.md"), "‹path›/‹file›.md");
        // A home folder or a project's folder under a system root is the person's.
        let found = Found { user: "alex".into(), homes: vec!["/tmp/home-alex".into()], ..Default::default() };
        let proj = Project { id: "p".into(), name: "P".into(), folders: vec!["/opt/../tmp/work".into(), "/tmp/work".into()], ..Default::default() };
        let m2 = Masker::new(&Default::default(), &found, &[proj]);
        let _s2 = m2.enter(Some(1));
        assert_eq!(m2.mask("/tmp/home-alex/notes.md"), "‹path›/‹file›.md");
        assert_eq!(m2.mask("/tmp/work/plan.md"), "‹path›/‹file 2›.md");
        assert_eq!(m2.mask("/tmp/other.log"), "/tmp/other.log");
    }

    #[test]
    fn relative_paths_with_a_slash() {
        let m = masker();
        assert_eq!(m.mask(":9080/"), ":9080/");
        assert_eq!(m.mask("`shows/Nov20_2026/switcher-case/`"), "`‹path›/`");
        assert_eq!(m.mask("in Nov20_2026/switcher-case now"), "in ‹path› now");
        assert_eq!(m.mask("northwind-site/docs/"), "acme-site/‹path›/");
        for keep in ["and/or", "km/h", "TCP/IP", "3/4 done", "input/output"] {
            assert_eq!(m.mask(keep), keep, "{keep}");
        }
    }

    /// An address on this machine or its network reads `‹local›:PORT/` and its path by the rule, exactly as the
    /// same page as a relative link in the same message; a public address shows as written.
    #[test]
    fn local_addresses_read_as_their_relative_links() {
        let m = masker();
        let msg = "See http://127.0.0.1:9080/branding/sample-brand-guide.html and \
                   http://localhost:9080/branding/northwind-logo.svg, http://workbox:3000/ and http://box.tail1234.ts.net:8700/docs/plan.md\n\
                   | page |\n|---|\n| branding/sample-brand-guide.html |\n| branding/northwind-logo.svg |\n\
                   Public: https://example.com/branding/pioneer.html";
        let got = m.mask(msg);
        assert!(got.contains("‹local›:9080/‹path›/‹file›.html and ‹local›:9080/‹path›/acme-logo.svg, ‹local›:3000/ and ‹local›:8700/‹path›/‹file 2›.md"), "{got}");
        assert!(got.contains("| ‹path›/‹file›.html |\n| ‹path›/acme-logo.svg |"), "{got}");
        assert!(got.contains("https://example.com/branding/pioneer.html"), "{got}");
        for gone in ["127.0.0.1", "localhost", "workbox", "tail1234", "sample-brand", "/branding/northwind", "| branding", "northwind"] {
            assert!(!got.contains(gone), "{gone} in {got}");
        }
    }

    /// Token numbers restart in each message or card: never a window-wide count.
    #[test]
    fn numbering_restarts_in_each_message() {
        let m = masker();
        let one = m.mask("/srv/a/x.md and /srv/a/y.md and /srv/a/x.md");
        assert_eq!(one, "‹path›/‹file›.md and ‹path›/‹file 2›.md and ‹path›/‹file›.md");
        let two = m.mask("/srv/a/z.md then mail a@example.com");
        assert_eq!(two, "‹path›/‹file›.md then mail ‹email›");
        // Within a message or card held as one scope, the count goes on; a new scope starts at 1.
        {
            let _card = m.enter(Some(7));
            assert_eq!(m.mask("/srv/b/p.md"), "‹path›/‹file›.md");
            assert_eq!(m.mask("/srv/b/q.md"), "‹path›/‹file 2›.md");
        }
        let _other = m.enter(Some(8));
        assert_eq!(m.mask("/srv/b/q.md"), "‹path›/‹file›.md");
    }

    #[test]
    fn a_path_shown_inside_its_folder() {
        let m = masker();
        // One message: tokens counted within it.
        let _s = m.enter(Some(1));
        assert_eq!(m.mask_rel("/home/alex/work/northwind-site", "src/main.rs", true), "‹path›/‹file›.rs");
        assert_eq!(m.mask_rel("/home/alex/work/northwind-site", "Cargo.toml", true), "‹file 2›.toml");
        assert_eq!(m.mask_rel("/home/alex/talent/riley-reel", "northwind/cut.mp4", true), "‹path›/‹file 3›.mp4");
        assert_eq!(m.mask_rel("/home/alex/work/northwind-site", "/home/alex/work/northwind-site/src/main.rs", true), "‹path›/acme-site/‹path›/‹file›.rs");
    }

    #[test]
    fn a_trees_names_read_by_the_rule() {
        let m = masker();
        // One message: tokens counted within it.
        let _s = m.enter(Some(1));
        assert_eq!(m.mask_name("/home/alex/work/northwind-site", false), "acme-site");
        assert_eq!(m.mask_name("/home/alex/work/northwind-site/src", false), "‹path›");
        assert_eq!(m.mask_name("/home/alex/work/northwind-site/src/main.rs", true), "‹file›.rs");
        assert_eq!(m.mask_name("/home/alex/work/northwind-site/src/lib.rs", true), "‹file 2›.rs");
        assert_eq!(m.mask_name("/home/alex/work/northwind-site/src/main.rs", true), "‹file›.rs");
        assert_eq!(m.mask_name("/home/alex/work/northwind-site/.env", true), ".env");
        assert_eq!(m.mask_name("/home/alex/talent/riley-reel/northwind-cut.mp4", true), "‹file 3›.mp4");
    }

    #[test]
    fn words_replacements_and_case() {
        let m = masker();
        // One message: tokens counted within it.
        let _s = m.enter(Some(1));
        assert_eq!(m.mask("Northwind's brief for NORTHWIND and northwind, not Northwinds"), "Acme's brief for ACME and acme, not Northwinds");
        assert_eq!(m.mask("ask Jordan Lee or jordan  lee"), "ask Sam or sam");
        assert_eq!(m.mask("Falcon and falcon"), "‹name› and ‹name›");
        // A private project's name reads ‹name›.
        assert_eq!(m.mask("see Talent — Riley"), "see ‹name 2›");
        assert_eq!(m.mask("the northwind-site folder"), "the acme-site folder");
    }

    #[test]
    fn shapes() {
        let m = masker();
        // One message: tokens counted within it.
        let _s = m.enter(Some(1));
        let key = "sk-test-0123456789abcdefABCDEF"; // gitleaks:allow (made-up value for the mask test)
        assert_eq!(m.mask(&format!("key {key} again {key}")), "key ‹key› again ‹key›");
        assert_eq!(m.mask("API_KEY=hunter2xyz"), "API_KEY=‹key 2›");
        assert_eq!(m.mask(r#"{"token": "abcd1234efgh"}"#), r#"{"token": "‹key 3›"}"#); // gitleaks:allow (made-up value for the mask test)
        assert_eq!(m.mask("Authorization: Bearer abc.def.ghi1234"), "Authorization: Bearer ‹key 4›");
        assert_eq!(m.mask("mail jordan@example.com or ops@northwind.example"), "mail ‹email› or ‹email 2›");
        assert_eq!(m.mask("call +1 555 010 0199 or (555) 010-0199"), "call ‹phone› or ‹phone 2›");
        assert_eq!(m.mask("at 192.168.1.2 and 127.0.0.1 and 0.0.0.0"), "at ‹ip› and 127.0.0.1 and 0.0.0.0");
        assert_eq!(m.mask("fe80::1ff:fe23:4567:890a here"), "‹ip 2› here");
        assert_eq!(m.mask("on workbox and box.tail1234.ts.net as alex"), "on ‹machine› and ‹machine 2› as ‹user›");
        assert_eq!(m.mask("https://admin:s3cret@example.com/x?token=abcdef123456"), "https://‹key 5›@example.com/x?token=‹key 6›"); // gitleaks:allow (made-up value for the mask test)
        assert_eq!(m.mask("http://admin:s3cret@192.168.1.2:8080/x?token=abcdef123457"), "‹local›:8080/‹path›?token=‹key 7›"); // gitleaks:allow (made-up value for the mask test)
        assert_eq!(m.mask("-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----"), "‹key 8›"); // gitleaks:allow (made-up value for the mask test)
        assert_eq!(m.mask("random Zx9Qp2Lm7Vb4Nc8Rt1Yh6Gk3Jd5 end"), "random ‹key 9› end");
        // Left alone: commit ids, checksums, ids of digits and dashes, times, dates, versions.
        for keep in ["commit 3a44971e8f0c2d1b9a7e6f5d4c3b2a1908f7e6d5", "id 2026-11-24-0001", "at 10:20:30 on 2026-11-24", "v1.2.3", "let token = parse(x);", "the_lists_defaults_are_the_apps_and_every"] {
            assert_eq!(m.mask(keep), keep, "{keep}");
        }
    }

    #[test]
    fn masked_text_reads_the_same_again() {
        let m = masker();
        let text = "Northwind at /home/alex/work/northwind-site/notes.md, sk-test-0123456789abcdefABCDEF, jordan@example.com, /srv/deploy/prod.env and /home/alex/work/northwind-site/.env, http://127.0.0.1:9080/branding/x.html, http://localhost:3000/, git remote -v 2>/dev/null, `shows/Nov20_2026/switcher-case/`";
        let once = m.mask(text).into_owned();
        assert_eq!(m.mask(&once), once);
    }

    #[test]
    fn off_costs_nothing_and_pieces_mark_tokens() {
        assert!(matches!(mask(None, "/home/alex/x.md"), Cow::Borrowed(_)));
        let m = masker();
        assert!(matches!(m.mask("nothing private here"), Cow::Borrowed(_)));
        let p = m.pieces("Northwind: jordan@example.com");
        assert_eq!(p, vec![Piece::Swap("Acme".into()), Piece::Text(": ".into()), Piece::Token("‹email›".into())]);
    }

    #[test]
    fn streaming_holds_the_unfinished_word() {
        assert_eq!(hold_unfinished("the key is sk-te"), "the key is ");
        assert_eq!(hold_unfinished("done.\n"), "done.\n");
        assert_eq!(hold_unfinished("half"), "");
    }

    #[test]
    fn private_of_reads_the_list_and_the_folders() {
        let riley = Project { id: "r".into(), name: "Riley".into(), folders: vec!["/w/riley".into()], chats: vec!["c1".into()], private: true, ..Default::default() };
        let open = Project { id: "o".into(), name: "Open".into(), folders: vec!["/w".into()], chats: vec!["c1".into(), "c2".into()], ..Default::default() };
        let ps = [riley, open];
        assert!(private_of(&ps, Some("c1"), &[]));
        assert!(private_of(&ps, Some("c3"), &["/w/riley/sub"]));
        assert!(!private_of(&ps, Some("c2"), &["/w/other"]));
        assert!(!private_of(&ps, None, &["/w"]));
        // A copy of one of its folders (a worktree beside it) belongs to it too.
        assert!(private_of(&ps, None, &["/w/riley-worktrees/cut"]));
    }
}
