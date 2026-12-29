//! Pure Rust DAG waves, critical path, cross-reference map, and display helpers.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use pioneer_hub_contract::{
    Component, Decision, DecisionTarget, Doc, DocKind, DocLocation, DocTarget, Epic, GroundRef,
    Rank, Release, Story, StoryStage, Task, TaskKind, TaskStage, VersionStatus,
};

use crate::api::HubBundle;

/// The 7 active Kanban workflow columns (Done is deliberately omitted from columns).
pub const BOARD_STAGES: [(StoryStage, &str); 7] = [
    (StoryStage::Proposed, "#e0af68"),
    (StoryStage::Ready, "#73daca"),
    (StoryStage::Approved, "#7aa2f7"),
    (StoryStage::Building, "#7dcfff"),
    (StoryStage::Review, "#bb9af7"),
    (StoryStage::OnTest, "#2ac3de"),
    (StoryStage::ReadyForProd, "#9ece6a"),
];

/// Computed dependency DAG, wave depths, and single critical path for a set of stories.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoryGraph {
    pub preds: HashMap<String, Vec<String>>,
    pub deps: HashMap<String, Vec<String>>,
    pub wave: HashMap<String, usize>,
    pub critical_chain: Vec<String>,
    pub critical_set: HashSet<String>,
}

impl StoryGraph {
    pub fn compute(stories: &[Story], tasks: &[Task]) -> Self {
        let by_id: HashSet<&str> = stories.iter().map(|s| s.id.as_str()).collect();
        let mut preds: HashMap<String, Vec<String>> = HashMap::with_capacity(stories.len());
        let mut deps: HashMap<String, Vec<String>> = HashMap::with_capacity(stories.len());

        for s in stories {
            let valid_preds: Vec<String> = s
                .depends_on
                .iter()
                .filter(|id| by_id.contains(id.as_str()))
                .map(|id| id.as_str().to_owned())
                .collect();
            preds.insert(s.id.as_str().to_owned(), valid_preds);
            deps.entry(s.id.as_str().to_owned()).or_default();
        }
        for s in stories {
            let sid = s.id.as_str().to_owned();
            if let Some(ps) = preds.get(&sid) {
                for p in ps {
                    deps.entry(p.clone()).or_default().push(sid.clone());
                }
            }
        }

        // 1-indexed wave = longest path from root
        let mut wave: HashMap<String, usize> = HashMap::with_capacity(stories.len());
        for s in stories {
            let mut visiting = HashSet::new();
            compute_wave(s.id.as_str(), &preds, &mut wave, &mut visiting);
        }

        // Open task count weight for crisp critical-path tie-breaking
        let mut open_tasks: HashMap<String, usize> = HashMap::with_capacity(stories.len());
        for s in stories {
            let cnt = tasks
                .iter()
                .filter(|t| t.story_id == s.id && !t.stage.is_done())
                .count();
            open_tasks.insert(s.id.as_str().to_owned(), cnt.max(1));
        }

        let mut memo_best: HashMap<String, BestPath> = HashMap::with_capacity(stories.len());
        let mut critical_chain = Vec::new();
        if !stories.is_empty() {
            let target = stories
                .iter()
                .max_by_key(|s| {
                    (
                        wave.get(s.id.as_str()).copied().unwrap_or(1),
                        s.sort_order,
                    )
                })
                .map(|s| s.id.as_str().to_owned())
                .unwrap_or_default();
            if !target.is_empty() {
                let mut visiting = HashSet::new();
                let best = best_path_to(
                    &target,
                    &preds,
                    &open_tasks,
                    &mut memo_best,
                    &mut visiting,
                );
                critical_chain = best.chain;
            }
        }

        let critical_set: HashSet<String> = critical_chain.iter().cloned().collect();
        Self {
            preds,
            deps,
            wave,
            critical_chain,
            critical_set,
        }
    }

    pub fn wave_of(&self, story_id: &str) -> usize {
        self.wave.get(story_id).copied().unwrap_or(1)
    }

    pub fn preds_of(&self, story_id: &str) -> &[String] {
        self.preds.get(story_id).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn deps_of(&self, story_id: &str) -> &[String] {
        self.deps.get(story_id).map(Vec::as_slice).unwrap_or(&[])
    }

    pub fn is_critical(&self, story_id: &str) -> bool {
        self.critical_set.contains(story_id)
    }

    /// Transitive predecessors ("waits on" ancestors) for traffic-light highlighting.
    pub fn ancestors(&self, story_id: &str) -> HashSet<String> {
        let mut out = HashSet::new();
        let mut stack: Vec<String> = self.preds_of(story_id).to_vec();
        while let Some(cur) = stack.pop() {
            if out.insert(cur.clone()) {
                for p in self.preds_of(&cur) {
                    stack.push(p.clone());
                }
            }
        }
        out
    }

    pub fn max_wave(&self) -> usize {
        self.wave.values().copied().max().unwrap_or(0)
    }
}

#[derive(Debug, Clone)]
struct BestPath {
    hops: usize,
    weight: usize,
    chain: Vec<String>,
}

fn compute_wave(
    id: &str,
    preds: &HashMap<String, Vec<String>>,
    wave: &mut HashMap<String, usize>,
    visiting: &mut HashSet<String>,
) -> usize {
    if let Some(&w) = wave.get(id) {
        return w;
    }
    if !visiting.insert(id.to_owned()) {
        return 1;
    }
    let w = match preds.get(id) {
        Some(ps) if !ps.is_empty() => {
            1 + ps
                .iter()
                .map(|p| compute_wave(p, preds, wave, visiting))
                .max()
                .unwrap_or(0)
        }
        _ => 1,
    };
    visiting.remove(id);
    wave.insert(id.to_owned(), w);
    w
}

fn best_path_to(
    id: &str,
    preds: &HashMap<String, Vec<String>>,
    open_tasks: &HashMap<String, usize>,
    memo: &mut HashMap<String, BestPath>,
    visiting: &mut HashSet<String>,
) -> BestPath {
    if let Some(res) = memo.get(id) {
        return res.clone();
    }
    let self_tasks = open_tasks.get(id).copied().unwrap_or(1);
    if !visiting.insert(id.to_owned()) {
        return BestPath {
            hops: 1,
            weight: self_tasks,
            chain: vec![id.to_owned()],
        };
    }

    let res = match preds.get(id) {
        Some(ps) if !ps.is_empty() => {
            let mut best: Option<BestPath> = None;
            for p in ps {
                let sub = best_path_to(p, preds, open_tasks, memo, visiting);
                let better = match &best {
                    None => true,
                    Some(cur) => {
                        sub.hops > cur.hops
                            || (sub.hops == cur.hops && sub.weight > cur.weight)
                    }
                };
                if better {
                    best = Some(sub);
                }
            }
            let best = best.unwrap_or(BestPath {
                hops: 0,
                weight: 0,
                chain: Vec::new(),
            });
            let mut chain = best.chain;
            chain.push(id.to_owned());
            BestPath {
                hops: best.hops + 1,
                weight: best.weight + self_tasks,
                chain,
            }
        }
        _ => BestPath {
            hops: 1,
            weight: self_tasks,
            chain: vec![id.to_owned()],
        },
    };
    visiting.remove(id);
    memo.insert(id.to_owned(), res.clone());
    res
}

// ---------------------------------------------------------------------------
// R# Cross-Reference Map & Scanner
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefEntry {
    pub ref_code: String,
    pub story_id: String,
    pub task_id: Option<String>,
    pub title: String,
    pub stage: String,
}

impl RefEntry {
    pub fn tooltip(&self) -> String {
        format!("{} · {} ({})", self.ref_code, self.title, self.stage)
    }
}

pub type RefMap = HashMap<String, RefEntry>;

pub fn build_ref_map(bundle: &HubBundle) -> RefMap {
    let mut map = HashMap::new();

    for t in &bundle.tasks {
        if let Some(ref sr) = t.source_ref {
            let key = sr.to_ascii_uppercase();
            map.insert(
                key,
                RefEntry {
                    ref_code: sr.clone(),
                    story_id: t.story_id.as_str().to_owned(),
                    task_id: Some(t.id.as_str().to_owned()),
                    title: t.title.clone(),
                    stage: t.stage.label().to_owned(),
                },
            );
        }
    }

    for d in &bundle.decisions {
        if let Some(ref sr) = d.source_ref {
            let key = sr.to_ascii_uppercase();
            if !map.contains_key(&key)
                && let DecisionTarget::Story(sid) = &d.target
            {
                map.insert(
                    key,
                    RefEntry {
                        ref_code: sr.clone(),
                        story_id: sid.as_str().to_owned(),
                        task_id: None,
                        title: d.title.clone(),
                        stage: if d.chosen.is_some() {
                            "Ruled".to_owned()
                        } else {
                            "Needs You".to_owned()
                        },
                    },
                );
            }
        }
    }

    for s in &bundle.stories {
        let mut combined = String::new();
        combined.push_str(&s.title);
        combined.push(' ');
        combined.push_str(&s.summary);
        combined.push(' ');
        if let Some(ref br) = s.blocked_reason {
            combined.push_str(br);
            combined.push(' ');
        }
        combined.push_str(&s.done_when);
        if let Some(tn) = story_try_note(s) {
            combined.push(' ');
            combined.push_str(&tn);
        }
        for code in extract_ref_codes(&combined) {
            let key = code.to_ascii_uppercase();
            map.entry(key).or_insert_with(|| RefEntry {
                ref_code: code,
                story_id: s.id.as_str().to_owned(),
                task_id: None,
                title: s.title.clone(),
                stage: s.stage.label().to_owned(),
            });
        }
    }

    for d in &bundle.decisions {
        if let DecisionTarget::Story(sid) = &d.target {
            let mut combined = String::new();
            combined.push_str(&d.title);
            combined.push(' ');
            combined.push_str(&d.at_stake);
            if let Some(ref rec) = d.recommendation {
                combined.push(' ');
                combined.push_str(rec);
            }
            let story_stage = bundle
                .stories
                .iter()
                .find(|s| &s.id == sid)
                .map(|s| s.stage.label().to_owned())
                .unwrap_or_else(|| {
                    if d.chosen.is_some() {
                        "Ruled".to_owned()
                    } else {
                        "Needs You".to_owned()
                    }
                });
            for code in extract_ref_codes(&combined) {
                let key = code.to_ascii_uppercase();
                map.entry(key).or_insert_with(|| RefEntry {
                    ref_code: code,
                    story_id: sid.as_str().to_owned(),
                    task_id: None,
                    title: d.title.clone(),
                    stage: story_stage.clone(),
                });
            }
        }
    }

    map
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextSeg {
    Plain(String),
    Ref(String),
}

/// Split `text` into plain text and `\bR\d+\b` cross-reference tokens.
pub fn split_ref_segments(text: &str) -> Vec<TextSeg> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut out = Vec::new();
    let mut last = 0usize;
    let mut i = 0usize;

    while i < len {
        let is_word_start = i == 0 || !is_word_byte(bytes[i - 1]);
        if is_word_start && bytes[i] == b'R' && i + 1 < len && bytes[i + 1].is_ascii_digit() {
            let mut j = i + 1;
            while j < len && bytes[j].is_ascii_digit() {
                j += 1;
            }
            let is_word_end = j == len || !is_word_byte(bytes[j]);
            if is_word_end {
                if i > last {
                    out.push(TextSeg::Plain(text[last..i].to_owned()));
                }
                out.push(TextSeg::Ref(text[i..j].to_owned()));
                last = j;
                i = j;
                continue;
            }
        }
        i += 1;
    }

    if last < len {
        out.push(TextSeg::Plain(text[last..].to_owned()));
    }
    out
}

fn extract_ref_codes(text: &str) -> Vec<String> {
    split_ref_segments(text)
        .into_iter()
        .filter_map(|seg| match seg {
            TextSeg::Ref(r) => Some(r),
            TextSeg::Plain(_) => None,
        })
        .collect()
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

// ---------------------------------------------------------------------------
// Data-driven presentation helpers (no hardcoded entity IDs)
// ---------------------------------------------------------------------------

const EPIC_PALETTE: [&str; 6] = [
    "#7dcfff", // cyan
    "#bb9af7", // purple
    "#7aa2f7", // blue
    "#e0af68", // amber
    "#9ece6a", // green
    "#73daca", // teal
];

pub fn epic_color(epic: &Epic) -> String {
    if let Some(c) = epic.extra.get("color").and_then(|v| v.as_str()) {
        return c.to_owned();
    }
    let idx = if epic.sort_order > 0 {
        ((epic.sort_order - 1) as usize) % EPIC_PALETTE.len()
    } else {
        epic.slug
            .bytes()
            .fold(0usize, |acc, b| acc.wrapping_add(b as usize))
            % EPIC_PALETTE.len()
    };
    EPIC_PALETTE[idx].to_owned()
}

pub fn epic_short(epic: &Epic) -> String {
    if let Some(s) = epic.extra.get("short").and_then(|v| v.as_str()) {
        return s.to_owned();
    }
    title_case_slug(&epic.slug)
}

pub fn component_short(comp: &Component) -> String {
    if let Some(s) = comp.extra.get("short").and_then(|v| v.as_str()) {
        return s.to_owned();
    }
    match comp.slug.as_str() {
        "editor-gateway" => "editor-gw".to_owned(),
        "memory-service" => "memory".to_owned(),
        other => other.to_owned(),
    }
}

fn title_case_slug(slug: &str) -> String {
    let mut chars = slug.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnKind {
    Decide,
    Go,
}

/// Classify a Decision into `Go` vs `Decide` purely from its fields & attached Story/Tasks.
pub fn decision_turn_kind(d: &Decision, bundle: &HubBundle) -> TurnKind {
    if let Some(tk) = d.extra.get("turn_kind").and_then(|v| v.as_str()) {
        if tk.eq_ignore_ascii_case("go") {
            return TurnKind::Go;
        }
        return TurnKind::Decide;
    }

    if let Some(ref sr) = d.source_ref
        && bundle.tasks.iter().any(|t| {
            t.source_ref.as_deref() == Some(sr.as_str())
                && t.blocked_reason
                    .as_deref()
                    .is_some_and(|b| b.to_ascii_lowercase().contains("owner go"))
        })
    {
        return TurnKind::Go;
    }

    if let DecisionTarget::Story(sid) = &d.target
        && bundle.stories.iter().any(|s| {
            &s.id == sid
                && s.blocked_reason
                    .as_deref()
                    .is_some_and(|b| b.to_ascii_lowercase().contains("owner go"))
        })
    {
        return TurnKind::Go;
    }

    TurnKind::Decide
}

pub fn decision_story_id(d: &Decision) -> Option<&str> {
    match &d.target {
        DecisionTarget::Story(sid) => Some(sid.as_str()),
        _ => None,
    }
}

pub fn story_try_note(s: &Story) -> Option<String> {
    if let Some(note) = s.extra.get("try_note").and_then(|v| v.as_str())
        && !note.is_empty()
    {
        return Some(note.to_owned());
    }
    None
}

pub fn rank_label(rank: Rank) -> &'static str {
    match rank {
        Rank::Must => "Must",
        Rank::Should => "Should",
        Rank::Could => "Could",
        Rank::Wont => "Won't",
    }
}

pub fn story_rank_word(s: &Story) -> String {
    let status = if s.stage == StoryStage::Proposed {
        "proposed"
    } else {
        "ruled"
    };
    format!("{} · {status}", rank_label(s.rank))
}

pub fn stage_pill_class(stage: StoryStage) -> &'static str {
    match stage {
        StoryStage::Done | StoryStage::ReadyForProd => "green",
        StoryStage::OnTest => "cyan",
        StoryStage::Review => "purple",
        StoryStage::Building | StoryStage::Approved => "blue",
        StoryStage::Ready => "teal",
        StoryStage::Proposed => "amber",
    }
}

pub fn task_stage_pill_class(stage: TaskStage) -> &'static str {
    match stage {
        TaskStage::Done => "green",
        TaskStage::Review => "purple",
        TaskStage::Doing => "cyan",
        TaskStage::Todo => "",
    }
}

pub fn story_stage_dot_class(stage: StoryStage) -> &'static str {
    match stage {
        StoryStage::Done | StoryStage::ReadyForProd => "green",
        StoryStage::OnTest => "cyan",
        StoryStage::Review => "purple",
        StoryStage::Building | StoryStage::Approved => "blue",
        StoryStage::Ready => "teal",
        StoryStage::Proposed => "amber",
    }
}

pub fn task_stage_dot_class(stage: TaskStage) -> &'static str {
    match stage {
        TaskStage::Done => "green",
        TaskStage::Review => "purple",
        TaskStage::Doing => "cyan",
        TaskStage::Todo => "muted",
    }
}

pub fn task_kind_label(kind: TaskKind) -> &'static str {
    match kind {
        TaskKind::Work => "Work",
        TaskKind::Bug => "Bug",
        TaskKind::Chore => "Chore",
    }
}

pub fn task_done_when(task: &Task) -> Option<String> {
    let trimmed = task.description.trim();
    if !trimmed.is_empty() {
        return Some(trimmed.to_owned());
    }
    task.extra
        .get("done_when")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

/// Find the active Plan/Spec document attached to `story_id` (preferring `DocKind::Plan`).
pub fn story_active_plan_doc<'a>(story_id: &str, docs: &'a [Doc]) -> Option<&'a Doc> {
    let mut candidates: Vec<&Doc> = docs
        .iter()
        .filter(|d| {
            !is_doc_superseded_or_archived(d)
                && d.kind.is_story_plan_or_spec()
                && matches!(&d.target, DocTarget::Story(sid) if sid.as_str() == story_id)
        })
        .collect();
    candidates.sort_by_key(|d| if d.kind == DocKind::Plan { 0u8 } else { 1u8 });
    candidates.into_iter().next()
}

/// Derive owner display for an Epic from `epic.extra["owner"]` or its tasks' distinct owners.
pub fn epic_owners_label(epic: &Epic, bundle: &HubBundle) -> String {
    if let Some(owner) = epic
        .extra
        .get("owner")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return owner.to_owned();
    }
    let story_ids: HashSet<&str> = bundle
        .stories
        .iter()
        .filter(|s| s.epic_id == epic.id)
        .map(|s| s.id.as_str())
        .collect();
    let mut owners: BTreeSet<&str> = BTreeSet::new();
    for t in &bundle.tasks {
        if story_ids.contains(t.story_id.as_str())
            && let Some(o) = t.owner.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            owners.insert(o);
        }
    }
    if owners.is_empty() {
        "unassigned".to_owned()
    } else {
        owners.into_iter().collect::<Vec<_>>().join(", ")
    }
}

pub fn version_status_label(status: VersionStatus) -> &'static str {
    match status {
        VersionStatus::Draft => "Draft",
        VersionStatus::Approved => "Approved",
        VersionStatus::Active => "Active",
        VersionStatus::Superseded => "Superseded",
        VersionStatus::Archived => "Archived",
    }
}

pub fn version_status_pill_class(status: VersionStatus) -> &'static str {
    match status {
        VersionStatus::Active | VersionStatus::Approved => "green",
        VersionStatus::Draft => "amber",
        VersionStatus::Superseded => "superseded",
        VersionStatus::Archived => "archived",
    }
}

pub fn version_status_dot_class(status: VersionStatus) -> &'static str {
    match status {
        VersionStatus::Active | VersionStatus::Approved => "active",
        VersionStatus::Draft => "draft",
        VersionStatus::Superseded => "superseded",
        VersionStatus::Archived => "archived",
    }
}

pub fn doc_kind_label(kind: pioneer_hub_contract::DocKind) -> &'static str {
    match kind {
        pioneer_hub_contract::DocKind::Architecture => "Architecture",
        pioneer_hub_contract::DocKind::Plan => "Plan",
        pioneer_hub_contract::DocKind::Spec => "Spec",
        pioneer_hub_contract::DocKind::Reference => "Reference",
    }
}

pub fn doc_kind_pill_class(kind: pioneer_hub_contract::DocKind) -> &'static str {
    match kind {
        pioneer_hub_contract::DocKind::Architecture => "blue",
        pioneer_hub_contract::DocKind::Plan | pioneer_hub_contract::DocKind::Spec => "purple",
        pioneer_hub_contract::DocKind::Reference => "cyan",
    }
}

pub fn doc_summary(doc: &Doc) -> Option<String> {
    doc.extra
        .get("summary")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

pub fn format_short_date(ts: &str) -> String {
    let trimmed = ts.trim();
    if trimmed.is_empty() {
        return "—".to_owned();
    }
    if let Some((date_part, _)) = trimmed.split_once('T') {
        date_part.to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub fn is_doc_superseded_or_archived(doc: &Doc) -> bool {
    matches!(
        doc.version.status,
        VersionStatus::Superseded | VersionStatus::Archived
    )
}

/// Choose the default document when opening `Docs & Map` with none selected.
/// Prefers active Charter/Project docs, then active Architecture docs, then any active doc.
pub fn default_doc_id(docs: &[Doc]) -> Option<String> {
    let active: Vec<&Doc> = docs
        .iter()
        .filter(|d| !is_doc_superseded_or_archived(d))
        .collect();

    active
        .iter()
        .copied()
        .find(|d| d.title.to_ascii_lowercase().contains("charter"))
        .or_else(|| {
            active
                .iter()
                .copied()
                .find(|d| matches!(d.target, DocTarget::Project(_)))
        })
        .or_else(|| {
            active
                .iter()
                .copied()
                .find(|d| d.kind == pioneer_hub_contract::DocKind::Architecture)
        })
        .or_else(|| active.first().copied())
        .or_else(|| docs.first())
        .map(|d| d.id.as_str().to_owned())
}

/// Find the direct newer doc that supersedes `doc_id` (if any).
pub fn find_doc_successor(
    doc_id: &str,
    all_docs: &[Doc],
    explicit_superseded_by: Option<&str>,
) -> Option<Doc> {
    if let Some(sup_id) = explicit_superseded_by
        && let Some(found) = all_docs.iter().find(|d| d.id.as_str() == sup_id)
    {
        return Some(found.clone());
    }
    all_docs
        .iter()
        .find(|d| {
            d.version
                .supersedes
                .as_ref()
                .is_some_and(|s| s.as_str() == doc_id)
        })
        .cloned()
}

/// Walk forward to the newest doc in a version chain (with cycle protection).
pub fn find_latest_doc_in_chain(
    doc_id: &str,
    all_docs: &[Doc],
    explicit_superseded_by: Option<&str>,
) -> Option<Doc> {
    let mut visited = HashSet::new();
    visited.insert(doc_id.to_owned());
    let mut cur_id = doc_id.to_owned();
    let mut latest: Option<Doc> = None;
    let mut next_hint = explicit_superseded_by;

    while let Some(next_doc) = find_doc_successor(&cur_id, all_docs, next_hint) {
        next_hint = None;
        let nid = next_doc.id.as_str().to_owned();
        if !visited.insert(nid.clone()) {
            break;
        }
        cur_id = nid;
        latest = Some(next_doc);
    }
    latest
}

/// Build the full version chain containing `doc`, ordered newest -> oldest.
pub fn doc_version_chain(
    doc: &Doc,
    all_docs: &[Doc],
    explicit_superseded_by: Option<&str>,
) -> Vec<Doc> {
    // 1. Walk forward to the newest version in this chain
    let mut head = doc.clone();
    let mut seen_forward = HashSet::new();
    seen_forward.insert(head.id.as_str().to_owned());
    let mut hint = explicit_superseded_by;
    while let Some(newer) = find_doc_successor(head.id.as_str(), all_docs, hint) {
        hint = None;
        if !seen_forward.insert(newer.id.as_str().to_owned()) {
            break;
        }
        head = newer;
    }

    // 2. Walk backward via `version.supersedes` from newest -> oldest
    let mut chain = Vec::new();
    let mut seen = HashSet::new();
    let mut cur = Some(head);
    while let Some(item) = cur {
        let cid = item.id.as_str().to_owned();
        if !seen.insert(cid) {
            break;
        }
        let prev_id = item.version.supersedes.clone();
        chain.push(item);
        cur = prev_id.and_then(|pid| all_docs.iter().find(|d| d.id == pid).cloned());
    }
    chain
}

pub fn doc_target_label(doc: &Doc, bundle: &HubBundle) -> String {
    match &doc.target {
        DocTarget::Project(pid) => {
            let name = bundle
                .projects
                .iter()
                .find(|p| &p.id == pid)
                .map(|p| p.name.as_str())
                .unwrap_or(pid.as_str());
            format!("Project · {name}")
        }
        DocTarget::Component(cid) => {
            let name = bundle
                .components
                .iter()
                .find(|cv| &cv.component.id == cid)
                .map(|cv| cv.component.name.as_str())
                .unwrap_or(cid.as_str());
            format!("Component · {name}")
        }
        DocTarget::Epic(eid) => {
            let name = bundle
                .epics
                .iter()
                .find(|ev| &ev.epic.id == eid)
                .map(|ev| ev.epic.title.as_str())
                .unwrap_or(eid.as_str());
            format!("Epic · {name}")
        }
        DocTarget::Story(sid) => {
            let name = bundle
                .stories
                .iter()
                .find(|s| &s.id == sid)
                .map(|s| s.title.as_str())
                .unwrap_or(sid.as_str());
            format!("Story · {name}")
        }
        DocTarget::Reference => "Reference :8440".to_owned(),
    }
}

pub fn doc_location_text(doc: &Doc) -> String {
    match &doc.location {
        DocLocation::File { path, .. } => path.clone(),
        DocLocation::Reference { href } => href.clone(),
    }
}

pub fn doc_external_href(doc: &Doc) -> Option<String> {
    match &doc.location {
        DocLocation::Reference { href } => Some(href.clone()),
        DocLocation::File { .. } => doc
            .extra
            .get("href")
            .and_then(|v| v.as_str())
            .map(ToOwned::to_owned),
    }
}

pub fn format_grounds(grounds: &[GroundRef]) -> String {
    if grounds.is_empty() {
        return "—".to_owned();
    }
    grounds
        .iter()
        .map(|g| match g {
            GroundRef::File { path, line_range } => match line_range {
                Some(r) => format!("{path}#L{}-L{}", r.start, r.end),
                None => path.clone(),
            },
            GroundRef::Commit { repo, sha } => format!("{repo}@{sha}"),
            GroundRef::Url { href } => href.clone(),
            GroundRef::SessionStretch {
                session_id,
                start_beat,
                end_beat,
            } => format!("session:{session_id}[{start_beat}..{end_beat}]"),
            GroundRef::EntityRef { kind, id } => format!("{kind}:{id}"),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Derive the latest passed milestone gate cut string (e.g. `0.1.0-alpha.3`) from live release data.
pub fn latest_release_cut(releases: &[Release], selected_release: &str) -> Option<String> {
    let target = releases
        .iter()
        .find(|r| r.id.as_str() == selected_release)
        .or_else(|| releases.first())?;
    let passed_gate = target.gates.iter().rev().find(|g| g.passed)?;
    if passed_gate.name.starts_with(&target.name) {
        Some(passed_gate.name.clone())
    } else {
        Some(format!("{}-{}", target.name, passed_gate.name))
    }
}

pub fn sort_stories(mut list: Vec<Story>, graph: &StoryGraph) -> Vec<Story> {
    list.sort_by(|a, b| {
        let ac = u8::from(!graph.is_critical(a.id.as_str()));
        let bc = u8::from(!graph.is_critical(b.id.as_str()));
        ac.cmp(&bc)
            .then_with(|| a.rank.cmp(&b.rank))
            .then_with(|| a.sort_order.cmp(&b.sort_order))
            .then_with(|| a.id.cmp(&b.id))
    });
    list
}

/// Returns `true` when `story` has a non-empty `blocked_reason` or depends on
/// any predecessor story that has not yet reached `Done`.
pub fn is_story_waiting_or_blocked(story: &Story, all_stories: &[Story]) -> bool {
    if story
        .blocked_reason
        .as_deref()
        .is_some_and(|r| !r.trim().is_empty())
    {
        return true;
    }
    story.depends_on.iter().any(|dep_id| {
        all_stories
            .iter()
            .find(|p| &p.id == dep_id)
            .is_some_and(|p| !p.stage.is_done())
    })
}

/// Sort stories inside a Kanban column partition:
/// `sort_order` ascending -> critical path first -> Rank (`Must` before `Should`) -> `id`.
pub fn sort_column_stories(mut list: Vec<Story>, graph: &StoryGraph) -> Vec<Story> {
    list.sort_by(|a, b| {
        let ac = u8::from(!graph.is_critical(a.id.as_str()));
        let bc = u8::from(!graph.is_critical(b.id.as_str()));
        a.sort_order
            .cmp(&b.sort_order)
            .then_with(|| ac.cmp(&bc))
            .then_with(|| a.rank.cmp(&b.rank))
            .then_with(|| a.id.cmp(&b.id))
    });
    list
}

/// Partition stories within a Kanban column into `(unblocked, waiting_or_blocked)`,
/// each sorted by `sort_order` ascending, critical path, `Must` before `Should`, then `id`.
pub fn partition_column_stories(
    stories: Vec<Story>,
    all_stories: &[Story],
    graph: &StoryGraph,
) -> (Vec<Story>, Vec<Story>) {
    let mut unblocked = Vec::new();
    let mut waiting = Vec::new();
    for s in stories {
        if is_story_waiting_or_blocked(&s, all_stories) {
            waiting.push(s);
        } else {
            unblocked.push(s);
        }
    }
    (
        sort_column_stories(unblocked, graph),
        sort_column_stories(waiting, graph),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardReadiness {
    pub css_class: &'static str,
    pub label: String,
}

/// Compute the board-card readiness / content-weight badge for a Story.
pub fn story_card_readiness(story_id: &str, docs: &[Doc], task_count: usize) -> CardReadiness {
    let has_active_plan = docs.iter().any(|d| {
        d.archived_at.is_none()
            && matches!(
                d.version.status,
                VersionStatus::Draft | VersionStatus::Approved | VersionStatus::Active
            )
            && d.kind.is_story_plan_or_spec()
            && matches!(&d.target, DocTarget::Story(sid) if sid.as_str() == story_id)
    });
    match (has_active_plan, task_count >= 2) {
        (true, true) => CardReadiness {
            css_class: "readiness-planned",
            label: format!("Planned · {task_count} tasks"),
        },
        (true, false) => CardReadiness {
            css_class: "readiness-plan-ready",
            label: "Plan ready".to_owned(),
        },
        (false, true) => CardReadiness {
            css_class: "readiness-shaped",
            label: format!("Shaped · {task_count} tasks"),
        },
        (false, false) => CardReadiness {
            css_class: "readiness-idea",
            label: "Idea".to_owned(),
        },
    }
}

pub fn primary_owner_for_story(story_id: &str, tasks: &[Task]) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for t in tasks.iter().filter(|t| t.story_id.as_str() == story_id) {
        let owner = t.owner.as_deref().unwrap_or("unassigned");
        *counts.entry(owner).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .max_by_key(|&(_, count)| count)
        .map(|(owner, _)| owner.to_owned())
        .unwrap_or_else(|| "unassigned".to_owned())
}

pub fn unique_owners(tasks: &[Task]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for t in tasks {
        if let Some(ref o) = t.owner
            && !o.is_empty()
        {
            set.insert(o.clone());
        }
    }
    set.into_iter().collect()
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}
