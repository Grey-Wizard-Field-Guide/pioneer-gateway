//! A pane's header gives way when the pane is narrow ("do the buttons and the
//! folder move into ⋯ before the chat's name is cut down to its icon?" — yes). × never gives way; every other part
//! of the header goes in one order, the same for every kind of pane, and only while the row does not fit:
//!
//! 1. the badges (Archived, read-only, Review changes), into ⋯;
//! 2. the mailbox's name off its button (the envelope and its count stay);
//! 3. Float, 4. Lock (both in ⋯ already);
//! 5. Mail, 6. the branch half of the folder pill, 7. the folder (and "worktree of …"), into ⋯;
//! 8. the name (the icon stays, the name on its hover), 9. the icon, 10. ⋯ (right-click on the header opens the
//!    same menu), and last the header's side margins narrow so × stays whole.
//!
//! Widening brings them back in the reverse order. Parts a pane does not have are skipped. While nothing is out the
//! header is exactly as before this fix. This module is the order as one pure function: the header's width and its
//! parts' widths in, the parts kept out; the pane frame (`workspace_view`) measures and draws.
//!
//! Behind the `pane-crunch` development flag (rule 8: a fix that changes how something looks comes in behind a flag
//! too). The header asks one question, [`leave_out`]; with the flag off its answer is always
//! "nothing", so the header, the ⋯ menu ("Header · didn't fit" comes only from what is out) and ⋯'s dot are as before
//! the fix at every width, the old overflow included.

/// A part of the header that can give way, in the order it does.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Part {
    Badges,
    MailName,
    Float,
    Lock,
    Mail,
    Branch,
    Folder,
    Name,
    Icon,
    More,
    Margins,
}

/// The one order: the first gives way first.
pub const ORDER: [Part; 11] =
    [Part::Badges, Part::MailName, Part::Float, Part::Lock, Part::Mail, Part::Branch, Part::Folder, Part::Name, Part::Icon, Part::More, Part::Margins];

/// The header row's gap between parts (`gap-2`), its side margins (`px-4`) and the narrowed ones (`px-1`).
pub const GAP: f64 = 8.0;
pub const MARGIN: f64 = 16.0;
pub const MARGIN_TIGHT: f64 = 4.0;

impl Part {
    fn bit(self) -> u16 {
        1 << (self as u16)
    }

    /// Its name in the page's `data-out` (the checks read it).
    pub fn id(self) -> &'static str {
        match self {
            Part::Badges => "badges",
            Part::MailName => "mail-name",
            Part::Float => "float",
            Part::Lock => "lock",
            Part::Mail => "mail",
            Part::Branch => "branch",
            Part::Folder => "folder",
            Part::Name => "name",
            Part::Icon => "icon",
            Part::More => "more",
            Part::Margins => "margins",
        }
    }
}

/// The parts kept out of the header.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Out(u16);

impl Out {
    pub fn has(self, p: Part) -> bool {
        self.0 & p.bit() != 0
    }

    pub fn with(self, p: Part) -> Out {
        Out(self.0 | p.bit())
    }

    pub fn without(self, p: Part) -> Out {
        Out(self.0 & !p.bit())
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// What is out, in the order it went (`data-out`).
    pub fn ids(self) -> String {
        ORDER.iter().filter(|p| self.has(**p)).map(|p| p.id()).collect::<Vec<_>>().join(" ")
    }
}

/// A header's parts and their widths in px, as the row draws them; `None`: the pane has no such part.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
pub struct Widths {
    pub icon: Option<f64>,
    /// The name at its least: about one word for a name that shortens with "…", whole for a title that doesn't.
    pub name: Option<f64>,
    /// The folder half of the pill at its least ("…"), with the pill's border.
    pub folder: Option<f64>,
    /// "worktree of …" beside the pill: it goes with the folder.
    pub copy_of: Option<f64>,
    /// The branch half of the pill.
    pub branch: Option<f64>,
    /// Every badge, with the gaps between them.
    pub badges: Option<f64>,
    /// The mail button without the mailbox's name: the envelope and its counts.
    pub mail: Option<f64>,
    /// What the mailbox's name adds to the mail button.
    pub mail_name: Option<f64>,
    pub float: f64,
    pub lock: f64,
    pub more: f64,
    pub close: f64,
}

impl Widths {
    /// Whether the pane has this part (one it lacks is skipped in the order).
    pub fn has(&self, p: Part) -> bool {
        match p {
            Part::Badges => self.badges.is_some(),
            Part::MailName => self.mail.is_some() && self.mail_name.is_some(),
            Part::Mail => self.mail.is_some(),
            Part::Branch => self.branch.is_some(),
            Part::Folder => self.folder.is_some(),
            Part::Name => self.name.is_some(),
            Part::Icon => self.icon.is_some(),
            Part::Float | Part::Lock | Part::More | Part::Margins => true,
        }
    }
}

/// The least width the row needs with `out` kept out: the parts side by side with the gap between each (the empty
/// spacer before the buttons is one of them), the name and the folder at their least, and the side margins.
pub fn needed(w: &Widths, out: Out) -> f64 {
    let keep = |p: Part, v: Option<f64>| v.filter(|_| !out.has(p));
    let mut items: Vec<f64> = Vec::with_capacity(12);
    items.extend(keep(Part::Icon, w.icon));
    items.extend(keep(Part::Name, w.name));
    let branch = keep(Part::Branch, w.branch);
    match keep(Part::Folder, w.folder) {
        Some(f) => {
            items.push(f + branch.unwrap_or(0.0));
            items.extend(w.copy_of);
        }
        None => items.extend(branch),
    }
    // The spacer that pushes the buttons to the right; with the margins narrowed nothing is left of it, and × sits
    // at the right without it.
    if !out.has(Part::Margins) {
        items.push(0.0);
    }
    items.extend(keep(Part::Badges, w.badges));
    if let Some(m) = keep(Part::Mail, w.mail) {
        items.push(m + keep(Part::MailName, w.mail_name).unwrap_or(0.0));
    }
    items.extend(keep(Part::Float, Some(w.float)));
    items.extend(keep(Part::Lock, Some(w.lock)));
    items.extend(keep(Part::More, Some(w.more)));
    // × never gives way.
    items.push(w.close);
    let margin = if out.has(Part::Margins) { MARGIN_TIGHT } else { MARGIN };
    2.0 * margin + items.iter().sum::<f64>() + GAP * (items.len() as f64 - 1.0)
}

/// Narrow pane headers always give way cleanly (`pane-crunch` graduated).
pub fn gives_way() -> bool {
    true
}

/// The header's one question (the seam behind `pane-crunch`): which parts to leave out at `width`. With the flag off
/// (`gives_way` false), nothing, at every width, and the parts are not measured (`widths` is not called); on, [`fit`]
/// on the widths as drawn.
pub fn leave_out(gives_way: bool, width: f64, widths: impl FnOnce() -> Widths) -> Out {
    if !gives_way {
        return Out::default();
    }
    fit(&widths(), width)
}

/// What the header keeps out at `width`: nothing while every part fits (or the width is not known yet); else the
/// fewest parts, taken in the one order, for the rest to fit.
pub fn fit(w: &Widths, width: f64) -> Out {
    let mut out = Out::default();
    // Half a pixel of rounding is not a reason to move anything.
    if width <= 0.0 || needed(w, out) <= width + 0.5 {
        return out;
    }
    for p in ORDER {
        if !w.has(p) {
            continue;
        }
        out = out.with(p);
        if needed(w, out) <= width + 0.5 {
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `gives_way()` is always on; `leave_out(false, ..)` still leaves nothing out without measuring.
    #[test]
    fn flag_off_leaves_nothing_out() {
        for width in [0.0, 40.0, 120.0, 400.0, 2000.0] {
            assert!(leave_out(false, width, || panic!("measured when disabled")).is_empty());
            assert_eq!(leave_out(true, width, chat), fit(&chat(), width));
        }
        assert!(!leave_out(true, 40.0, chat).is_empty());
        assert!(gives_way());
    }

    const B: f64 = 28.0;

    fn base() -> Widths {
        Widths { float: B, lock: B, more: B, close: B, ..Default::default() }
    }

    /// A chat as in the owner's screenshot: icon, a long name, folder and branch, a mailbox with mail waiting.
    fn chat() -> Widths {
        Widths {
            icon: Some(22.0),
            name: Some(64.0),
            folder: Some(84.0),
            branch: Some(73.0),
            mail: Some(54.0),
            mail_name: Some(110.0),
            ..base()
        }
    }

    /// The same chat archived, alone (Archived and Review changes), its folder a worktree.
    fn chat_full() -> Widths {
        Widths { badges: Some(210.0), copy_of: Some(118.0), ..chat() }
    }

    /// Panel Top Session Title on: the second line has no icon and no name.
    fn chat_top() -> Widths {
        Widths { icon: None, name: None, ..chat_full() }
    }

    fn services() -> Widths {
        Widths { icon: Some(20.0), name: Some(62.0), ..base() }
    }

    fn settings() -> Widths {
        Widths { icon: Some(20.0), name: Some(170.0), ..base() }
    }

    fn viewer() -> Widths {
        Widths { icon: Some(14.0), name: Some(64.0), ..base() }
    }

    fn code() -> Widths {
        Widths { icon: Some(20.0), name: Some(36.0), folder: Some(84.0), branch: Some(60.0), ..base() }
    }

    fn browser() -> Widths {
        Widths { icon: Some(20.0), name: Some(120.0), ..base() }
    }

    fn empty() -> Widths {
        Widths { name: Some(78.0), ..base() }
    }

    fn kinds() -> Vec<(&'static str, Widths)> {
        vec![
            ("chat", chat()),
            ("chat, everything", chat_full()),
            ("chat, top title", chat_top()),
            ("services", services()),
            ("settings", settings()),
            ("viewer", viewer()),
            ("code", code()),
            ("git", Widths { name: Some(22.0), ..code() }),
            ("browser", browser()),
            ("about", Widths { name: Some(44.0), ..code() }),
            ("empty", empty()),
        ]
    }

    /// What is out at a width, as a list in the order.
    fn outs(w: &Widths, width: f64) -> Vec<Part> {
        let o = fit(w, width);
        ORDER.iter().copied().filter(|p| o.has(*p)).collect()
    }

    #[test]
    fn nothing_moves_while_everything_fits() {
        for (k, w) in kinds() {
            let all = needed(&w, Out::default());
            for width in [all, all + 1.0, all + 300.0, 2000.0] {
                assert!(fit(&w, width).is_empty(), "{k} at {width}: {:?}", outs(&w, width));
            }
            assert!(!fit(&w, all - 1.0).is_empty(), "{k}: one px short moves something");
        }
    }

    #[test]
    fn a_width_not_known_yet_moves_nothing() {
        assert!(fit(&chat(), 0.0).is_empty());
    }

    #[test]
    fn what_is_out_is_always_the_start_of_the_one_order() {
        for (k, w) in kinds() {
            let order: Vec<Part> = ORDER.iter().copied().filter(|p| w.has(*p)).collect();
            for width in (10..=1000).map(|x| x as f64) {
                let o = outs(&w, width);
                assert_eq!(o, order[..o.len()].to_vec(), "{k} at {width}");
            }
        }
    }

    #[test]
    fn narrower_never_brings_a_part_back_and_wider_brings_them_back_in_reverse() {
        for (k, w) in kinds() {
            let mut before = Vec::new();
            for width in (10..=1000).rev().map(|x| x as f64) {
                let o = outs(&w, width);
                assert!(o.len() >= before.len() && o[..before.len()] == before[..], "{k} at {width}: {before:?} -> {o:?}");
                before = o;
            }
            for width in (10..=1000).map(|x| x as f64) {
                let o = outs(&w, width);
                assert!(o.len() <= before.len() && before[..o.len()] == o[..], "{k} widening at {width}");
                before = o;
            }
        }
    }

    #[test]
    fn what_stays_fits_down_to_the_close_button_alone() {
        for (k, w) in kinds() {
            // × alone with the narrowed margins: the least any header can be.
            let least = 2.0 * MARGIN_TIGHT + B;
            for width in (least as i32..=1000).map(|x| x as f64) {
                let o = fit(&w, width);
                assert!(needed(&w, o) <= width + 0.5, "{k} at {width}: needs {} with {:?}", needed(&w, o), outs(&w, width));
            }
        }
    }

    #[test]
    fn each_part_goes_only_when_the_row_does_not_fit_without_it() {
        for (k, w) in kinds() {
            for width in (40..=1000).map(|x| x as f64) {
                let o = outs(&w, width);
                if let Some((last, rest)) = o.split_last() {
                    let without_last = rest.iter().fold(Out::default(), |a, p| a.with(*p));
                    assert!(needed(&w, without_last) > width + 0.5, "{k} at {width}: {last:?} went though it fitted");
                }
            }
        }
    }

    #[test]
    fn the_name_keeps_its_word_until_the_folder_has_gone() {
        for (k, w) in kinds() {
            for width in (10..=1000).map(|x| x as f64) {
                let o = fit(&w, width);
                if o.has(Part::Name) {
                    assert!(!w.has(Part::Folder) || o.has(Part::Folder), "{k} at {width}");
                    assert!(o.has(Part::Float) && o.has(Part::Lock) && (!w.has(Part::Mail) || o.has(Part::Mail)), "{k} at {width}");
                }
                let named_out = (!w.has(Part::Name) || o.has(Part::Name)) && (!w.has(Part::Icon) || o.has(Part::Icon));
                assert!(!o.has(Part::More) || named_out, "{k} at {width}");
            }
        }
    }

    #[test]
    fn the_chat_header_from_wide_to_narrow() {
        let w = chat();
        // Everything: 32 margins + icon 22 + name 64 + pill 157 + spacer + mail 164 + four buttons, nine gaps.
        assert_eq!(needed(&w, Out::default()), 32.0 + 22.0 + 64.0 + 157.0 + 164.0 + 4.0 * B + 8.0 * GAP);
        assert_eq!(outs(&w, 620.0), vec![]);
        assert_eq!(outs(&w, 510.0), vec![Part::MailName]);
        assert_eq!(outs(&w, 500.0), vec![Part::MailName, Part::Float]);
        assert_eq!(outs(&w, 460.0), vec![Part::MailName, Part::Float, Part::Lock]);
        assert_eq!(outs(&w, 400.0), vec![Part::MailName, Part::Float, Part::Lock, Part::Mail]);
        assert_eq!(outs(&w, 300.0), vec![Part::MailName, Part::Float, Part::Lock, Part::Mail, Part::Branch]);
        assert_eq!(outs(&w, 220.0), vec![Part::MailName, Part::Float, Part::Lock, Part::Mail, Part::Branch, Part::Folder]);
        // About 200 and below: the icon, ⋯ and × only; about 125: ⋯ and ×; about 95: × alone; then the margins.
        assert_eq!(fit(&w, 150.0).ids(), "mail-name float lock mail branch folder name");
        assert_eq!(fit(&w, 110.0).ids(), "mail-name float lock mail branch folder name icon");
        assert_eq!(fit(&w, 70.0).ids(), "mail-name float lock mail branch folder name icon more");
        assert_eq!(fit(&w, 50.0).ids(), "mail-name float lock mail branch folder name icon more margins");
    }

    #[test]
    fn badges_go_first_and_the_worktree_note_goes_with_the_folder() {
        let w = chat_full();
        let all = needed(&w, Out::default());
        assert_eq!(outs(&w, all - 1.0), vec![Part::Badges]);
        let without_branch = Out::default().with(Part::Badges).with(Part::MailName).with(Part::Float).with(Part::Lock).with(Part::Mail).with(Part::Branch);
        let without_folder = without_branch.with(Part::Folder);
        // The folder, its "worktree of …" and the gap between them leave together.
        assert_eq!(needed(&w, without_branch) - needed(&w, without_folder), 84.0 + 118.0 + 2.0 * GAP);
    }

    #[test]
    fn with_the_top_title_the_second_line_keeps_more_until_only_close_fits() {
        let w = chat_top();
        let everything_but_more = ORDER.iter().filter(|p| !matches!(p, Part::More | Part::Margins)).fold(Out::default(), |a, p| a.with(*p));
        for width in (10..=1000).map(|x| x as f64) {
            let o = fit(&w, width);
            assert!(!o.has(Part::Name) && !o.has(Part::Icon), "no name or icon on the second line");
            // ⋯ goes only when the line has room for nothing but ×.
            assert_eq!(o.has(Part::More), needed(&w, everything_but_more) > width + 0.5, "at {width}");
        }
    }

    #[test]
    fn panes_without_buttons_of_their_own_lose_float_and_lock_then_the_title() {
        for w in [services(), settings(), viewer(), browser()] {
            let all = needed(&w, Out::default());
            assert_eq!(outs(&w, all - 1.0), vec![Part::Float]);
            assert_eq!(outs(&w, all - B - GAP - 1.0), vec![Part::Float, Part::Lock]);
            assert_eq!(outs(&w, all - 2.0 * (B + GAP) - 1.0), vec![Part::Float, Part::Lock, Part::Name]);
        }
        // Code and Git: Float and Lock, then the branch, then the folder, then the title.
        let w = code();
        assert_eq!(fit(&w, needed(&w, Out::default()) - 2.0 * (B + GAP) - 1.0).ids(), "float lock branch");
        // The empty pane: Float and Lock, then "Empty pane", then ⋯.
        let w = empty();
        assert_eq!(fit(&w, 110.0).ids(), "float lock name");
        assert_eq!(fit(&w, 70.0).ids(), "float lock name more");
    }

    #[test]
    fn the_out_set_names_its_parts_in_order() {
        let o = Out::default().with(Part::Lock).with(Part::Badges);
        assert_eq!(o.ids(), "badges lock");
        assert!(o.has(Part::Lock) && !o.has(Part::Float));
        assert_eq!(o.without(Part::Lock).ids(), "badges");
    }
}
