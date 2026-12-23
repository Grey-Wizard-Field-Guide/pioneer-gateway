//! Memory's one format, and the parts every agent's reader of its own saved chats shares (standard-core
//! group 5, step 1; the design rule,: "Read from disk, but
//! make the read come from the agent generalization exception versus DT").
//!
//! An agent whose saved chats memory reads declares a [`HistoryReader`] on its entry ([`crate::AgentDef::history_reader`]):
//! where its saved chats are, every piece under there, and one piece as a [`Document`], memory's one format. The
//! shared code calls whatever the entry declares and never names an agent. What this module holds is what `dt`'s
//! readers share (`dt/hosts/_parts.py`, the JSON that `dt` reads and writes, `dt/chain.py`), reproduced exactly: a
//! document here equals the rows `dt` builds today, byte for byte (`checks/memory_readers_equal.py`).
//!
//! Exactness is the point, so the JSON here is Python's: a line is read as `json.loads` reads it (insertion order, a
//! repeated key's last value in its first place, `NaN`/`Infinity`, integers kept as written) and written back as
//! `json.dumps(…, ensure_ascii=False)` writes it (`", "` and `": "`, Python's float repr); whitespace and slicing are
//! Python's too (`str.strip`, code points).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use sha2::Digest as _;

use crate::Home;

/// What an agent declares to have its saved chats read for memory ([`crate::AgentDef::history_reader`]).
#[derive(Clone, Copy)]
pub struct HistoryReader {
    /// The label its documents go under (`dt`'s writer).
    pub writer: &'static str,
    /// The folder its saved chats are in, from the home. `None`: it has none here.
    pub root: fn(&Home) -> Option<PathBuf>,
    /// Every piece under that folder: each conversation, each child (a sub-agent of any kind, a spawned thread) and
    /// each side file. Never one memory never takes (a Codex guardian thread).
    pub pieces: fn(&Path) -> Vec<Piece>,
    /// One piece in memory's one format. `Ok(None)`: a piece memory never takes, found only when the file is read.
    /// `Err`: the file cannot be read (as `dt` would fail it), with the reason.
    pub read: fn(&Piece) -> Result<Option<Document>, String>,
}

/// One thing memory keeps as a session.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Piece {
    pub path: PathBuf,
    /// A child's session transcript (which may be gone from disk: its id needs only its name).
    pub parent: Option<PathBuf>,
    /// A side file: stored raw, its bytes read by memory itself.
    pub side: bool,
}

/// One piece in memory's one format.
#[derive(Debug, Clone, PartialEq)]
pub enum Document {
    Chat(Chat),
    /// A side file: memory reads its bytes itself.
    SideFile { id: String, writer: String, parent: String, path: PathBuf },
}

/// A transcript's envelope and its messages.
#[derive(Debug, Clone, PartialEq)]
pub struct Chat {
    pub id: String,
    pub writer: String,
    /// conversation | sub-agent | compaction | side-question | workflow | spawned-thread | sdk-run | nothing-said
    pub kind: String,
    pub parent: String,
    pub title: String,
    pub project: String,
    pub created: String,
    /// The conversation a fork the person made was forked from; "" when none.
    pub forked_from: String,
    pub messages: Vec<Message>,
}

/// One message, in order (its place is its `seq`).
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub role: String,
    pub kind: String,
    pub text: String,
    pub ts: String,
    /// The bytes its text names by marker (`[image sha256:…]`), in the order they were found.
    pub assets: Vec<Asset>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Asset {
    pub data: Vec<u8>,
    pub kind: String,
    pub mime: String,
    pub marker: String,
}

/// The kinds of a child: it is a sub-agent in memory's envelope (`is_subagent`).
pub const CHILD_KINDS: &[&str] = &["sub-agent", "compaction", "side-question", "workflow", "spawned-thread"];

impl Document {
    pub fn id(&self) -> &str {
        match self {
            Document::Chat(c) => &c.id,
            Document::SideFile { id, .. } => id,
        }
    }

    /// The document as memory takes it: `{"id","writer","kind","parent","title","project","created","forked_from",
    /// "messages":[{"role","kind","text","ts","assets":[{"marker","kind","mime","data_b64"}]}]}`, or `{"id","writer","kind":"side-file","parent","path"}`.
    pub fn to_json(&self) -> serde_json::Value {
        match self {
            // Keys written in sorted order, so the line is canonical whether or not serde_json keeps insertion order.
            Document::Chat(c) => serde_json::json!({
                "created": c.created, "forked_from": c.forked_from, "id": c.id, "kind": c.kind,
                "messages": c.messages.iter().map(|m| serde_json::json!({
                    // The bytes its markers name travel inline (memory's answer): dt checks each against its marker.
                    "assets": m.assets.iter().map(|a| serde_json::json!({
                        "data_b64": base64::engine::general_purpose::STANDARD.encode(&a.data), "kind": a.kind, "marker": a.marker, "mime": a.mime,
                    })).collect::<Vec<_>>(),
                    "kind": m.kind, "role": m.role, "text": m.text, "ts": m.ts,
                })).collect::<Vec<_>>(),
                "parent": c.parent, "project": c.project, "title": c.title, "writer": c.writer,
            }),
            Document::SideFile { id, writer, parent, path } => serde_json::json!({
                "id": id, "kind": "side-file", "parent": parent, "path": path.to_string_lossy(), "writer": writer,
            }),
        }
    }

    /// The same, as one canonical line (keys sorted, no spaces): Python's `json.dumps(…, ensure_ascii=False,
    /// sort_keys=True, separators=(",", ":"))`.
    pub fn to_line(&self) -> String {
        serde_json::to_string(&self.to_json()).expect("a document is plain JSON")
    }
}

// ---- the running hash (dt/chain.py) -------------------------------------------------------------------------------

/// `dt`'s running hash over the messages: `[h0, h1, …]`, `h0` the hash of nothing; the last is the cursor's.
pub fn chain(messages: &[Message]) -> Vec<String> {
    let mut out = vec![hex(&sha2::Sha256::digest(b""))];
    for m in messages {
        let payload = format!("{}\x1f{}\x1f{}\x1f{}", out.last().unwrap(), m.role, m.kind, m.text);
        out.push(hex(&sha2::Sha256::digest(payload.as_bytes())));
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&sha2::Sha256::digest(data))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[(b >> 4) as usize] as char);
        s.push(DIGITS[(b & 15) as usize] as char);
    }
    s
}

// ---- Python's JSON values -----------------------------------------------------------------------------------------

/// A JSON value as Python's `json.loads` gives it.
#[derive(Debug, Clone, PartialEq)]
pub enum Py {
    None,
    Bool(bool),
    /// As written (`-0` read as `0`).
    Int(String),
    Float(f64),
    Str(String),
    List(Vec<Py>),
    /// Insertion order; a repeated key keeps its first place and its last value.
    Dict(Vec<(String, Py)>),
}

impl Py {
    /// `d.get(key)` on a dict: `None` when it is not a dict or the key is absent.
    pub fn get(&self, key: &str) -> Option<&Py> {
        match self {
            Py::Dict(items) => items.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    pub fn has(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Py::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn is(&self, s: &str) -> bool {
        self.as_str() == Some(s)
    }

    pub fn is_dict(&self) -> bool {
        matches!(self, Py::Dict(_))
    }

    /// Python's truth.
    pub fn truthy(&self) -> bool {
        match self {
            Py::None => false,
            Py::Bool(b) => *b,
            Py::Int(s) => s != "0",
            Py::Float(f) => *f != 0.0,
            Py::Str(s) => !s.is_empty(),
            Py::List(l) => !l.is_empty(),
            Py::Dict(d) => !d.is_empty(),
        }
    }

    /// `for p in value`: a list's items, a string's characters, a dict's keys; anything else is not iterable.
    pub fn iter_py(&self) -> Result<Vec<Py>, String> {
        match self {
            Py::List(l) => Ok(l.clone()),
            Py::Str(s) => Ok(s.chars().map(|c| Py::Str(c.to_string())).collect()),
            Py::Dict(d) => Ok(d.iter().map(|(k, _)| Py::Str(k.clone())).collect()),
            other => Err(format!("{} is not iterable", type_name(other))),
        }
    }

    /// `str(value)` as an f-string formats it.
    pub fn py_str(&self) -> Result<String, String> {
        match self {
            Py::None => Ok("None".into()),
            Py::Bool(b) => Ok(if *b { "True" } else { "False" }.into()),
            Py::Int(s) => Ok(s.clone()),
            Py::Float(f) => Ok(float_repr(*f, false)),
            Py::Str(s) => Ok(s.clone()),
            other => Err(format!("str() of a {} is not reproduced", type_name(other))),
        }
    }
}

pub fn type_name(v: &Py) -> &'static str {
    match v {
        Py::None => "NoneType",
        Py::Bool(_) => "bool",
        Py::Int(_) => "int",
        Py::Float(_) => "float",
        Py::Str(_) => "str",
        Py::List(_) => "list",
        Py::Dict(_) => "dict",
    }
}

/// `d.get(key, default)`: the dict's value when the key is there (whatever it is), else the default. A value that is
/// not a dict has no `.get` (Python's AttributeError).
pub fn get_or<'a>(d: &'a Py, key: &str, default: &'a Py) -> Result<&'a Py, String> {
    match d {
        Py::Dict(_) => Ok(d.get(key).unwrap_or(default)),
        other => Err(format!("'{}' object has no attribute 'get'", type_name(other))),
    }
}

/// Python's `str.isspace` for one character.
pub fn py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// `not s.strip()`.
pub fn py_blank(s: &str) -> bool {
    s.chars().all(py_space)
}

/// `s[:n]`, in code points.
pub fn py_prefix(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

// ---- json.loads ---------------------------------------------------------------------------------------------------

/// `json.loads(text)`.
pub fn loads(text: &str) -> Result<Py, String> {
    let mut p = Parser { s: text.as_bytes(), i: 0, text };
    p.ws();
    let v = p.value()?;
    p.ws();
    if p.i != p.s.len() {
        return Err(format!("Extra data at char {}", p.i));
    }
    Ok(v)
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    text: &'a str,
}

impl Parser<'_> {
    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    fn err<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("{what} at byte {}", self.i))
    }

    fn lit(&mut self, word: &str, v: Py) -> Result<Py, String> {
        if self.s[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            Ok(v)
        } else {
            self.err("Expecting value")
        }
    }

    fn value(&mut self) -> Result<Py, String> {
        let Some(&c) = self.s.get(self.i) else { return self.err("Expecting value") };
        match c {
            b'{' => self.object(),
            b'[' => self.array(),
            b'"' => Ok(Py::Str(self.string()?)),
            b'n' => self.lit("null", Py::None),
            b't' => self.lit("true", Py::Bool(true)),
            b'f' => self.lit("false", Py::Bool(false)),
            b'N' => self.lit("NaN", Py::Float(f64::NAN)),
            b'I' => self.lit("Infinity", Py::Float(f64::INFINITY)),
            b'-' if self.s[self.i..].starts_with(b"-Infinity") => self.lit("-Infinity", Py::Float(f64::NEG_INFINITY)),
            b'-' | b'0'..=b'9' => self.number(),
            _ => self.err("Expecting value"),
        }
    }

    fn number(&mut self) -> Result<Py, String> {
        let start = self.i;
        if self.s[self.i] == b'-' {
            self.i += 1;
        }
        let digits = |p: &mut Self| {
            let b = p.i;
            while p.i < p.s.len() && p.s[p.i].is_ascii_digit() {
                p.i += 1;
            }
            p.i - b
        };
        match self.s.get(self.i) {
            Some(b'0') => self.i += 1,
            Some(b'1'..=b'9') => {
                digits(self);
            }
            _ => return self.err("Expecting value"),
        }
        let int_end = self.i;
        let mut float = false;
        if self.s.get(self.i) == Some(&b'.') {
            let save = self.i;
            self.i += 1;
            if digits(self) == 0 {
                self.i = save;
            } else {
                float = true;
            }
        }
        if matches!(self.s.get(self.i), Some(b'e' | b'E')) {
            let save = self.i;
            self.i += 1;
            if matches!(self.s.get(self.i), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if digits(self) == 0 {
                self.i = save;
            } else {
                float = true;
            }
        }
        let written = &self.text[start..self.i];
        if float {
            Ok(Py::Float(written.parse::<f64>().map_err(|e| e.to_string())?))
        } else {
            let _ = int_end;
            Ok(Py::Int(if written == "-0" { "0".into() } else { written.into() }))
        }
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let h = self.s.get(self.i..self.i + 4).ok_or_else(|| format!("Invalid \\uXXXX escape at byte {}", self.i))?;
        let h = std::str::from_utf8(h).map_err(|e| e.to_string())?;
        let v = u32::from_str_radix(h, 16).map_err(|_| format!("Invalid \\uXXXX escape at byte {}", self.i))?;
        if !h.bytes().all(|b| b.is_ascii_hexdigit()) {
            return self.err("Invalid \\uXXXX escape");
        }
        self.i += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, String> {
        self.i += 1;
        let mut out = String::new();
        loop {
            let start = self.i;
            while self.i < self.s.len() && self.s[self.i] != b'"' && self.s[self.i] != b'\\' && self.s[self.i] >= 0x20 {
                self.i += 1;
            }
            out.push_str(&self.text[start..self.i]);
            match self.s.get(self.i) {
                None => return self.err("Unterminated string"),
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.i += 1;
                    let Some(&e) = self.s.get(self.i) else { return self.err("Unterminated string") };
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\x08'),
                        b'f' => out.push('\x0c'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let u = self.hex4()?;
                            if (0xd800..0xdc00).contains(&u) && self.s[self.i..].starts_with(b"\\u") {
                                let save = self.i;
                                self.i += 2;
                                let lo = self.hex4()?;
                                if (0xdc00..0xe000).contains(&lo) {
                                    out.push(char::from_u32(0x10000 + ((u - 0xd800) << 10) + (lo - 0xdc00)).unwrap());
                                    continue;
                                }
                                self.i = save;
                            }
                            match char::from_u32(u) {
                                Some(c) => out.push(c),
                                // Python keeps a lone surrogate in its string; a Rust string cannot hold one.
                                None => return self.err("lone surrogate in a string"),
                            }
                        }
                        _ => return self.err("Invalid \\escape"),
                    }
                }
                Some(_) => return self.err("Invalid control character"),
            }
        }
    }

    fn array(&mut self) -> Result<Py, String> {
        self.i += 1;
        let mut out = Vec::new();
        self.ws();
        if self.s.get(self.i) == Some(&b']') {
            self.i += 1;
            return Ok(Py::List(out));
        }
        loop {
            self.ws();
            out.push(self.value()?);
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b']') => {
                    self.i += 1;
                    return Ok(Py::List(out));
                }
                _ => return self.err("Expecting ',' delimiter"),
            }
        }
    }

    fn object(&mut self) -> Result<Py, String> {
        self.i += 1;
        let mut items: Vec<(String, Py)> = Vec::new();
        let mut index: Option<HashMap<String, usize>> = None;
        self.ws();
        if self.s.get(self.i) == Some(&b'}') {
            self.i += 1;
            return Ok(Py::Dict(items));
        }
        loop {
            self.ws();
            if self.s.get(self.i) != Some(&b'"') {
                return self.err("Expecting property name enclosed in double quotes");
            }
            let key = self.string()?;
            self.ws();
            if self.s.get(self.i) != Some(&b':') {
                return self.err("Expecting ':' delimiter");
            }
            self.i += 1;
            self.ws();
            let v = self.value()?;
            if items.len() >= 16 && index.is_none() {
                index = Some(items.iter().enumerate().map(|(i, (k, _))| (k.clone(), i)).collect());
            }
            let at = match &index {
                Some(ix) => ix.get(&key).copied(),
                None => items.iter().position(|(k, _)| *k == key),
            };
            match at {
                Some(i) => items[i].1 = v,
                None => {
                    if let Some(ix) = index.as_mut() {
                        ix.insert(key.clone(), items.len());
                    }
                    items.push((key, v));
                }
            }
            self.ws();
            match self.s.get(self.i) {
                Some(b',') => self.i += 1,
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Py::Dict(items));
                }
                _ => return self.err("Expecting ',' delimiter"),
            }
        }
    }
}

// ---- json.dumps ---------------------------------------------------------------------------------------------------

/// `json.dumps(value, ensure_ascii=False)`.
pub fn dumps(v: &Py) -> String {
    let mut out = String::new();
    write_py(v, &mut out);
    out
}

fn write_py(v: &Py, out: &mut String) {
    match v {
        Py::None => out.push_str("null"),
        Py::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Py::Int(s) => out.push_str(s),
        Py::Float(f) => out.push_str(&float_repr(*f, true)),
        Py::Str(s) => write_str(s, out),
        Py::List(l) => {
            out.push('[');
            for (i, x) in l.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_py(x, out);
            }
            out.push(']');
        }
        Py::Dict(d) => {
            out.push('{');
            for (i, (k, x)) in d.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                write_str(k, out);
                out.push_str(": ");
                write_py(x, out);
            }
            out.push('}');
        }
    }
}

fn write_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Python's `repr(float)`; in JSON, the non-finite as `NaN`/`Infinity`.
pub fn float_repr(f: f64, json: bool) -> String {
    if f.is_nan() {
        return if json { "NaN" } else { "nan" }.into();
    }
    if f.is_infinite() {
        return match (json, f > 0.0) {
            (true, true) => "Infinity",
            (true, false) => "-Infinity",
            (false, true) => "inf",
            (false, false) => "-inf",
        }
        .into();
    }
    if f == 0.0 {
        return if f.is_sign_negative() { "-0.0" } else { "0.0" }.into();
    }
    let e = format!("{:e}", f.abs());
    let (mantissa, exp) = e.split_once('e').unwrap();
    let exp: i32 = exp.parse().unwrap();
    let digits: String = mantissa.chars().filter(|c| c.is_ascii_digit()).collect();
    let sign = if f < 0.0 { "-" } else { "" };
    let decpt = exp + 1;
    if decpt > -4 && decpt <= 16 {
        let n = digits.len() as i32;
        let body = if decpt <= 0 {
            format!("0.{}{}", "0".repeat((-decpt) as usize), digits)
        } else if decpt >= n {
            format!("{}{}.0", digits, "0".repeat((decpt - n) as usize))
        } else {
            format!("{}.{}", &digits[..decpt as usize], &digits[decpt as usize..])
        };
        format!("{sign}{body}")
    } else {
        let rest = if digits.len() > 1 { format!(".{}", &digits[1..]) } else { String::new() };
        let es = if exp < 0 { "-" } else { "+" };
        format!("{sign}{}{rest}e{es}{:02}", &digits[..1], exp.abs())
    }
}

// ---- reading a transcript (dt/hosts/_parts.py read_events) --------------------------------------------------------

/// A file's text as Python's `read_text` gives it: UTF-8, newlines made `\n` (`\r\n` and `\r` both).
pub fn read_text(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let text = String::from_utf8(bytes).map_err(|e| format!("not UTF-8 at byte {}", e.utf8_error().valid_up_to()))?;
    Ok(universal_newlines(text))
}

pub fn universal_newlines(text: String) -> String {
    if text.contains('\r') { text.replace("\r\n", "\n").replace('\r', "\n") } else { text }
}

/// A JSON-lines transcript's events, one per line, as `dt` reads them: split on `\n` only; a last line with no
/// newline after it that is not JSON yet is left for next time; any other line that is not a JSON object makes the
/// file unreadable, with the line named.
pub fn read_events(path: &Path) -> Result<Vec<Py>, String> {
    let text = read_text(path)?;
    let lines: Vec<&str> = text.split('\n').collect();
    let complete = text.ends_with('\n');
    let mut events = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if py_blank(line) {
            continue;
        }
        match loads(line) {
            Ok(v @ Py::Dict(_)) => events.push(v),
            Ok(_) => return Err(format!("line {} is JSON but not an object", i + 1)),
            Err(e) => {
                if i == lines.len() - 1 && !complete {
                    break;
                }
                return Err(format!("line {} is not JSON ({e})", i + 1));
            }
        }
    }
    Ok(events)
}

// ---- embedded bytes (dt/hosts/_parts.py) --------------------------------------------------------------------------

const IMAGE_TYPES: &[&str] = &["image", "input_image", "output_image"];

/// The bytes found while rendering one message, kept until the message takes those its text names.
#[derive(Default)]
pub struct Parts {
    assets: Vec<Asset>,
}

static NONE: Py = Py::None;
static EMPTY_DICT: Py = Py::Dict(Vec::new());

fn b64(data: &[u8]) -> Result<Vec<u8>, String> {
    const STRICT: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::RequireCanonical),
    );
    STRICT.decode(data).map_err(|e| format!("asset data is not base64 ({e})"))
}

/// `urllib.parse.unquote_to_bytes`.
fn unquote_to_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() && b[i + 1].is_ascii_hexdigit() && b[i + 2].is_ascii_hexdigit() {
            out.push(u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap(), 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

impl Parts {
    /// A marker for embedded bytes (an image, a document, a `data:` URL), the bytes kept; `None` when there are none.
    pub fn byte_marker(&mut self, value: &Py) -> Result<Option<String>, String> {
        let mut kind: Option<String> = None;
        let mut mime = "application/octet-stream".to_string();
        let mut encoded: Option<&Py> = None;
        match value {
            Py::Str(s) if s.starts_with("data:") => encoded = Some(value),
            Py::Dict(_) => {
                let typ = match value.get("type") {
                    None => "unknown",
                    Some(Py::Str(t)) => t.as_str(),
                    Some(_) => "unknown",
                };
                let source = match value.get("source") {
                    Some(s @ Py::Dict(_)) => s,
                    _ => &EMPTY_DICT,
                };
                if IMAGE_TYPES.contains(&typ) || typ == "document" || source.has("data") {
                    kind = Some(if IMAGE_TYPES.contains(&typ) { "image".into() } else { typ.into() });
                    let m = match value.get("media_type") {
                        Some(m) => m,
                        None => source.get("media_type").unwrap_or(&NONE),
                    };
                    if m.truthy() {
                        mime = m.as_str().ok_or("a media_type that is not a string is not reproduced")?.to_string();
                    }
                    let e = match source.get("data") {
                        Some(d) => d,
                        None => value.get("data").unwrap_or(&NONE),
                    };
                    if *e == Py::None && (source.has("data") || value.has("data")) {
                        return Err("asset data must be a base64 string or data URL".into());
                    }
                    if *e == Py::None {
                        let mut u = match value.get("image_url") {
                            Some(u) => u,
                            None => match value.get("url") {
                                Some(u) => u,
                                None => source.get("url").unwrap_or(&NONE),
                            },
                        };
                        if u.is_dict() {
                            u = u.get("url").unwrap_or(&NONE);
                        }
                        match u {
                            Py::Str(s) if s.starts_with("data:") => encoded = Some(u),
                            _ => return Ok(None),
                        }
                    } else {
                        encoded = Some(e);
                    }
                }
            }
            _ => {}
        }
        let Some(encoded) = encoded else { return Ok(None) };
        let Py::Str(encoded) = encoded else { return Err("asset data must be a base64 string or data URL".into()) };
        let data = if let Some(rest) = encoded.strip_prefix("data:") {
            let Some((header, payload)) = rest.split_once(',') else { return Err("asset data URL has no comma".into()) };
            let fields: Vec<&str> = header.split(';').collect();
            if !fields[0].is_empty() {
                mime = fields[0].to_string();
            }
            let decoded = unquote_to_bytes(payload);
            let data = if fields[1..].contains(&"base64") { b64(&decoded)? } else { decoded };
            if kind.is_none() {
                kind = Some(if mime.starts_with("image/") {
                    "image".into()
                } else if mime == "application/pdf" {
                    "document".into()
                } else if let Some((head, _)) = mime.split_once('/') {
                    head.into()
                } else {
                    "unknown".into()
                });
            }
            data
        } else {
            if !encoded.is_ascii() {
                return Err("string argument should contain only ASCII characters".into());
            }
            b64(encoded.as_bytes())?
        };
        let kind = kind.unwrap_or_else(|| "unknown".into());
        let marker = format!("[{kind} sha256:{}]", sha256_hex(&data));
        self.assets.push(Asset { data, kind, mime, marker: marker.clone() });
        Ok(Some(marker))
    }

    /// The value with every embedded byte replaced by its marker.
    pub fn without_bytes(&mut self, value: &Py) -> Result<Py, String> {
        if let Some(marker) = self.byte_marker(value)? {
            return Ok(Py::Str(marker));
        }
        Ok(match value {
            Py::List(l) => Py::List(l.iter().map(|x| self.without_bytes(x)).collect::<Result<_, _>>()?),
            Py::Dict(d) => Py::Dict(d.iter().map(|(k, x)| Ok((k.clone(), self.without_bytes(x)?))).collect::<Result<_, String>>()?),
            other => other.clone(),
        })
    }

    /// The value as text: its marker when it is embedded bytes itself, else its JSON with markers in it.
    pub fn dump(&mut self, value: &Py) -> Result<String, String> {
        let cleaned = self.without_bytes(value)?;
        if let Py::Str(c) = &cleaned
            && *value != cleaned
        {
            return Ok(c.clone());
        }
        Ok(dumps(&cleaned))
    }

    /// The bytes this text names; every other kept byte is dropped.
    pub fn take(&mut self, text: &str) -> Vec<Asset> {
        std::mem::take(&mut self.assets).into_iter().filter(|a| text.contains(&a.marker)).collect()
    }
}

/// A transcript's messages being built, in order (`dt`'s `emit`).
#[derive(Default)]
pub struct Messages {
    pub parts: Parts,
    pub out: Vec<Message>,
}

impl Messages {
    /// One rendered message: kept when it says anything (or `allow_empty`), with the bytes it names. `kind` and `ts`
    /// must be strings when it is kept (Python's row validation).
    pub fn emit(&mut self, role: &str, kind: &Py, text: String, ts: &Py, allow_empty: bool) -> Result<(), String> {
        let assets = self.parts.take(&text);
        if !py_blank(&text) || allow_empty {
            let kind = kind.as_str().ok_or_else(|| format!("a row's kind must be a string, not {}", type_name(kind)))?;
            let ts = ts.as_str().ok_or_else(|| format!("a row's ts must be a string, not {}", type_name(ts)))?;
            self.out.push(Message { role: role.into(), kind: kind.into(), text, ts: ts.into(), assets });
        }
        Ok(())
    }

    pub fn emit_s(&mut self, role: &str, kind: &str, text: String, ts: &Py, allow_empty: bool) -> Result<(), String> {
        self.emit(role, &Py::Str(kind.into()), text, ts, allow_empty)
    }
}

/// The earliest timestamp among the messages that have one ("" when none).
pub fn created(messages: &[Message]) -> String {
    messages.iter().map(|m| m.ts.as_str()).filter(|t| !t.is_empty()).min().unwrap_or("").to_string()
}

/// A session id memory accepts: non-empty, no quote character.
pub fn check_id(id: &str) -> Result<(), String> {
    if id.is_empty() || id.contains('"') || id.contains('\'') {
        return Err("session id must be non-empty and carry no quote character".into());
    }
    Ok(())
}

// ---- paths as Python's pathlib names them -------------------------------------------------------------------------

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// `PurePath.suffix`'s split of a name: (stem, suffix).
fn split_suffix(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => (&name[..i], &name[i..]),
        _ => (name, ""),
    }
}

/// `PurePath.stem`.
pub fn py_stem(p: &Path) -> String {
    let n = name_of(p);
    split_suffix(&n).0.to_string()
}

/// `PurePath.with_suffix(suffix)`.
pub fn py_with_suffix(p: &Path, suffix: &str) -> PathBuf {
    let n = name_of(p);
    p.with_file_name(format!("{}{}", split_suffix(&n).0, suffix))
}

/// `sorted(p for p in folder.glob("**/*") if p.is_file())`, keeping names `keep` accepts: symlinked folders are not
/// entered, symlinked files are kept.
pub fn files_under(folder: &Path, keep: &dyn Fn(&str) -> bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !folder.is_dir() {
        return out;
    }
    let mut stack = vec![folder.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                stack.push(path.clone());
            }
            if keep(&name_of(&path)) && path.is_file() {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Every path below `folder` (folders not followed through symlinks), sorted: `folder.rglob("*")`.
pub fn all_under(folder: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![folder.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let path = e.path();
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                stack.push(path.clone());
            }
            out.push(path);
        }
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dumps_is_pythons() {
        let v = loads(r#"{"a": 1.0, "b": [1e-05, 1e16, 123.456, -0, 1E2, 0.0001], "a": "xé\n", "c": null, "d": true}"#).unwrap();
        assert_eq!(dumps(&v), "{\"a\": \"x\u{e9}\\n\", \"b\": [1e-05, 1e+16, 123.456, 0, 100.0, 0.0001], \"c\": null, \"d\": true}");
        assert_eq!(float_repr(1234567890123456.0, true), "1234567890123456.0");
        assert_eq!(float_repr(0.1 + 0.2, true), "0.30000000000000004");
        assert_eq!(float_repr(1.5e-7, true), "1.5e-07");
    }

    #[test]
    fn a_data_url_becomes_a_marker() {
        let mut parts = Parts::default();
        let m = parts.byte_marker(&Py::Str("data:image/png;base64,QUJD".into())).unwrap().unwrap();
        assert_eq!(m, format!("[image sha256:{}]", sha256_hex(b"ABC")));
        assert!(parts.byte_marker(&Py::Str("data:image/png;base64,QUJ".into())).is_err());
        assert_eq!(parts.take(&format!("see {m}")).len(), 1);
    }

    #[test]
    fn whitespace_and_slices_are_pythons() {
        assert!(py_blank(" \x1c\u{3000}\n"));
        assert!(!py_blank("\u{200b}"));
        assert_eq!(py_prefix("héllo", 2), "hé");
        assert_eq!(py_stem(Path::new("/a/b.c.jsonl")), "b.c");
        assert_eq!(py_with_suffix(Path::new("/a/uuid"), ".jsonl"), PathBuf::from("/a/uuid.jsonl"));
    }
}
