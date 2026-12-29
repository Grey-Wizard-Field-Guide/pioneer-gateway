//! Pure-Rust / Dioxus 0.7 Markdown parser & renderer (zero external crates).
//!
//! Supports headings (`#`–`####`) with unique anchor IDs, paragraphs, bold,
//! italic, strikethrough, inline code, fenced code blocks with copy button,
//! bullet/checklist/numbered lists, GFM tables, blockquotes/callouts,
//! horizontal rules, clickable `[label](url)` and bare URLs, and clickable
//! `R#` cross-reference pills wired to `HubState::open_ref`.

use std::collections::HashMap;

use dioxus::prelude::*;
use pioneer_hub_contract::figure::{is_fence_close, parse_fence_open};

use crate::dom;
use crate::graph::{RefMap, TextSeg, split_ref_segments};
use crate::state::HubState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocHeading {
    pub level: u8,
    pub id: String,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Align {
    Left,
    Center,
    Right,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CalloutKind {
    Plain,
    Note,
    Tip,
    Important,
    Warning,
    Caution,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ListItem {
    checked: Option<bool>,
    inlines: Vec<Inline>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Block {
    Figure(String,String,String),
    Heading {
        level: u8,
        id: String,
        inlines: Vec<Inline>,
    },
    Paragraph(Vec<Inline>),
    CodeFence {
        lang: String,
        code: String,
    },
    BulletList {
        is_checklist: bool,
        items: Vec<ListItem>,
    },
    OrderedList {
        start: usize,
        items: Vec<ListItem>,
    },
    Table {
        headers: Vec<Vec<Inline>>,
        aligns: Vec<Align>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
    Blockquote {
        kind: CalloutKind,
        blocks: Vec<Block>,
    },
    HorizontalRule,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Inline {
    Text(String),
    Code(String),
    Strong(Vec<Inline>),
    Em(Vec<Inline>),
    StrongEm(Vec<Inline>),
    Strike(Vec<Inline>),
    Link {
        label: Vec<Inline>,
        href: String,
    },
}

struct ParsedDoc {
    headings: Vec<TocHeading>,
    blocks: Vec<Block>,
}

/// Extract the Table of Contents headings (`#`–`####`) with the exact anchor IDs
/// emitted by [`MarkdownBody`].
pub fn extract_headings(markdown: &str) -> Vec<TocHeading> {
    let parsed = parse_markdown(markdown);
    let sub_headings: Vec<TocHeading> = parsed
        .headings
        .iter()
        .filter(|h| h.level >= 2)
        .cloned()
        .collect();
    if !sub_headings.is_empty() {
        sub_headings
    } else {
        parsed.headings
    }
}

/// Render formatted Markdown with clickable `R#` cross-references, heading
/// anchors, fenced code copy buttons, tables, and blockquotes.
#[component]
pub fn MarkdownBody(
    state: HubState,
    content: String,
    #[props(default = String::new())] id_prefix: String,
) -> Element {
    let parsed = parse_markdown(&content);
    let ref_map = state.ref_map();

    rsx! {
        div { class: "prose", id: if id_prefix.is_empty() { "proseRoot".to_owned() } else { format!("{id_prefix}proseRoot") },
            for (idx, block) in parsed.blocks.into_iter().enumerate() {
                BlockNode {
                    key: "blk-{idx}",
                    state,
                    ref_map: ref_map.clone(),
                    block,
                    id_prefix: id_prefix.clone(),
                }
            }
        }
    }
}

#[component]
fn BlockNode(
    state: HubState,
    ref_map: RefMap,
    block: Block,
    id_prefix: String,
) -> Element {
    match block {
        Block::Heading { level, id, inlines } => {
            let full_id = format!("{id_prefix}{id}");
            let scroll_id = full_id.clone();
            match level {
                1 => rsx! {
                    h1 { id: "{full_id}",
                        InlineList { state, ref_map, inlines }
                        a {
                            class: "heading-anchor",
                            href: "#{full_id}",
                            title: "Jump to section",
                            onclick: move |ev| {
                                ev.prevent_default();
                                dom::scroll_to_heading(&scroll_id);
                            },
                            "#"
                        }
                    }
                },
                2 => rsx! {
                    h2 { id: "{full_id}",
                        InlineList { state, ref_map, inlines }
                        a {
                            class: "heading-anchor",
                            href: "#{full_id}",
                            title: "Jump to section",
                            onclick: move |ev| {
                                ev.prevent_default();
                                dom::scroll_to_heading(&scroll_id);
                            },
                            "#"
                        }
                    }
                },
                3 => rsx! {
                    h3 { id: "{full_id}",
                        InlineList { state, ref_map, inlines }
                        a {
                            class: "heading-anchor",
                            href: "#{full_id}",
                            title: "Jump to section",
                            onclick: move |ev| {
                                ev.prevent_default();
                                dom::scroll_to_heading(&scroll_id);
                            },
                            "#"
                        }
                    }
                },
                _ => rsx! {
                    h4 { id: "{full_id}",
                        InlineList { state, ref_map, inlines }
                        a {
                            class: "heading-anchor",
                            href: "#{full_id}",
                            title: "Jump to section",
                            onclick: move |ev| {
                                ev.prevent_default();
                                dom::scroll_to_heading(&scroll_id);
                            },
                            "#"
                        }
                    }
                },
            }
        }
        Block::Figure(sha,alt,caption)=>rsx!{Figure{project:state.active_project_id().to_string(),sha,alt,caption}},
        Block::Paragraph(inlines) => rsx! {
            p {
                InlineList { state, ref_map, inlines }
            }
        },
        Block::CodeFence { lang, code } => rsx! {
            CodeBlockView { lang, code }
        },
        Block::BulletList {
            is_checklist,
            items,
        } => {
            if is_checklist {
                rsx! {
                    ul { class: "checklist",
                        for (idx, item) in items.into_iter().enumerate() {
                            li { key: "chk-{idx}",
                                {
                                    let checked = item.checked.unwrap_or(false);
                                    let box_cls = if checked { "check-box checked" } else { "check-box" };
                                    rsx! {
                                        span { class: "{box_cls}", "aria-hidden": "true",
                                            if checked { "✓" }
                                        }
                                    }
                                }
                                span {
                                    InlineList { state, ref_map: ref_map.clone(), inlines: item.inlines }
                                }
                            }
                        }
                    }
                }
            } else {
                rsx! {
                    ul {
                        for (idx, item) in items.into_iter().enumerate() {
                            li { key: "ul-{idx}",
                                InlineList { state, ref_map: ref_map.clone(), inlines: item.inlines }
                            }
                        }
                    }
                }
            }
        }
        Block::OrderedList { start, items } => rsx! {
            ol { start: "{start}",
                for (idx, item) in items.into_iter().enumerate() {
                    li { key: "ol-{idx}",
                        InlineList { state, ref_map: ref_map.clone(), inlines: item.inlines }
                    }
                }
            }
        },
        Block::Table {
            headers,
            aligns,
            rows,
        } => rsx! {
            div { class: "table-wrap",
                table {
                    thead {
                        tr {
                            for (c_idx, cell) in headers.into_iter().enumerate() {
                                {
                                    let style = align_style(aligns.get(c_idx).copied().unwrap_or(Align::Left));
                                    rsx! {
                                        th { key: "th-{c_idx}", style: "{style}",
                                            InlineList { state, ref_map: ref_map.clone(), inlines: cell }
                                        }
                                    }
                                }
                            }
                        }
                    }
                    tbody {
                        for (r_idx, row) in rows.into_iter().enumerate() {
                            tr { key: "tr-{r_idx}",
                                for (c_idx, cell) in row.into_iter().enumerate() {
                                    {
                                        let style = align_style(aligns.get(c_idx).copied().unwrap_or(Align::Left));
                                        rsx! {
                                            td { key: "td-{r_idx}-{c_idx}", style: "{style}",
                                                InlineList { state, ref_map: ref_map.clone(), inlines: cell }
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        },
        Block::Blockquote { kind, blocks } => {
            let (cls, title) = match kind {
                CalloutKind::Plain => ("callout", None),
                CalloutKind::Note => ("callout", Some("Note")),
                CalloutKind::Tip => ("callout good", Some("Tip")),
                CalloutKind::Important => ("callout rule", Some("Important")),
                CalloutKind::Warning => ("callout warn", Some("Warning")),
                CalloutKind::Caution => ("callout warn", Some("Caution")),
            };
            rsx! {
                blockquote { class: "{cls}",
                    if let Some(t) = title {
                        div { class: "callout-title", "{t}" }
                    }
                    for (idx, inner) in blocks.into_iter().enumerate() {
                        BlockNode {
                            key: "bq-{idx}",
                            state,
                            ref_map: ref_map.clone(),
                            block: inner,
                            id_prefix: id_prefix.clone(),
                        }
                    }
                }
            }
        }
        Block::HorizontalRule => rsx! {
            hr { class: "prose-hr" }
        },
    }
}

#[component]
fn CodeBlockView(lang: String, code: String) -> Element {
    let mut copied = use_signal(|| false);
    let lang_label = if lang.is_empty() {
        "text".to_owned()
    } else {
        lang
    };
    let copy_payload = code.clone();

    rsx! {
        div { class: "code-block",
            div { class: "code-block-head",
                span { "{lang_label}" }
                button {
                    r#type: "button",
                    class: "code-copy-btn",
                    onclick: move |_| {
                        dom::copy_to_clipboard(&copy_payload);
                        copied.set(true);
                    },
                    if *copied.read() { "Copied ✓" } else { "Copy" }
                }
            }
            pre {
                code { "{code}" }
            }
        }
    }
}

#[component]
fn InlineList(state: HubState, ref_map: RefMap, inlines: Vec<Inline>) -> Element {
    rsx! {
        for (idx, node) in inlines.into_iter().enumerate() {
            match node {
                Inline::Text(text) => rsx! {
                    InlineRefText {
                        key: "it-{idx}",
                        state,
                        ref_map: ref_map.clone(),
                        text,
                    }
                },
                Inline::Code(code) => rsx! {
                    code { key: "ic-{idx}", "{code}" }
                },
                Inline::Strong(children) => rsx! {
                    strong { key: "ib-{idx}",
                        InlineList { state, ref_map: ref_map.clone(), inlines: children }
                    }
                },
                Inline::Em(children) => rsx! {
                    em { key: "ie-{idx}",
                        InlineList { state, ref_map: ref_map.clone(), inlines: children }
                    }
                },
                Inline::StrongEm(children) => rsx! {
                    strong { key: "ibe-{idx}",
                        em {
                            InlineList { state, ref_map: ref_map.clone(), inlines: children }
                        }
                    }
                },
                Inline::Strike(children) => rsx! {
                    del { key: "is-{idx}",
                        InlineList { state, ref_map: ref_map.clone(), inlines: children }
                    }
                },
                Inline::Link { label, href } => {
                    if let Some(anchor) = href.strip_prefix('#') {
                        let target_id = anchor.to_owned();
                        rsx! {
                            a {
                                key: "il-{idx}",
                                class: "prose-link",
                                href: "{href}",
                                onclick: move |ev| {
                                    ev.prevent_default();
                                    dom::scroll_to_heading(&target_id);
                                },
                                InlineList { state, ref_map: ref_map.clone(), inlines: label }
                            }
                        }
                    } else if is_safe_href(&href) {
                        rsx! {
                            a {
                                key: "il-{idx}",
                                class: "prose-link",
                                href: "{href}",
                                target: "_blank",
                                rel: "noopener noreferrer",
                                InlineList { state, ref_map: ref_map.clone(), inlines: label }
                            }
                        }
                    } else {
                        rsx! {
                            span { key: "il-{idx}",
                                InlineList { state, ref_map: ref_map.clone(), inlines: label }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[component]
fn InlineRefText(state: HubState, ref_map: RefMap, text: String) -> Element {
    let segments = split_ref_segments(&text);
    rsx! {
        for (idx, seg) in segments.into_iter().enumerate() {
            match seg {
                TextSeg::Plain(s) => rsx! {
                    span { key: "p-{idx}", "{s}" }
                },
                TextSeg::Ref(code) => {
                    let key = code.to_ascii_uppercase();
                    if let Some(entry) = ref_map.get(&key) {
                        let tip = entry.tooltip();
                        let click_code = entry.ref_code.clone();
                        rsx! {
                            button {
                                key: "r-{idx}",
                                r#type: "button",
                                class: "r-pill",
                                "data-open-ref": "{click_code}",
                                title: "{tip}",
                                onclick: move |ev| {
                                    ev.stop_propagation();
                                    state.open_ref(&click_code);
                                },
                                "{code}"
                            }
                        }
                    } else {
                        rsx! {
                            span { key: "u-{idx}", "{code}" }
                        }
                    }
                }
            }
        }
    }
}

fn align_style(align: Align) -> &'static str {
    match align {
        Align::Left => "text-align:left;",
        Align::Center => "text-align:center;",
        Align::Right => "text-align:right;",
    }
}

/// Strictly allow `http://` or `https://` links for stored external document/grounds references.
pub fn is_safe_http_href(href: &str) -> bool {
    let trimmed = href.trim();
    if trimmed.is_empty()
        || trimmed
            .bytes()
            .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn is_safe_href(href: &str) -> bool {
    let trimmed = href.trim();
    if trimmed.is_empty() || trimmed.bytes().any(|b| b.is_ascii_control()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with('#')
        || lower.starts_with("mailto:")
}

// ---------------------------------------------------------------------------
// Block-level Markdown Parser
// ---------------------------------------------------------------------------

fn parse_markdown(input: &str) -> ParsedDoc {
    let lines: Vec<&str> = input.lines().collect();
    let mut headings = Vec::new();
    let mut used_ids: HashMap<String, usize> = HashMap::new();
    let blocks = parse_blocks(&lines, &mut headings, &mut used_ids);
    ParsedDoc { headings, blocks }
}

fn parse_blocks(
    lines: &[&str],
    headings: &mut Vec<TocHeading>,
    used_ids: &mut HashMap<String, usize>,
) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut i = 0;

    while i < lines.len() {
        let raw = lines[i];
        let trimmed = raw.trim();

        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        if cfg!(feature="diagrams") && let Some((sha,alt,caption))=pioneer_hub_contract::figure::parse(trimmed){
            blocks.push(Block::Figure(sha.into(),alt.into(),caption.into()));
            i+=1;continue;
        }
        // 1. Fenced code block (``` or ~~~)
        if let Some((fence_char, fence_len, lang)) = parse_fence_open(trimmed) {
            i += 1;
            let mut code_lines = Vec::new();
            while i < lines.len() {
                if is_fence_close(lines[i].trim(), fence_char, fence_len) {
                    i += 1;
                    break;
                }
                code_lines.push(lines[i]);
                i += 1;
            }
            blocks.push(Block::CodeFence {
                lang,
                code: code_lines.join("\n"),
            });
            continue;
        }

        // 2. ATX Heading (# .. ####)
        if let Some((level, heading_raw)) = parse_heading_line(trimmed) {
            let inlines = parse_inlines(heading_raw);
            let plain = inlines_to_plain_text(&inlines);
            let id = unique_slug(&plain, used_ids);
            headings.push(TocHeading {
                level,
                id: id.clone(),
                text: plain,
            });
            blocks.push(Block::Heading { level, id, inlines });
            i += 1;
            continue;
        }

        // 3. Horizontal rule
        if is_horizontal_rule(trimmed) {
            blocks.push(Block::HorizontalRule);
            i += 1;
            continue;
        }

        // 4. Blockquote / Callout
        if trimmed.starts_with('>') {
            let mut quote_lines: Vec<String> = Vec::new();
            while i < lines.len() {
                let t = lines[i].trim_start();
                if let Some(rest) = t.strip_prefix('>') {
                    let cleaned = rest.strip_prefix(' ').unwrap_or(rest);
                    quote_lines.push(cleaned.to_owned());
                    i += 1;
                } else {
                    break;
                }
            }
            let (kind, start_idx) = detect_callout(&quote_lines);
            let inner_refs: Vec<&str> = quote_lines[start_idx..]
                .iter()
                .map(String::as_str)
                .collect();
            let mut dummy_headings = Vec::new();
            let inner_blocks = parse_blocks(&inner_refs, &mut dummy_headings, used_ids);
            blocks.push(Block::Blockquote {
                kind,
                blocks: inner_blocks,
            });
            continue;
        }

        // 5. GFM Table (header line + delimiter line)
        if i + 1 < lines.len()
            && looks_like_table_row(trimmed)
            && let Some(aligns) = parse_table_delimiter(lines[i + 1].trim())
        {
            let headers = split_table_cells(trimmed)
                .into_iter()
                .map(|c| parse_inlines(&c))
                .collect::<Vec<_>>();
            i += 2;
            let mut rows = Vec::new();
            while i < lines.len() {
                let rt = lines[i].trim();
                if rt.is_empty() || !looks_like_table_row(rt) {
                    break;
                }
                let mut cells = split_table_cells(rt)
                    .into_iter()
                    .map(|c| parse_inlines(&c))
                    .collect::<Vec<_>>();
                while cells.len() < headers.len() {
                    cells.push(Vec::new());
                }
                rows.push(cells);
                i += 1;
            }
            blocks.push(Block::Table {
                headers,
                aligns,
                rows,
            });
            continue;
        }

        // 6. Bullet / Checklist list
        if parse_bullet_line(raw).is_some() {
            let mut items = Vec::new();
            let mut any_checkbox = false;
            while i < lines.len() {
                if let Some(content) = parse_bullet_line(lines[i]) {
                    let (checked, text) = parse_checkbox_prefix(content);
                    if checked.is_some() {
                        any_checkbox = true;
                    }
                    let mut combined = text.to_owned();
                    i += 1;
                    // Gather indented continuation lines
                    while i < lines.len() {
                        let next = lines[i];
                        if next.trim().is_empty()
                            || parse_bullet_line(next).is_some()
                            || parse_ordered_line(next).is_some()
                            || parse_heading_line(next.trim()).is_some()
                            || parse_fence_open(next.trim()).is_some()
                        {
                            break;
                        }
                        if next.starts_with("  ") || next.starts_with('\t') {
                            combined.push(' ');
                            combined.push_str(next.trim());
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    items.push(ListItem {
                        checked,
                        inlines: parse_inlines(&combined),
                    });
                } else {
                    break;
                }
            }
            blocks.push(Block::BulletList {
                is_checklist: any_checkbox,
                items,
            });
            continue;
        }

        // 7. Numbered list
        if let Some((first_num, _)) = parse_ordered_line(raw) {
            let mut items = Vec::new();
            while i < lines.len() {
                if let Some((_, content)) = parse_ordered_line(lines[i]) {
                    let mut combined = content.to_owned();
                    i += 1;
                    while i < lines.len() {
                        let next = lines[i];
                        if next.trim().is_empty()
                            || parse_ordered_line(next).is_some()
                            || parse_bullet_line(next).is_some()
                            || parse_heading_line(next.trim()).is_some()
                            || parse_fence_open(next.trim()).is_some()
                        {
                            break;
                        }
                        if next.starts_with("  ") || next.starts_with('\t') {
                            combined.push(' ');
                            combined.push_str(next.trim());
                            i += 1;
                        } else {
                            break;
                        }
                    }
                    items.push(ListItem {
                        checked: None,
                        inlines: parse_inlines(&combined),
                    });
                } else {
                    break;
                }
            }
            blocks.push(Block::OrderedList {
                start: first_num,
                items,
            });
            continue;
        }

        // 8. Paragraph: collect until blank line or next block opener
        let mut para_lines = Vec::new();
        while i < lines.len() {
            let lt = lines[i].trim();
            if lt.is_empty() {
                break;
            }
            if !para_lines.is_empty()
                && ((cfg!(feature="diagrams") && pioneer_hub_contract::figure::parse(lt).is_some()) || parse_fence_open(lt).is_some()
                    || parse_heading_line(lt).is_some()
                    || is_horizontal_rule(lt)
                    || lt.starts_with('>')
                    || parse_bullet_line(lines[i]).is_some()
                    || parse_ordered_line(lines[i]).is_some()
                    || (i + 1 < lines.len()
                        && looks_like_table_row(lt)
                        && parse_table_delimiter(lines[i + 1].trim()).is_some()))
            {
                break;
            }
            para_lines.push(lt);
            i += 1;
        }
        let joined = para_lines.join(" ");
        blocks.push(Block::Paragraph(parse_inlines(&joined)));
    }

    blocks
}

fn parse_heading_line(trimmed: &str) -> Option<(u8, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let content = rest.trim().trim_end_matches('#').trim();
    let level = (hashes.min(4)) as u8;
    Some((level, content))
}

fn is_horizontal_rule(trimmed: &str) -> bool {
    let stripped: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if stripped.len() < 3 {
        return false;
    }
    let mut chars = stripped.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    matches!(first, '-' | '*' | '_') && chars.all(|c| c == first)
}

fn detect_callout(lines: &[String]) -> (CalloutKind, usize) {
    let Some(first) = lines.first() else {
        return (CalloutKind::Plain, 0);
    };
    let upper = first.trim().to_ascii_uppercase();
    let kind = match upper.as_str() {
        "[!NOTE]" => Some(CalloutKind::Note),
        "[!TIP]" => Some(CalloutKind::Tip),
        "[!IMPORTANT]" => Some(CalloutKind::Important),
        "[!WARNING]" => Some(CalloutKind::Warning),
        "[!CAUTION]" => Some(CalloutKind::Caution),
        _ => None,
    };
    match kind {
        Some(k) => (k, 1),
        None => (CalloutKind::Plain, 0),
    }
}

fn looks_like_table_row(trimmed: &str) -> bool {
    trimmed.contains('|')
}

fn split_table_cells(row: &str) -> Vec<String> {
    let trimmed = row.trim();
    let inner = trimmed
        .strip_prefix('|')
        .unwrap_or(trimmed)
        .strip_suffix('|')
        .unwrap_or(trimmed.strip_prefix('|').unwrap_or(trimmed));

    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut in_code = false;
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cur.push('|');
                let _ = chars.next();
            }
            '`' => {
                in_code = !in_code;
                cur.push(c);
            }
            '|' if !in_code => {
                cells.push(cur.trim().to_owned());
                cur.clear();
            }
            _ => cur.push(c),
        }
    }
    cells.push(cur.trim().to_owned());
    cells
}

fn parse_table_delimiter(trimmed: &str) -> Option<Vec<Align>> {
    if !trimmed.contains('|') {
        return None;
    }
    let cells = split_table_cells(trimmed);
    if cells.is_empty() {
        return None;
    }
    let mut aligns = Vec::with_capacity(cells.len());
    for cell in cells {
        let c = cell.trim();
        if c.is_empty() {
            return None;
        }
        let left_colon = c.starts_with(':');
        let right_colon = c.ends_with(':');
        let dashes = c.trim_matches(':');
        if dashes.len() < 3 || !dashes.chars().all(|ch| ch == '-') {
            return None;
        }
        let align = match (left_colon, right_colon) {
            (true, true) => Align::Center,
            (false, true) => Align::Right,
            _ => Align::Left,
        };
        aligns.push(align);
    }
    Some(aligns)
}

fn parse_bullet_line(raw: &str) -> Option<&str> {
    let t = raw.trim_start();
    if is_horizontal_rule(t) {
        return None;
    }
    let rest = t
        .strip_prefix("- ")
        .or_else(|| t.strip_prefix("* "))
        .or_else(|| t.strip_prefix("+ "))?;
    Some(rest.trim())
}

fn parse_checkbox_prefix(content: &str) -> (Option<bool>, &str) {
    if let Some(rest) = content.strip_prefix("[ ] ") {
        (Some(false), rest)
    } else if let Some(rest) = content
        .strip_prefix("[x] ")
        .or_else(|| content.strip_prefix("[X] "))
    {
        (Some(true), rest)
    } else {
        (None, content)
    }
}

fn parse_ordered_line(raw: &str) -> Option<(usize, &str)> {
    let t = raw.trim_start();
    let digit_len = t.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digit_len == 0 || digit_len > 6 {
        return None;
    }
    let num: usize = t[..digit_len].parse().ok()?;
    let after_digits = &t[digit_len..];
    let rest = after_digits
        .strip_prefix(". ")
        .or_else(|| after_digits.strip_prefix(") "))?;
    Some((num, rest.trim()))
}

// ---------------------------------------------------------------------------
// Inline Markdown Parser
// ---------------------------------------------------------------------------

fn parse_inlines(input: &str) -> Vec<Inline> {
    let mut out = Vec::new();
    let mut text_buf = String::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // 1. Backslash escape
        if bytes[i] == b'\\' && i + 1 < len {
            let next_ch = input[i + 1..].chars().next().unwrap_or('\\');
            if is_escapable(next_ch) {
                text_buf.push(next_ch);
                i += 1 + next_ch.len_utf8();
                continue;
            }
        }

        // 2. Inline code (`...`)
        if bytes[i] == b'`'
            && let Some((code, next_i)) = scan_inline_code(input, i)
        {
            flush_text(&mut text_buf, &mut out);
            out.push(Inline::Code(code));
            i = next_i;
            continue;
        }

        // 3. Markdown link: [label](url)
        if bytes[i] == b'['
            && let Some((label_raw, href, next_i)) = scan_markdown_link(input, i)
        {
            flush_text(&mut text_buf, &mut out);
            out.push(Inline::Link {
                label: parse_inlines(&label_raw),
                href,
            });
            i = next_i;
            continue;
        }

        // 4. Bare URL (http:// or https://)
        if (input[i..].starts_with("https://") || input[i..].starts_with("http://"))
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
            && let Some((url, next_i)) = scan_bare_url(input, i)
        {
            flush_text(&mut text_buf, &mut out);
            out.push(Inline::Link {
                label: vec![Inline::Text(url.clone())],
                href: url,
            });
            i = next_i;
            continue;
        }

        // 5. Bold + Italic (***...***)
        if input[i..].starts_with("***")
            && let Some((inner, next_i)) = scan_delimited(input, i, "***")
        {
            flush_text(&mut text_buf, &mut out);
            out.push(Inline::StrongEm(parse_inlines(inner)));
            i = next_i;
            continue;
        }

        // 6. Bold (**...** or __...__)
        if input[i..].starts_with("**")
            && let Some((inner, next_i)) = scan_delimited(input, i, "**")
        {
            flush_text(&mut text_buf, &mut out);
            out.push(Inline::Strong(parse_inlines(inner)));
            i = next_i;
            continue;
        }
        if input[i..].starts_with("__")
            && is_underscore_boundary_before(bytes, i)
            && let Some((inner, next_i)) = scan_delimited(input, i, "__")
            && is_underscore_boundary_after(bytes, next_i)
        {
            flush_text(&mut text_buf, &mut out);
            out.push(Inline::Strong(parse_inlines(inner)));
            i = next_i;
            continue;
        }

        // 7. Strikethrough (~~...~~)
        if input[i..].starts_with("~~")
            && let Some((inner, next_i)) = scan_delimited(input, i, "~~")
        {
            flush_text(&mut text_buf, &mut out);
            out.push(Inline::Strike(parse_inlines(inner)));
            i = next_i;
            continue;
        }

        // 8. Italic (*...* or word-bounded _..._)
        if bytes[i] == b'*'
            && !input[i..].starts_with("**")
            && let Some((inner, next_i)) = scan_single_emph(input, i, b'*')
        {
            flush_text(&mut text_buf, &mut out);
            out.push(Inline::Em(parse_inlines(inner)));
            i = next_i;
            continue;
        }
        if bytes[i] == b'_'
            && !input[i..].starts_with("__")
            && is_underscore_boundary_before(bytes, i)
            && let Some((inner, next_i)) = scan_single_emph(input, i, b'_')
            && is_underscore_boundary_after(bytes, next_i)
        {
            flush_text(&mut text_buf, &mut out);
            out.push(Inline::Em(parse_inlines(inner)));
            i = next_i;
            continue;
        }

        let ch = input[i..].chars().next().unwrap_or(' ');
        text_buf.push(ch);
        i += ch.len_utf8();
    }

    flush_text(&mut text_buf, &mut out);
    out
}

fn flush_text(buf: &mut String, out: &mut Vec<Inline>) {
    if !buf.is_empty() {
        out.push(Inline::Text(std::mem::take(buf)));
    }
}

fn is_escapable(c: char) -> bool {
    matches!(
        c,
        '\\' | '`' | '*' | '_' | '{' | '}' | '[' | ']' | '(' | ')' | '#' | '+' | '-' | '.' | '!' | '|' | '~'
    )
}

fn is_underscore_boundary_before(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || !(bytes[idx - 1].is_ascii_alphanumeric() || bytes[idx - 1] == b'_')
}

fn is_underscore_boundary_after(bytes: &[u8], idx: usize) -> bool {
    idx >= bytes.len() || !(bytes[idx].is_ascii_alphanumeric() || bytes[idx] == b'_')
}

fn scan_inline_code(input: &str, start: usize) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let mut ticks = 0;
    while start + ticks < bytes.len() && bytes[start + ticks] == b'`' {
        ticks += 1;
    }
    let content_start = start + ticks;
    let mut i = content_start;
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let mut close_ticks = 0;
            while i + close_ticks < bytes.len() && bytes[i + close_ticks] == b'`' {
                close_ticks += 1;
            }
            if close_ticks == ticks {
                let raw = &input[content_start..i];
                let trimmed = if raw.len() >= 2
                    && raw.starts_with(' ')
                    && raw.ends_with(' ')
                    && raw.chars().any(|c| c != ' ')
                {
                    &raw[1..raw.len() - 1]
                } else {
                    raw
                };
                return Some((trimmed.to_owned(), i + close_ticks));
            }
            i += close_ticks;
        } else {
            i += 1;
        }
    }
    None
}

fn scan_markdown_link(input: &str, start: usize) -> Option<(String, String, usize)> {
    let bytes = input.as_bytes();
    if bytes.get(start) != Some(&b'[') {
        return None;
    }
    let mut depth = 0usize;
    let mut i = start;
    let mut close_bracket = None;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                if depth == 0 {
                    close_bracket = Some(i);
                    break;
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    let cb = close_bracket?;
    if bytes.get(cb + 1) != Some(&b'(') {
        return None;
    }
    let mut paren_depth = 0usize;
    let mut j = cb + 1;
    let mut close_paren = None;
    while j < bytes.len() {
        match bytes[j] {
            b'\\' => j += 2,
            b'(' => {
                paren_depth += 1;
                j += 1;
            }
            b')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    close_paren = Some(j);
                    break;
                }
                j += 1;
            }
            _ => j += 1,
        }
    }
    let cp = close_paren?;
    let label = input[start + 1..cb].to_owned();
    let href_raw = input[cb + 2..cp].trim();
    let href = href_raw
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c| c == '<' || c == '>')
        .to_owned();
    if href.is_empty() {
        return None;
    }
    Some((label, href, cp + 1))
}

fn scan_bare_url(input: &str, start: usize) -> Option<(String, usize)> {
    let rest = &input[start..];
    let end_rel = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
        .unwrap_or(rest.len());
    let mut url = &rest[..end_rel];
    // Trim common trailing sentence punctuation
    while let Some(last) = url.chars().last() {
        let should_trim = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' => {
                let opens = url.chars().filter(|&c| c == '(').count();
                let closes = url.chars().filter(|&c| c == ')').count();
                closes > opens
            }
            ']' => {
                let opens = url.chars().filter(|&c| c == '[').count();
                let closes = url.chars().filter(|&c| c == ']').count();
                closes > opens
            }
            _ => false,
        };
        if should_trim {
            url = &url[..url.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    if url.len() <= "https://".len() {
        return None;
    }
    Some((url.to_owned(), start + url.len()))
}

fn scan_delimited<'a>(input: &'a str, start: usize, delim: &str) -> Option<(&'a str, usize)> {
    let dlen = delim.len();
    let content_start = start + dlen;
    let rest = input.get(content_start..)?;
    if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\t') {
        return None;
    }
    let rel = rest.find(delim)?;
    if rel == 0 {
        return None;
    }
    let inner = &rest[..rel];
    if inner.ends_with(' ') || inner.ends_with('\t') {
        return None;
    }
    Some((inner, content_start + rel + dlen))
}

fn scan_single_emph(input: &str, start: usize, delim: u8) -> Option<(&str, usize)> {
    let bytes = input.as_bytes();
    let content_start = start + 1;
    if content_start >= bytes.len() || bytes[content_start].is_ascii_whitespace() {
        return None;
    }
    let mut i = content_start;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == b'`'
            && let Some((_, next_i)) = scan_inline_code(input, i)
        {
            i = next_i;
            continue;
        }
        if bytes[i] == delim {
            if i == content_start || bytes[i - 1].is_ascii_whitespace() {
                return None;
            }
            // Skip double delimiter inside single emphasis
            if i + 1 < bytes.len() && bytes[i + 1] == delim {
                i += 2;
                continue;
            }
            return Some((&input[content_start..i], i + 1));
        }
        i += 1;
    }
    None
}

fn inlines_to_plain_text(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for item in inlines {
        match item {
            Inline::Text(t) | Inline::Code(t) => out.push_str(t),
            Inline::Strong(c)
            | Inline::Em(c)
            | Inline::StrongEm(c)
            | Inline::Strike(c)
            | Inline::Link { label: c, .. } => out.push_str(&inlines_to_plain_text(c)),
        }
    }
    out
}

fn slugify(text: &str) -> String {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if (ch.is_whitespace() || matches!(ch, '-' | '_' | '/' | '.' | ':')) && !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-').to_owned();
    if trimmed.is_empty() {
        "section".to_owned()
    } else {
        trimmed
    }
}

fn unique_slug(text: &str, used: &mut HashMap<String, usize>) -> String {
    let base = slugify(text);
    let count = used.entry(base.clone()).or_insert(0);
    *count += 1;
    if *count == 1 {
        base
    } else {
        format!("{base}-{}", *count)
    }
}

#[component]
fn Figure(project: String, sha: String, alt: String, caption: String) -> Element {
    let src = crate::api::hub_api_url(&format!(
        "api/assets/{sha}/content?project={}",
        crate::api::encode_param(&project)
    ));
    let mut zoom = use_signal(|| false);
    let mut missing = use_signal(|| false);
    let mut trigger = use_signal(|| None::<std::rc::Rc<MountedData>>);
    let mut close = move || {
        zoom.set(false);
        if let Some(el) = trigger() {
            spawn(async move {
                let _ = el.set_focus(true).await;
            });
        }
    };
    rsx! {
    figure{class:"hub-figure",
    if missing(){p{"Image unavailable — {alt}"}}else{
    button{title:"Enlarge image",onmounted:move|e|trigger.set(Some(e.data())),onclick:move |_|zoom.set(true),
    img{src:"{src}",alt:"{alt}",onerror:move |_|missing.set(true)}
    }}
    figcaption{"{caption}"}
    if zoom(){
    div{class:"hub-zoom",role:"dialog","aria-modal":"true","aria-label":"{caption}",onclick:move |_|close(),onkeydown:move|e|{
    if e.key()==Key::Escape{e.stop_propagation();close();}
    if e.key()==Key::Tab{e.prevent_default();}
    },
    button{onmounted:move|e|async move{let _=e.set_focus(true).await;},"Close"}
    img{src:"{src}",alt:"{alt}"} span{"{caption}"}
    }
    }
    }
    }
}
