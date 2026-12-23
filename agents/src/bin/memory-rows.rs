//! Each agent's saved chats in memory's one format, as its entry's reader gives them (group 5 of the standard-core
//! plan), for `checks/memory_readers_equal.py`. Read-only: it reads the folder it is given and writes only to stdout.
//!
//!   memory-rows <writer> <root> [--threads N]     every piece under <root>, one JSON line each: its path, how it
//!                                                 is read, and a digest of its document (or why it could not be read)
//!   memory-rows <writer> --one <path> [--parent <path>] [--side]
//!                                                 one piece's whole document, with its assets and cursor
//!
//! <writer> picks the agent whose entry declares a reader under that label; this names no agent.

use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use agent_slots::memory_rows::{self, Document, HistoryReader, Piece};

fn reader(writer: &str) -> &'static HistoryReader {
    agents::AGENTS
        .iter()
        .filter_map(|d| d.history_reader)
        .find(|r| r.writer == writer)
        .unwrap_or_else(|| panic!("no agent declares a history reader labelled {writer}"))
}

fn esc(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What the proof compares besides the document: the cursor hash and each message's assets.
fn extras(doc: &Document) -> String {
    let Document::Chat(c) = doc else { return "\"cursor\":null,\"assets\":[]".into() };
    let cursor = memory_rows::chain(&c.messages).pop().unwrap();
    let assets: Vec<String> = c
        .messages
        .iter()
        .enumerate()
        .flat_map(|(i, m)| {
            m.assets.iter().map(move |a| {
                format!("[{i},{},{},{},{}]", esc(&a.kind), esc(&a.mime), esc(&a.marker), esc(&memory_rows::sha256_hex(&a.data)))
            })
        })
        .collect();
    format!("\"cursor\":{},\"assets\":[{}]", esc(&cursor), assets.join(","))
}

fn line(r: &HistoryReader, piece: &Piece, whole: bool) -> String {
    let head = format!(
        "\"path\":{},\"parent\":{},\"side\":{}",
        esc(&piece.path.to_string_lossy()),
        piece.parent.as_ref().map(|p| esc(&p.to_string_lossy())).unwrap_or_else(|| "null".into()),
        piece.side
    );
    match (r.read)(piece) {
        Err(e) => format!("{{{head},\"error\":{}}}", esc(&e)),
        Ok(None) => format!("{{{head},\"never\":true}}"),
        Ok(Some(doc)) => {
            let text = doc.to_line();
            let body = if whole { format!("\"doc\":{text}") } else { format!("\"doc_sha\":{}", esc(&memory_rows::sha256_hex(text.as_bytes()))) };
            format!("{{{head},{body},{}}}", extras(&doc))
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = reader(args.first().expect("usage: memory-rows <writer> <root> | <writer> --one <path>"));
    if args.get(1).map(String::as_str) == Some("--one") {
        let path = PathBuf::from(&args[2]);
        let parent = args.iter().position(|a| a == "--parent").map(|i| PathBuf::from(&args[i + 1]));
        let side = args.iter().any(|a| a == "--side");
        println!("{}", line(r, &Piece { path, parent, side }, true));
        return;
    }
    let root = PathBuf::from(&args[1]);
    let threads: usize = args.iter().position(|a| a == "--threads").map(|i| args[i + 1].parse().unwrap()).unwrap_or(6);
    let pieces = (r.pieces)(&root);
    let next = AtomicUsize::new(0);
    let out: Mutex<Vec<Option<String>>> = Mutex::new(vec![None; pieces.len()]);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(piece) = pieces.get(i) else { break };
                    let l = line(r, piece, false);
                    out.lock().unwrap()[i] = Some(l);
                }
            });
        }
    });
    for l in out.into_inner().unwrap().into_iter().flatten() {
        println!("{l}");
    }
}
