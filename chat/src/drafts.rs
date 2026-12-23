//! A chat's unsent message (turn 63): its text, the tray's images and file chips, and the `@` paths
//! picked. It belongs to the chat, not to a message box: [`crate::model::SessionLog::draft`] holds
//! it, so it outlives any one box (a pane opened beside it, a split, another tab, a moved pane), and
//! every box showing the chat (two panes, two windows) shows the same one. It is kept in the page's
//! local storage per chat, so a reload keeps it and another window of this browser follows it (the
//! `storage` event, as folds do). Sending clears it.
//!
//! The box holds no copy of it: it reads and writes the chat's own through [`Field`]s, and every
//! change goes through [`crate::model::SessionLog::edit_draft`], the one place it is kept.

use dioxus::prelude::*;

use agent_client_protocol_schema::v1::{ContentBlock, EmbeddedResourceResource};

use crate::attach::{DraftFile, DraftImage, FileWay};
use crate::model::SessionLog;

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Draft {
    pub text: String,
    pub images: Vec<DraftImage>,
    pub files: Vec<DraftFile>,
    pub refs: Vec<String>,
}

impl Draft {
    /// Nothing in it: nothing is kept.
    pub fn is_empty(&self) -> bool {
        self.text.is_empty() && self.images.is_empty() && self.files.is_empty() && self.refs.is_empty()
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// A stored draft; anything unreadable is an empty one.
    pub fn from_json(s: &str) -> Self {
        serde_json::from_str(s).unwrap_or_default()
    }

    /// The same without what only the browser's memory can hold (file bytes, and an image kept
    /// before with its bytes), for when the whole draft is over the storage's room: the
    /// text, the paths, the chips that point at a path and the images the host keeps stay.
    pub fn without_bytes(&self) -> Self {
        Draft {
            text: self.text.clone(),
            images: self.images.iter().filter(|i| i.file.is_some()).cloned().collect(),
            files: self.files.iter().filter(|f| f.blob.is_none() && f.upload.is_none()).cloned().collect(),
            refs: self.refs.clone(),
        }
    }

    /// A queued message as a draft again (Esc's take-back): its text, and its blocks read back
    /// into the tray's images (by the host's reference, or their bytes), file chips and `@` paths, so
    /// sending it again sends the same message ([`crate::attach::blocks`] is the other way).
    pub fn of_message(text: &str, blocks: &[ContentBlock]) -> Draft {
        let mut d = Draft { text: text.to_owned(), ..Default::default() };
        let chat = |m: &Option<serde_json::Map<String, serde_json::Value>>| m.as_ref().and_then(|m| m.get("agentChat")).cloned().unwrap_or_default();
        let path = |uri: &str| uri.strip_prefix("file://").map(|p| p.replace("%20", " "));
        for b in blocks {
            match b {
                ContentBlock::Image(i) => {
                    let a = chat(&i.meta);
                    let taken: Vec<u32> = d.images.iter().map(|x| x.n).collect();
                    let n = a["token"].as_str().and_then(|t| t.strip_prefix("image")).and_then(|n| n.parse().ok()).unwrap_or_else(|| crate::attach::next_free(&taken));
                    let file = wire::stored_image(b);
                    let data = if file.is_some() { String::new() } else { i.data.clone() };
                    let name = a["name"].as_str().unwrap_or_default().to_owned();
                    d.images.push(DraftImage { n, mime: i.mime_type.clone(), data, name, file, ..Default::default() });
                }
                ContentBlock::ResourceLink(l) if chat(&l.meta)["ref"].as_bool() == Some(true) => d.refs.push(l.name.clone()),
                ContentBlock::ResourceLink(l) => {
                    let outside = l.description.is_some();
                    let abs = path(&l.uri);
                    let name = l.name.rsplit('/').next().unwrap_or(&l.name).to_owned();
                    let rel = (!outside && abs.as_deref().is_some_and(|a| a != format!("/{}", l.name))).then(|| l.name.clone());
                    d.files.push(DraftFile { name, size: l.size.unwrap_or(0).max(0) as u64, mime: l.mime_type.clone().unwrap_or_default(), abs, rel, ..Default::default() });
                }
                ContentBlock::Resource(r) => {
                    let a = chat(&r.meta);
                    let shown = a["name"].as_str().unwrap_or_default().to_owned();
                    let name = shown.rsplit('/').next().unwrap_or(&shown).to_owned();
                    let size = a["size"].as_u64().unwrap_or(0);
                    match &r.resource {
                        EmbeddedResourceResource::TextResourceContents(t) => {
                            let abs = path(&t.uri).filter(|p| p != &format!("/{name}"));
                            let outside = a["outside"].as_bool().unwrap_or(false);
                            let rel = (!outside && abs.is_some()).then(|| shown.clone());
                            d.files.push(DraftFile { name, size, mime: t.mime_type.clone().unwrap_or_default(), abs, rel, text: Some(t.text.clone()), ..Default::default() });
                        }
                        EmbeddedResourceResource::BlobResourceContents(bl) => {
                            let upload = a["upload"].as_str().map(str::to_owned);
                            d.files.push(DraftFile { name, size, mime: bl.mime_type.clone().unwrap_or_default(), blob: Some(bl.blob.clone()), upload, way: FileWay::Attach, ..Default::default() });
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        d
    }

    /// A message taken back (Esc) put into this draft: into an empty box as it was; into a box
    /// holding something, after it on a new paragraph, its pictures renumbered where the box's own
    /// already use the number, so neither is lost.
    pub fn take_back(&mut self, back: Draft) {
        if self.is_empty() {
            *self = back;
            return;
        }
        let mut text = back.text;
        let mut taken: Vec<u32> = self.images.iter().map(|i| i.n).collect();
        let mut moved: Vec<(String, String)> = Vec::new();
        for mut img in back.images {
            if taken.contains(&img.n) {
                let n = (1..).find(|n| !taken.contains(n) && !text.contains(&crate::attach::token(*n))).unwrap_or(img.n);
                let hold = format!("\u{0}{}\u{0}", moved.len());
                text = text.replace(&img.token(), &hold);
                img.n = n;
                moved.push((hold, img.token()));
            }
            taken.push(img.n);
            self.images.push(img);
        }
        for (hold, t) in moved {
            text = text.replace(&hold, &t);
        }
        let sep = if self.text.is_empty() || self.text.ends_with("\n\n") { "" } else if self.text.ends_with('\n') { "\n" } else { "\n\n" };
        self.text = format!("{}{sep}{text}", self.text);
        self.files.extend(back.files);
        for r in back.refs {
            if !self.refs.contains(&r) {
                self.refs.push(r);
            }
        }
    }

    /// Another window's draft (the storage event) as this window takes it: theirs, except
    /// that an image this window holds whose token is still in their text stays. A storage event
    /// never takes away a picture whose token is there.
    pub fn taken_from(&self, theirs: Draft) -> Draft {
        let mut d = theirs;
        for i in &self.images {
            if d.text.contains(&i.token()) && !d.images.iter().any(|x| x.n == i.n) {
                d.images.push(i.clone());
            }
        }
        d
    }
}

/// One part of a chat's draft (its text, images, file chips or `@` paths), as a message box reaches
/// it: through the chat the box writes to now (`at`; none for a read-only box, which shows nothing
/// and writes nothing). Reads subscribe like a signal's; writes go to the chat's log.
pub struct Field<T: 'static> {
    at: Signal<Option<SessionLog>>,
    lens: fn(&Draft) -> &T,
    lens_mut: fn(&mut Draft) -> &mut T,
}

impl<T: 'static> Clone for Field<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: 'static> Copy for Field<T> {}

impl<T: Clone + Default + PartialEq + 'static> Field<T> {
    pub fn new(at: Signal<Option<SessionLog>>, lens: fn(&Draft) -> &T, lens_mut: fn(&mut Draft) -> &mut T) -> Self {
        Field { at, lens, lens_mut }
    }

    /// Read it, as a signal's `read` (the caller re-runs when it changes).
    pub fn with<R>(&self, f: impl FnOnce(&T) -> R) -> R {
        match *self.at.read() {
            Some(l) => f((self.lens)(&l.draft.read())),
            None => f(&T::default()),
        }
    }

    pub fn get(&self) -> T {
        self.with(T::clone)
    }

    /// Read it without subscribing.
    pub fn peek(&self) -> T {
        match *self.at.peek() {
            Some(l) => (self.lens)(&l.draft.peek()).clone(),
            None => T::default(),
        }
    }

    pub fn update(&self, f: impl FnOnce(&mut T)) {
        let lens_mut = self.lens_mut;
        if let Some(l) = *self.at.peek() {
            l.edit_draft(|d| f(lens_mut(d)));
        }
    }

    pub fn set(&self, v: T) {
        self.update(|x| *x = v);
    }
}

/// The four parts of the chat's draft a box works with, and the whole of it for a change of more than
/// one part in one write (an image and its token).
#[derive(Clone, Copy)]
pub struct Fields {
    pub text: Field<String>,
    pub images: Field<Vec<DraftImage>>,
    pub files: Field<Vec<DraftFile>>,
    pub refs: Field<Vec<String>>,
    at: Signal<Option<SessionLog>>,
}

impl Fields {
    pub fn of(at: Signal<Option<SessionLog>>) -> Self {
        Fields {
            text: Field::new(at, |d| &d.text, |d| &mut d.text),
            images: Field::new(at, |d| &d.images, |d| &mut d.images),
            files: Field::new(at, |d| &d.files, |d| &mut d.files),
            refs: Field::new(at, |d| &d.refs, |d| &mut d.refs),
            at,
        }
    }

    /// One edit of the whole draft: one write, so another window never sees half of it.
    pub fn edit(&self, f: impl FnOnce(&mut Draft)) {
        if let Some(l) = *self.at.peek() {
            l.edit_draft(f);
        }
    }
}

/// An image into the draft with its token at byte `at` of the text, in one edit (the image
/// saved before its token let another window's tray, following its text, write back an empty tray).
/// Returns where the caret goes.
pub fn add_image(d: &mut Draft, mut img: DraftImage, at: usize) -> usize {
    let taken: Vec<u32> = d.images.iter().map(|i| i.n).collect();
    img.n = crate::attach::next_free(&taken);
    let (t, pos) = crate::attach::insert_at(&d.text, at, &crate::attach::token(img.n));
    d.text = t;
    d.images.push(img);
    pos
}

/// The local storage key for one chat's draft.
pub fn storage_key(session_id: &str) -> String {
    format!("agent-chat.draft.{session_id}")
}

/// One chat's draft from the page's local storage (none outside the browser).
pub fn load(session_id: &str) -> Draft {
    #[cfg(target_arch = "wasm32")]
    {
        let stored = web_sys::window()
            .and_then(|w| w.local_storage().ok().flatten())
            .and_then(|s| s.get_item(&storage_key(session_id)).ok().flatten());
        if let Some(s) = stored {
            return Draft::from_json(&s);
        }
    }
    let _ = session_id;
    Draft::default()
}

/// Keep one chat's draft in the page's local storage; an empty one is removed. Over the storage's
/// room, it is kept without its bytes.
pub fn save(session_id: &str, d: &Draft) {
    #[cfg(target_arch = "wasm32")]
    if let Some(s) = web_sys::window().and_then(|w| w.local_storage().ok().flatten()) {
        let key = storage_key(session_id);
        if d.is_empty() {
            let _ = s.remove_item(&key);
        } else if s.set_item(&key, &d.to_json()).is_err() {
            let _ = s.set_item(&key, &d.without_bytes().to_json());
        }
    }
    let _ = (session_id, d);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_round_trips_and_empty_is_nothing() {
        assert!(Draft::default().is_empty());
        let d = Draft {
            text: "look at [image1] and @src/a.py".into(),
            images: vec![DraftImage { n: 1, mime: "image/png".into(), data: "iVBO".into(), ..Default::default() }],
            files: vec![DraftFile { name: "b.txt".into(), size: 3, mime: "text/plain".into(), abs: Some("/x/b.txt".into()), way: FileWay::Choose, ..Default::default() }],
            refs: vec!["src/a.py".into()],
        };
        assert!(!d.is_empty());
        assert_eq!(Draft::from_json(&d.to_json()), d);
        assert_eq!(Draft::from_json("not json"), Draft::default());
        assert_eq!(storage_key("01a1"), "agent-chat.draft.01a1");
    }

    #[test]
    fn without_bytes_keeps_the_text_paths_and_path_chips() {
        let d = Draft {
            text: "t [image1]".into(),
            images: vec![DraftImage { n: 1, mime: "image/png".into(), data: "iVBO".into(), ..Default::default() }],
            files: vec![
                DraftFile { name: "by-path".into(), abs: Some("/x".into()), ..Default::default() },
                DraftFile { name: "dropped".into(), blob: Some("AAAA".into()), upload: Some("u1".into()), ..Default::default() },
            ],
            refs: vec!["a".into()],
        };
        let s = d.without_bytes();
        assert_eq!(s.text, d.text);
        assert!(s.images.is_empty());
        // An image the host keeps is only a reference: it stays.
        let mut kept = d.clone();
        kept.images = vec![DraftImage { n: 1, mime: "image/png".into(), file: Some("s/0123456789abcdef.png".into()), ..Default::default() }];
        assert_eq!(kept.without_bytes().images, kept.images);
        assert_eq!(s.files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["by-path"]);
        assert_eq!(s.refs, d.refs);
    }

    #[test]
    fn a_paste_is_one_edit_and_another_window_never_drops_a_held_picture() {
        let img = DraftImage { mime: "image/png".into(), file: Some("s/0123456789abcdef.png".into()), ..Default::default() };
        let mut d = Draft::default();
        let caret = add_image(&mut d, img.clone(), 0);
        assert_eq!((d.text.as_str(), caret, d.images.len(), d.images[0].n), ("[image1] ", 9, 1, 1));
        let end = d.text.len();
        let caret = add_image(&mut d, img.clone(), end);
        assert_eq!((d.text.as_str(), d.images[1].n), ("[image1] [image2] ", 2));
        assert_eq!(caret, d.text.len());
        // The other window's write from before the paste (its token not in it): the image goes.
        let older = Draft { text: "typed".into(), ..Default::default() };
        assert!(d.taken_from(older.clone()).images.is_empty());
        // Their text has the token but not the picture: it stays.
        let theirs = Draft { text: "[image1] [image2]  and more".into(), images: vec![d.images[1].clone()], ..Default::default() };
        let got = d.taken_from(theirs);
        assert_eq!(got.text, "[image1] [image2]  and more");
        assert_eq!(got.images.iter().map(|i| i.n).collect::<Vec<_>>(), vec![2, 1]);
    }

    #[test]
    fn a_queued_message_comes_back_as_it_was_sent() {
        let d = Draft {
            text: "see [image1] and [image2] with @src/a.py".into(),
            images: vec![
                DraftImage { n: 1, mime: "image/png".into(), file: Some("s/0123456789abcdef.png".into()), name: "shot.png".into(), ..Default::default() },
                DraftImage { n: 2, mime: "image/jpeg".into(), file: Some("s/fedcba9876543210.jpg".into()), ..Default::default() },
            ],
            files: vec![
                DraftFile { name: "notes.txt".into(), size: 5, mime: "text/plain".into(), abs: Some("/w/docs/notes.txt".into()), rel: Some("docs/notes.txt".into()), text: Some("hello".into()), ..Default::default() },
                DraftFile { name: "far.pdf".into(), size: 9, mime: "application/pdf".into(), abs: Some("/elsewhere/far.pdf".into()), ..Default::default() },
            ],
            refs: vec!["src/a.py".into()],
        };
        let blocks = crate::attach::blocks(&d.text, &d.images, &d.files, &d.refs, "/w", None);
        let back = Draft::of_message(&d.text, &blocks);
        assert_eq!(back.text, d.text);
        assert_eq!(back.images.iter().map(|i| (i.n, i.file.clone(), i.mime.clone())).collect::<Vec<_>>(), d.images.iter().map(|i| (i.n, i.file.clone(), i.mime.clone())).collect::<Vec<_>>());
        assert_eq!(back.refs, d.refs);
        // Sent again, it is the same message.
        assert_eq!(crate::attach::blocks(&back.text, &back.images, &back.files, &back.refs, "/w", None), blocks);
    }

    #[test]
    fn taken_back_into_a_box_with_something_keeps_both() {
        let img = |n: u32, f: &str| DraftImage { n, mime: "image/png".into(), file: Some(f.into()), ..Default::default() };
        let mut empty = Draft::default();
        let back = Draft { text: "fix [image1]".into(), images: vec![img(1, "s/a.png")], ..Default::default() };
        empty.take_back(back.clone());
        assert_eq!(empty, back);
        let mut d = Draft { text: "mine [image1]".into(), images: vec![img(1, "s/b.png")], ..Default::default() };
        d.take_back(Draft { text: "[image1] then [image2]".into(), images: vec![img(1, "s/a.png"), img(2, "s/c.png")], ..Default::default() });
        assert_eq!(d.text, "mine [image1]\n\n[image3] then [image2]");
        assert_eq!(d.images.iter().map(|i| (i.n, i.file.clone().unwrap())).collect::<Vec<_>>(), vec![(1, "s/b.png".into()), (3, "s/a.png".into()), (2, "s/c.png".into())]);
    }
}
