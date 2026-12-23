//! A chat's icon: one emoji, or a picture of the person's own, that
//! stands for the agent they are talking to and its job. It sits in the message box's upper-left corner.
//! The person chooses it; nothing gives one automatically.
//!
//! The emoji are the Unicode Consortium's list (`emoji-test.txt`, fully-qualified emoji), bundled as
//! `data/emoji.tsv` (made by `data/make_emoji.py`): what the picker's grid holds, its groups, and the
//! names its search matches. How an emoji looks is the system's colour emoji font's.

use serde::{Deserialize, Serialize};

/// A picture's long side at most, in pixels: shrunk in the page before it is sent, never enlarged, kept
/// whole (cropped to a square only when shown).
pub const ICON_MAX_SIDE: u32 = 256;

/// A chat's icon as kept in its entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Icon {
    /// One emoji, as the bundled list has it.
    Emoji(String),
    /// A picture kept with the chat by the Gateway Service, as pasted pictures are:
    /// `<chat>/<sha256>.<ext>` under its images folder, served at `/images/<chat>/<file>`.
    Picture(String),
}

impl Icon {
    /// What the memory is to keep beside the chat's name (the memory session's shape): an emoji
    /// as its text, a picture as `asset:<sha256>` (the picture sent as an asset first).
    pub fn memory_value(&self) -> String {
        match self {
            Icon::Emoji(e) => e.clone(),
            Icon::Picture(f) => format!("asset:{}", picture_sha(f).unwrap_or_default()),
        }
    }
}

/// A kept picture's sha256, from its file name.
pub fn picture_sha(file: &str) -> Option<&str> {
    let name = file.rsplit('/').next()?;
    let sha = name.split('.').next()?;
    (sha.len() == 64 && sha.chars().all(|c| c.is_ascii_hexdigit())).then_some(sha)
}

/// An icon as the page sends it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum IconInput {
    Emoji(String),
    /// A picture's bytes (base64) and type, shrunk in the page.
    #[serde(rename_all = "camelCase")]
    Picture { mime: String, data: String },
}

/// The bundled list: (group, emoji, name), in the Consortium's order.
const LIST: &str = include_str!("../data/emoji.tsv");

/// The groups, in order, as the picker's group row shows them.
pub const GROUPS: [&str; 9] = ["Smileys", "People", "Animals", "Food", "Travel", "Activities", "Objects", "Symbols", "Flags"];

/// Every emoji of the list: (group, emoji, name).
pub fn all() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    LIST.lines().filter(|l| !l.starts_with('#')).filter_map(|l| {
        let mut p = l.splitn(3, '\t');
        Some((p.next()?, p.next()?, p.next()?))
    })
}

/// The list's Unicode version ("17.0").
pub fn version() -> &'static str {
    LIST.lines().find_map(|l| l.strip_prefix("# Version: ")).unwrap_or("")
}

/// The emoji whose name holds every word of the query (any case), best first: a name that starts with
/// the query, then one with a word starting with it, then the rest, each in the list's order.
pub fn search(query: &str) -> Vec<(&'static str, &'static str)> {
    let q = query.trim().to_lowercase();
    let words: Vec<&str> = q.split_whitespace().collect();
    if words.is_empty() {
        return vec![];
    }
    let mut hits: Vec<(u8, (&str, &str))> = all()
        .filter(|(_, _, n)| words.iter().all(|w| n.contains(w)))
        .map(|(_, e, n)| {
            let rank = if n.starts_with(&q) {
                0
            } else if n.split(|c: char| c == ' ' || c == '-' || c == ':').any(|w| w.starts_with(words[0])) {
                1
            } else {
                2
            };
            (rank, (e, n))
        })
        .collect();
    hits.sort_by_key(|h| h.0);
    hits.into_iter().map(|h| h.1).collect()
}

/// `text` as one emoji of the list (trimmed; one typed without its variation selector is taken as the
/// list's fully-qualified form), or `None`.
pub fn one_emoji(text: &str) -> Option<&'static str> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let bare = |s: &str| s.replace('\u{fe0f}', "");
    let tb = bare(t);
    all().map(|(_, e, _)| e).find(|e| *e == t).or_else(|| all().map(|(_, e, _)| e).find(|e| bare(e) == tb))
}

/// An emoji's name in the list.
pub fn name_of(emoji: &str) -> Option<&'static str> {
    all().find(|(_, e, _)| *e == emoji).map(|(_, _, n)| n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_the_consortiums_fully_qualified_emoji_in_nine_groups() {
        assert!(!version().is_empty());
        let n = all().count();
        assert!(n > 3500, "{n}");
        let groups: std::collections::BTreeSet<&str> = all().map(|g| g.0).collect();
        assert_eq!(groups.len(), 9);
        assert!(GROUPS.iter().all(|g| groups.contains(g)));
        assert_eq!(all().next().map(|g| g.1), Some("😀"));
    }

    #[test]
    fn search_finds_by_name_and_one_emoji_is_taken_as_typed_or_pasted() {
        assert_eq!(search("robot").first().map(|h| h.0), Some("🤖"));
        assert_eq!(search("LADY beetle").first().map(|h| h.0), Some("🐞"));
        assert!(search("  ").is_empty());
        assert!(search("zzqx").is_empty());
        assert_eq!(one_emoji(" 🤖 "), Some("🤖"));
        assert_eq!(one_emoji("👩🏽‍💻"), Some("👩🏽‍💻"));
        // Without its variation selector: the list's form.
        assert_eq!(one_emoji("\u{2764}"), Some("\u{2764}\u{fe0f}"));
        assert_eq!(one_emoji("DB"), None);
        assert_eq!(one_emoji("🤖🤖"), None);
        assert_eq!(one_emoji(""), None);
        assert_eq!(name_of("🤖"), Some("robot"));
    }

    #[test]
    fn an_icon_is_kept_as_emoji_or_picture_and_goes_to_the_memory_as_text_or_asset() {
        let e = Icon::Emoji("🐞".into());
        assert_eq!(serde_json::to_string(&e).unwrap(), r#"{"emoji":"🐞"}"#);
        let sha = "a".repeat(64);
        let p = Icon::Picture(format!("s1/{sha}.png"));
        assert_eq!(serde_json::from_str::<Icon>(&serde_json::to_string(&p).unwrap()).unwrap(), p);
        assert_eq!(e.memory_value(), "🐞");
        assert_eq!(p.memory_value(), format!("asset:{sha}"));
        let i: IconInput = serde_json::from_str(r#"{"picture":{"mime":"image/png","data":"AA=="}}"#).unwrap();
        assert_eq!(i, IconInput::Picture { mime: "image/png".into(), data: "AA==".into() });
    }
}
