//! Markdown for agent text and thinking: CommonMark (+ tables, strikethrough, task lists) through
//! pulldown-cmark, to HTML the row sets as its inner HTML.
//!
//! Safe by construction: raw HTML in the text is shown as text, never parsed; links get only
//! http(s)/mailto targets and open in a new tab (the page never navigates away). TeX delimiters
//! `\( … \)` and `\[ … \]` become inline and block code, so no backslash soup is shown and no maths
//! library is needed. Called on every streamed chunk: an unclosed fence or delimiter simply
//! renders as it stands until the rest arrives.

use pulldown_cmark::{CowStr, Event, Options, Parser, Tag, TagEnd, html};

pub fn to_html(src: &str) -> String {
    to_html_linked(src, &|_| None)
}

/// A file link's target: (href, path relative to the folder, absolute path).
pub type FileTarget = (String, String, String);

/// As [`to_html`], with file paths made links: inline code and plain words that `link` resolves
/// (a path relative to the session's folder, or absolute inside it, with an optional `:line`), and
/// markdown links to local paths. Code blocks and the text of web links are left alone.
///
/// Each code block gets a Copy icon always shown at its top right (see [`COPY_BUTTON`] and [`COPY_ICON`]).
pub fn to_html_linked(src: &str, link: &dyn Fn(&str) -> Option<FileTarget>) -> String {
    render(src, link, true, None, true)
}

/// A Markdown file read formatted in Code: its own links to files (`[text](path)`) are
/// file links through `link`, and its images load through `image` (a path in the page to an
/// address, `None` keeps the alt text). Inline code and plain words are left as written: a page's
/// paths are not checked against the folder as an agent's are.
pub fn to_html_page(src: &str, link: &dyn Fn(&str) -> Option<FileTarget>, image: &dyn Fn(&str) -> Option<String>) -> String {
    render(src, link, false, Some(image), false)
}

/// The class of a code block's Copy button (the `code-copy` development flag;: "this type of
/// stuff should have copy helpers"). The block and its button sit in a `div.code-block`; the button holds the
/// block's whole text in `data-code` (the real text: in a Safe-Share window `markdown`'s masking is only what is
/// drawn, and [`crate::safeshare::copy_text`] decides what is copied), and `md_click` copies it.
pub const COPY_BUTTON: &str = "code-copy";

/// The class the button has too when it is the copy icon (`copy-icon-always-shown`): always shown, the icon in place
/// of the word, "Copy" its tooltip and label, the word Copied a moment after a click and then the icon again.
pub const COPY_ICON_CLASS: &str = "code-copy-icon";

/// The standard copy icon (two overlapping squares), drawn as the Editor's icons are (16 by 16, a 1.3 line).
pub const COPY_ICON: &str = r#"<svg class="code-copy-svg" viewBox="0 0 16 16" width="14" height="14" aria-hidden="true"><g fill="none" stroke="currentColor" stroke-width="1.3"><rect x="5.5" y="5.5" width="8.5" height="8.5" rx="1.5"/><path d="M10.5 3.5v-.5a1.5 1.5 0 0 0-1.5-1.5H3a1.5 1.5 0 0 0-1.5 1.5v6a1.5 1.5 0 0 0 1.5 1.5h.5"/></g></svg>"#;

/// What a code block's Copy gives: its text as written, less the line end before the closing fence (the fence's
/// own, not the block's); every other character, a blank last line included, is kept.
pub fn code_block_text(raw: &str) -> &str {
    raw.strip_suffix('\n').unwrap_or(raw)
}

fn render(src: &str, link: &dyn Fn(&str) -> Option<FileTarget>, words: bool, image: Option<&dyn Fn(&str) -> Option<String>>, copy: bool) -> String {
    let src = tex_to_code(src);
    // Safe-Share: in a window that is on, the words and code are masked before they become the page
    // (tokens in the quiet colour); the formatting itself is never touched.
    let mk = crate::safeshare::masker();
    // Token numbers restart in each message: one render is one message.
    let _scope = mk.as_deref().map(|m| m.enter(None));
    let shown = |t: &str| -> String {
        match &mk {
            Some(m) => crate::safeshare::html_pieces(m, t, escape_text).unwrap_or_else(|| escape_text(t)),
            None => escape_text(t),
        }
    };
    let opts = Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let file_a = |word: &str| -> Option<String> {
        if !crate::links::looks_like_path(word) {
            return None;
        }
        let stripped = crate::links::strip_file_scheme(word);
        let (path, line, end) = crate::links::split_line_range(&stripped);
        let (href, rel, abs) = link(path)?;
        let title_suffix = match (line, end) {
            (Some(s), Some(e)) => format!(":{s}-{e}"),
            (Some(s), None) => format!(":{s}"),
            _ => String::new(),
        };
        Some(format!(
            r#"<a class="file-link" href="{}" data-rel="{}" data-abs="{}"{} title="{}{}">"#,
            escape_attr(&href),
            escape_attr(&rel),
            escape_attr(&abs),
            line.map(|l| format!(r#" data-line="{l}""#)).unwrap_or_default(),
            escape_attr(&rel),
            title_suffix,
        ))
    };
    let web_code_a = |raw: &str| -> Option<String> {
        let u = raw.trim();
        if u.chars().any(char::is_whitespace) {
            return None;
        }
        let after = u.strip_prefix("https://").or_else(|| u.strip_prefix("http://"))?;
        let host = after.split(['/', '?', '#']).next().unwrap_or("");
        if host.is_empty() {
            return None;
        }
        Some(format!(
            r#"<a class="web-link" href="{}" target="_blank" rel="noopener noreferrer">"#,
            escape_attr(u),
        ))
    };
    // What each link start was: a web link, a file link, or dropped markup.
    let mut link_stack: Vec<&'static str> = Vec::new();
    let mut in_code_block = false;
    // Active image stack: `Some((src, alt_buf))` when buffering plain alt text for a rendered `<img>`,
    // `None` for dropped images (chat mode / blocked URL / nested image inside an image's alt text).
    let mut image_stack: Vec<Option<(String, String)>> = Vec::new();
    let mut in_rendered_image = 0usize;
    // Adjacent text events are joined first: the parser may split a run of text (a URL with `_` or
    // `&` in it, say), and words are found across the whole run.
    let mut merged: Vec<Event> = Vec::new();
    for ev in Parser::new_ext(&src, opts) {
        match (merged.last_mut(), ev) {
            (Some(Event::Text(prev)), Event::Text(t)) => {
                let joined = format!("{prev}{t}");
                *prev = CowStr::from(joined);
            }
            (_, ev) => merged.push(ev),
        }
    }
    // Each code block's own text, in order, for its Copy button (read before anything is masked or linked).
    let mut block_texts: Vec<String> = Vec::new();
    if copy {
        let mut inside: Option<String> = None;
        for ev in &merged {
            match ev {
                Event::Start(Tag::CodeBlock(_)) => inside = Some(String::new()),
                Event::Text(t) => {
                    if let Some(b) = inside.as_mut() {
                        b.push_str(t);
                    }
                }
                Event::End(TagEnd::CodeBlock) => block_texts.push(inside.take().unwrap_or_default()),
                _ => {}
            }
        }
    }
    let safe_img_src = |src: &str| -> bool {
        let s = src.trim();
        !s.is_empty()
            && (s.starts_with('/')
                || s.starts_with("http://")
                || s.starts_with("https://")
                || s.starts_with("blob:"))
    };
    let events = merged.into_iter().map(|ev| {
        // While inside a rendered image, buffer only plain alt text (`Text` / `Code`, breaks -> space)
        // and ignore all nested markup/tags so nothing can ever break out of the `alt="..."` attribute.
        if in_rendered_image > 0 {
            return match ev {
                Event::Start(Tag::Image { .. }) => {
                    image_stack.push(None);
                    Event::Text(CowStr::from(""))
                }
                Event::End(TagEnd::Image) => match image_stack.pop() {
                    Some(Some((src, alt))) => {
                        in_rendered_image -= 1;
                        let alt_shown = match &mk {
                            Some(m) => m.mask(&alt).into_owned(),
                            None => alt,
                        };
                        Event::InlineHtml(CowStr::from(format!(
                            r#"<img class="md-img" src="{}" alt="{}">"#,
                            escape_attr(&src),
                            escape_attr(&alt_shown),
                        )))
                    }
                    _ => Event::Text(CowStr::from("")),
                },
                Event::Text(t) | Event::Code(t) => {
                    if let Some((_, buf)) = image_stack.iter_mut().rev().find_map(|s| s.as_mut()) {
                        buf.push_str(&t);
                    }
                    Event::Text(CowStr::from(""))
                }
                Event::SoftBreak | Event::HardBreak => {
                    if let Some((_, buf)) = image_stack.iter_mut().rev().find_map(|s| s.as_mut()) {
                        buf.push(' ');
                    }
                    Event::Text(CowStr::from(""))
                }
                _ => Event::Text(CowStr::from("")),
            };
        }
        match ev {
            // Raw HTML from the agent is text, not markup.
            Event::Html(h) | Event::InlineHtml(h) => Event::Text(h),
            Event::Start(Tag::CodeBlock(k)) => {
                in_code_block = true;
                Event::Start(Tag::CodeBlock(k))
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code_block = false;
                Event::End(TagEnd::CodeBlock)
            }
            Event::Start(Tag::Link { dest_url, .. }) => {
                if ["http://", "https://", "mailto:"].iter().any(|p| dest_url.starts_with(p)) {
                    link_stack.push("web");
                    Event::InlineHtml(CowStr::from(format!(
                        r#"<a href="{}" target="_blank" rel="noopener noreferrer">"#,
                        escape_attr(&dest_url)
                    )))
                } else if let Some(a) = file_a(&dest_url) {
                    link_stack.push("file");
                    Event::InlineHtml(CowStr::from(a))
                } else {
                    link_stack.push("none");
                    Event::Text(CowStr::from(""))
                }
            }
            Event::End(TagEnd::Link) => match link_stack.pop() {
                Some("web") | Some("file") => Event::InlineHtml(CowStr::from("</a>")),
                _ => Event::Text(CowStr::from("")),
            },
            // Images are not fetched in a chat; their alt text stays. A page in Code shows its own.
            Event::Start(Tag::Image { dest_url, .. }) => {
                let raw_lower = dest_url.trim().to_ascii_lowercase();
                let blocked_scheme = raw_lower.starts_with("javascript:")
                    || raw_lower.starts_with("vbscript:")
                    || raw_lower.starts_with("data:");
                match (!blocked_scheme)
                    .then(|| image.and_then(|f| f(&dest_url)))
                    .flatten()
                    .filter(|s| safe_img_src(s))
                {
                    Some(src) => {
                        in_rendered_image += 1;
                        image_stack.push(Some((src, String::new())));
                        Event::Text(CowStr::from(""))
                    }
                    None => {
                        image_stack.push(None);
                        Event::Text(CowStr::from(""))
                    }
                }
            }
            Event::End(TagEnd::Image) => {
                let _ = image_stack.pop();
                Event::Text(CowStr::from(""))
            }
            Event::Code(c) if !words && link_stack.is_empty() => Event::Code(c),
            Event::Text(t) if !words => Event::Text(t),
            Event::Code(c) if link_stack.is_empty() => {
                if let Some(a) = web_code_a(&c) {
                    Event::InlineHtml(CowStr::from(format!("{a}<code>{}</code></a>", shown(&c))))
                } else if let Some(a) = file_a(&c) {
                    // Safe-Share: a file link is a path the Editor knows: it reads by the one rule for paths.
                    let inner = match &mk {
                        Some(m) => {
                            let stripped = crate::links::strip_file_scheme(&c);
                            let (p, line, end) = crate::links::split_line_range(&stripped);
                            let at = link(p).map(|(_, rel, abs)| abs.strip_suffix(rel.as_str()).unwrap_or("").to_owned()).unwrap_or_default();
                            let masked = m.mask_rel(&at, p, true);
                            escape_text(&match (line, end) {
                                (Some(s), Some(e)) => format!("{masked}:{s}-{e}"),
                                (Some(s), None) => format!("{masked}:{s}"),
                                _ => masked,
                            })
                        }
                        None => escape_text(&c),
                    };
                    Event::InlineHtml(CowStr::from(format!("{a}<code>{inner}</code></a>")))
                } else {
                    Event::Code(c)
                }
            }
            Event::Text(t) if link_stack.is_empty() && !in_code_block && mk.is_none() => {
                let linked = linkify_words(&t, &file_a);
                match linked {
                    Some(html) => Event::InlineHtml(CowStr::from(html)),
                    None => Event::Text(t),
                }
            }
            other => other,
        }
    });
    // Safe-Share: every word and code left as text is masked here.
    let masking = mk.is_some();
    let events = events.map(|ev| match ev {
        Event::Text(t) if masking => Event::InlineHtml(CowStr::from(shown(&t))),
        Event::Code(c) if masking => Event::InlineHtml(CowStr::from(format!("<code>{}</code>", shown(&c)))),
        other => other,
    });
    let mut out = String::with_capacity(src.len() * 3 / 2);
    if !copy {
        html::push_html(&mut out, events);
        return out;
    }
    let mut block = 0usize;
    let events = events.flat_map(|ev| -> Vec<Event> {
        match ev {
            Event::Start(Tag::CodeBlock(k)) => {
                vec![Event::Html(CowStr::from("<div class=\"code-block code-block-icon\">")), Event::Start(Tag::CodeBlock(k))]
            }
            Event::End(TagEnd::CodeBlock) => {
                let text = block_texts.get(block).map(String::as_str).unwrap_or("");
                block += 1;
                vec![Event::End(TagEnd::CodeBlock), Event::Html(CowStr::from(copy_button(code_block_text(text)) + "</div>\n"))]
            }
            other => vec![other],
        }
    });
    html::push_html(&mut out, events);
    out
}

/// A code block's Copy button: a real button (Tab reaches it, Enter and Space press it), showing the copy icon
/// with "Copy" as its tooltip.
fn copy_button(text: &str) -> String {
    let code = escape_attr(text).replace('\r', "&#13;");
    format!(r#"<button type="button" class="{COPY_BUTTON} {COPY_ICON_CLASS}" aria-label="Copy" title="Copy" data-code="{code}">{COPY_ICON}</button>"#)
}

fn escape_text(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// Plain text with the words that are file paths made links; `None` if there are none.
fn linkify_words(text: &str, file_a: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 32);
    let mut any = false;
    let mut word_start = None;
    let flush = |out: &mut String, any: &mut bool, word: &str| {
        // Wrapping punctuation stays outside the link: (greet.py:2), "a.html", end of a sentence.
        let lead = word.len() - word.trim_start_matches(['(', '[', '"', '\'', '<']).len();
        // A bare web address: http(s):// or www., a web link (never a file link).
        if let Some((href, url_end)) = web_url(&word[lead..]) {
            let end = lead + url_end;
            *any = true;
            out.push_str(&escape_text(&word[..lead]));
            out.push_str(&format!(r#"<a class="web-link" href="{}" target="_blank" rel="noopener noreferrer">"#, escape_attr(&href)));
            out.push_str(&escape_text(&word[lead..end]));
            out.push_str("</a>");
            out.push_str(&escape_text(&word[end..]));
            return;
        }
        let core_end = word.trim_end_matches([')', ']', '"', '\'', '>', ',', ';', '.', ':', '!', '?']).len();
        let core = &word[lead..core_end.max(lead)];
        match (core.is_empty(), file_a(core)) {
            (false, Some(a)) => {
                *any = true;
                out.push_str(&escape_text(&word[..lead]));
                out.push_str(&a);
                out.push_str(&escape_text(core));
                out.push_str("</a>");
                out.push_str(&escape_text(&word[core_end.max(lead)..]));
            }
            _ => out.push_str(&escape_text(word)),
        }
    };
    for (i, c) in text.char_indices() {
        if c.is_whitespace() {
            if let Some(st) = word_start.take() {
                flush(&mut out, &mut any, &text[st..i]);
            }
            out.push_str(&escape_text(&c.to_string()));
        } else if word_start.is_none() {
            word_start = Some(i);
        }
    }
    if let Some(st) = word_start {
        flush(&mut out, &mut any, &text[st..]);
    }
    any.then_some(out)
}

/// A bare web address at the start of `w`: its href and where it ends (in bytes). Trailing
/// `.,;:!?'"` and closing brackets with no opening one inside the address stay outside it.
fn web_url(w: &str) -> Option<(String, usize)> {
    let lower = w.to_ascii_lowercase();
    let scheme = ["http://", "https://"].into_iter().find(|p| lower.starts_with(p)).map(|p| p.len());
    let www = scheme.is_none() && lower.starts_with("www.");
    let body_from = match (scheme, www) {
        (Some(n), _) => n,
        (None, true) => 4,
        (None, false) => return None,
    };
    let mut end = w.len();
    loop {
        let core = &w[..end];
        let Some(last) = core.chars().last() else { return None };
        let drop = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' | '>' | '*' | '_' => true,
            ')' => core.matches('(').count() < core.matches(')').count(),
            ']' => core.matches('[').count() < core.matches(']').count(),
            '}' => core.matches('{').count() < core.matches('}').count(),
            _ => false,
        };
        if !drop {
            break;
        }
        end -= last.len_utf8();
    }
    // A host is needed: something after the scheme (or after `www.`) that isn't only punctuation.
    let host = &w[body_from.min(end)..end];
    if !host.chars().next().is_some_and(|c| c.is_alphanumeric() || c == '[') {
        return None;
    }
    let shown = &w[..end];
    let href = if www { format!("https://{shown}") } else { shown.to_owned() };
    Some((href, end))
}

fn escape_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}

/// `\( x \)` → `` `x` ``; `\[ x \]` on one line → a fenced block; a `\[` line … `\]` line → a
/// fenced block. Fenced code and inline code spans are left alone.
fn tex_to_code(src: &str) -> String {
    let mut out = String::with_capacity(src.len() + 16);
    let mut in_fence = false;
    let mut in_display = false;
    for (i, line) in src.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let t = line.trim();
        if !in_display && (t.starts_with("```") || t.starts_with("~~~")) {
            in_fence = !in_fence;
            out.push_str(line);
            continue;
        }
        if in_fence {
            out.push_str(line);
            continue;
        }
        if in_display {
            if t == "\\]" {
                out.push_str("```");
                in_display = false;
            } else {
                out.push_str(line);
            }
            continue;
        }
        if t == "\\[" {
            out.push_str("```");
            in_display = true;
            continue;
        }
        out.push_str(&inline_tex(line));
    }
    out
}

/// Common TeX commands as the characters they stand for, so maths in a code span reads as maths.
const TEX: &[(&str, &str)] = &[
    ("\\times", "×"), ("\\cdot", "·"), ("\\div", "÷"), ("\\pm", "±"), ("\\mp", "∓"),
    ("\\leq", "≤"), ("\\geq", "≥"), ("\\le", "≤"), ("\\ge", "≥"), ("\\neq", "≠"),
    ("\\approx", "≈"), ("\\equiv", "≡"), ("\\to", "→"), ("\\rightarrow", "→"),
    ("\\Rightarrow", "⇒"), ("\\leftarrow", "←"), ("\\infty", "∞"), ("\\sqrt", "√"),
    ("\\sum", "∑"), ("\\prod", "∏"), ("\\int", "∫"), ("\\partial", "∂"), ("\\in", "∈"),
    ("\\alpha", "α"), ("\\beta", "β"), ("\\gamma", "γ"), ("\\delta", "δ"), ("\\epsilon", "ε"),
    ("\\theta", "θ"), ("\\lambda", "λ"), ("\\mu", "μ"), ("\\pi", "π"), ("\\sigma", "σ"),
    ("\\phi", "φ"), ("\\omega", "ω"), ("\\Delta", "Δ"), ("\\Sigma", "Σ"), ("\\Omega", "Ω"),
    ("\\,", " "), ("\\;", " "), ("\\quad", "  "), ("\\left", ""), ("\\right", ""),
];

/// Replace the commands above (longest names first in the table where prefixes clash), only when
/// the command is not followed by another letter (`\\in` must not eat `\\infty`).
fn tex_symbols(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    'scan: while let Some(c) = rest.chars().next() {
        if c == '\\' {
            for (cmd, sym) in TEX {
                if let Some(after) = rest.strip_prefix(cmd) {
                    let letter_follows = after.chars().next().is_some_and(|n| n.is_ascii_alphabetic());
                    if !letter_follows || !cmd[1..].chars().all(|x| x.is_ascii_alphabetic()) {
                        out.push_str(sym);
                        rest = after;
                        continue 'scan;
                    }
                }
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

fn code_span(inner: &str) -> String {
    let inner = tex_symbols(inner.trim());
    let inner = inner.trim();
    if inner.contains('`') { format!("`` {inner} ``") } else { format!("`{inner}`") }
}

fn inline_tex(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while !rest.is_empty() {
        // Leave inline code spans as they are.
        if rest.starts_with('`') {
            let ticks = rest.chars().take_while(|&c| c == '`').count();
            let fence = &rest[..ticks];
            if let Some(end) = rest[ticks..].find(fence) {
                let stop = ticks + end + ticks;
                out.push_str(&rest[..stop]);
                rest = &rest[stop..];
                continue;
            }
            out.push_str(rest);
            break;
        }
        if let Some((open_len, inner, close_at, block)) = tex_at(rest) {
            if block {
                out.push_str(&format!("\n```\n{}\n```\n", tex_symbols(inner.trim())));
            } else {
                out.push_str(&code_span(inner));
            }
            rest = &rest[close_at + open_len..];
            continue;
        }
        // An inline delimiter still streaming: the rest of the line is its code span until the
        // close arrives, so the backslashes never flash.
        if let Some(body) = rest.strip_prefix("\\(") {
            if !body.trim().is_empty() {
                out.push_str(&code_span(body));
            }
            break;
        }
        // Anything else as it stands.
        let c = rest.chars().next().unwrap_or(' ');
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

/// A closed `\( … \)` or `\[ … \]` at the start of `s`: (delimiter length, inner, index of the
/// closing delimiter, display?).
fn tex_at(s: &str) -> Option<(usize, &str, usize, bool)> {
    for (open, close, block) in [("\\(", "\\)", false), ("\\[", "\\]", true)] {
        if let Some(body) = s.strip_prefix(open) {
            if let Some(end) = body.find(close) {
                return Some((2, &body[..end], 2 + end, block));
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tex_becomes_code() {
        assert_eq!(tex_to_code(r"2. \(17 \times 20 = 340\)"), "2. `17 × 20 = 340`");
        assert_eq!(tex_to_code(r"so \(x \in A, \infty\)"), "so `x ∈ A, ∞`");
        assert_eq!(tex_to_code(r"2. \(17 \times 3"), "2. `17 × 3`");
        assert_eq!(tex_to_code("a\n\\[\nx^2\n\\]\nb"), "a\n```\nx^2\n```\nb");
        assert_eq!(tex_to_code(r"`\(kept\)` and \(x\)"), r"`\(kept\)` and `x`");
        assert_eq!(tex_to_code("```\n\\(x\\)\n```"), "```\n\\(x\\)\n```");
    }

    #[test]
    fn html_is_safe() {
        let h = to_html("<script>alert(1)</script>\n\nsee <b>x</b> [x](javascript:alert(1)) [y](https://a.b)");
        assert!(!h.contains("<script>") && !h.contains("<b>"), "{h}");
        assert!(!h.contains("href=\"javascript:"), "{h}");
        assert!(h.contains(r#"<a href="https://a.b" target="_blank" rel="noopener noreferrer">y</a>"#), "{h}");
    }

    #[test]
    fn file_links() {
        let link = |p: &str| (p == "helloworld.html" || p == "greet.py")
            .then(|| (format!("/files/s/{p}"), p.to_owned(), format!("/abs/{p}")));
        let h = to_html_linked("Open `helloworld.html`, see greet.py:2. Not ../secret.txt or https://a.b/c.html.", &link);
        assert!(h.contains(r#"<a class="file-link" href="/files/s/helloworld.html" data-rel="helloworld.html" data-abs="/abs/helloworld.html" title="helloworld.html"><code>helloworld.html</code></a>"#), "{h}");
        assert!(h.contains(r#"data-rel="greet.py" data-abs="/abs/greet.py" data-line="2" title="greet.py:2">greet.py:2</a>."#), "{h}");
        assert!(!h.contains("secret.txt\""), "{h}");
        let h = to_html_linked("[the page](helloworld.html) and\n```\ngreet.py\n```", &link);
        assert!(h.contains(r#"class="file-link" href="/files/s/helloworld.html""#), "{h}");
        assert_eq!(h.matches("file-link").count(), 1, "nothing linked inside a code block: {h}");
    }

    fn web(h: &str) -> Vec<(String, String)> {
        // (href, text) of each web link in the HTML.
        let mut out = vec![];
        for part in h.split("<a ").skip(1) {
            if !part.contains("target=\"_blank\"") {
                continue;
            }
            let href = part.split("href=\"").nth(1).unwrap().split('"').next().unwrap().to_owned();
            let text = part.split('>').nth(1).unwrap().split("</a").next().unwrap().to_owned();
            out.push((href, text));
        }
        out
    }

    #[test]
    fn bare_urls_become_web_links() {
        let u = "http://localhost:8096/docs-from-sessions.html";
        let pair = (u.to_owned(), u.to_owned());
        // On its own line, inside bold, inside italic, in a list item and a table cell.
        assert_eq!(web(&to_html(u)), vec![pair.clone()]);
        assert_eq!(web(&to_html(&format!("**{u}**"))), vec![pair.clone()]);
        assert!(to_html(&format!("**{u}**")).contains("<strong><a class=\"web-link\""));
        assert_eq!(web(&to_html(&format!("see _{u}_ now"))), vec![pair.clone()]);
        assert_eq!(web(&to_html(&format!("- one\n- {u}\n"))), vec![pair.clone()]);
        assert_eq!(web(&to_html(&format!("| a | b |\n|---|---|\n| x | {u} |\n"))), vec![pair.clone()]);
        // Trailing punctuation and unbalanced brackets stay outside; balanced ones stay in.
        assert_eq!(web(&to_html(&format!("Open {u}."))), vec![pair.clone()]);
        assert_eq!(web(&to_html(&format!("Open {u}, then {u}!"))), vec![pair.clone(), pair.clone()]);
        assert_eq!(web(&to_html(&format!("(at {u})"))), vec![pair.clone()]);
        let wiki = "https://en.wikipedia.org/wiki/Rust_(programming_language)";
        assert_eq!(web(&to_html(&format!("see {wiki}."))), vec![(wiki.to_owned(), wiki.to_owned())]);
        // www. gets https; query strings and underscores survive.
        assert_eq!(web(&to_html("go to www.example.com/a_b?x=1&y=2 today")),
            vec![("https://www.example.com/a_b?x=1&amp;y=2".to_owned(), "www.example.com/a_b?x=1&amp;y=2".to_owned())]);
        // Backticked http(s):// URLs become clickable web links; fenced code blocks never link.
        let inline_u = to_html(&format!("`{u}`"));
        assert!(inline_u.contains(&format!(r#"<a class="web-link" href="{u}" target="_blank" rel="noopener noreferrer"><code>{u}</code></a>"#)), "{inline_u}");
        assert!(web(&to_html(&format!("```\n{u}\n```\n"))).is_empty());
        // file:// links and line-range suffixes (#L10-L20 / :10-20) resolve cleanly as file links.
        let file_res = |p: &str| (p == "/abs/notes.md" || p == "src/app.rs")
            .then(|| ("/files/s/notes.md".to_owned(), "notes.md".to_owned(), "/abs/notes.md".to_owned()));
        let fhtml = to_html_linked("[notes.md](file:///abs/notes.md#L10-L20) and `src/app.rs:10-20`", &file_res);
        assert!(fhtml.contains(r#"class="file-link" href="/files/s/notes.md" data-rel="notes.md" data-abs="/abs/notes.md" data-line="10" title="notes.md:10-20">notes.md</a>"#), "{fhtml}");
        assert!(fhtml.contains(r#"data-line="10" title="notes.md:10-20"><code>src/app.rs:10-20</code></a>"#), "{fhtml}");
        // Only http(s): no other schemes, no bare scheme.
        assert!(web(&to_html("javascript:alert(1) ftp://x.org file:///etc/passwd")).is_empty());
        assert!(web(&to_html("just http:// alone")).is_empty());
        // A markdown link stays one link (no link inside its text).
        assert_eq!(web(&to_html(&format!("[{u}]({u})"))), vec![pair.clone()]);
        // Escaped: a quote can't break out of the href.
        assert!(to_html("https://x.org/a\"onmouseover=\"x").contains("href=\"https://x.org/a&quot;onmouseover=&quot;x\""));
    }

    #[test]
    fn urls_and_file_paths_stay_apart() {
        let link = |p: &str| (p == "src/greet.py").then(|| ("/files/s/src/greet.py".to_owned(), p.to_owned(), format!("/r/{p}")));
        let h = to_html_linked("Edit src/greet.py, then open http://localhost:8096/src/greet.py.", &link);
        assert_eq!(h.matches("class=\"file-link\"").count(), 1, "{h}");
        assert_eq!(web(&h), vec![("http://localhost:8096/src/greet.py".to_owned(), "http://localhost:8096/src/greet.py".to_owned())]);
    }

    #[test]
    fn a_page_in_code_links_its_files_and_shows_its_images() {
        let link = |p: &str| (!p.contains("..")).then(|| (format!("#{p}"), p.to_owned(), format!("/w/{p}")));
        let image = |p: &str| (!p.starts_with("http")).then(|| format!("/folder-files/77/{p}"));
        let h = to_html_page("# T\n\nSee [the map](docs/map.md), `greet.py` and greet.py.\n\n![a \"shot\"](img/s.png)\n\n![far](https://x.y/z.png)\n\n<b>raw</b>", &link, &image);
        assert!(h.contains(r#"<a class="file-link" href="&#35;docs/map.md""#) || h.contains(r#"data-rel="docs/map.md""#), "{h}");
        assert!(!h.contains(r#"data-rel="greet.py""#), "inline code and words are not linked in a page: {h}");
        assert!(h.contains(r#"<img class="md-img" src="/folder-files/77/img/s.png" alt="a &quot;shot&quot;">"#), "{h}");
        assert!(!h.contains("x.y/z.png") && h.contains("far"), "a web image is not fetched; its alt stays: {h}");
        assert!(h.contains("&lt;b&gt;raw&lt;/b&gt;"), "{h}");
        // The chat's renderer is unchanged: no images.
        assert!(!to_html_linked("![a](img/s.png)", &link).contains("<img"));
    }

    /// The block texts a render's Copy buttons hold, as the page reads `data-code` back (entities decoded).
    fn copies(h: &str) -> Vec<String> {
        h.split(r#"data-code=""#)
            .skip(1)
            .map(|r| r[..r.find('"').unwrap()].replace("&#13;", "\r").replace("&quot;", "\"").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&"))
            .collect()
    }

    #[test]
    fn code_copy_off_for_page_renders_plain_blocks() {
        let src = "Run:\n\n```sh\nls -la\n```\n\nand `inline`\n";
        let off = render(src, &|_| None, true, None, false);
        assert!(!off.contains("code-copy") && !off.contains("code-block"), "{off}");
        assert!(off.contains(r#"<pre><code class="language-sh">ls -la"#), "{off}");
    }

    #[test]
    fn code_copy_puts_an_icon_button_on_every_block_with_its_whole_text() {
        let long = format!("curl -fsSL https://example.org/install.sh | bash -s -- --prefix=\"$HOME/.local\" {} && echo '<done> & ok'", "x".repeat(400));
        let src = format!("Three commands:\n\n```bash\n{long}\n```\n\n```\nsudo systemctl restart a\n\n```\n\n    indented one\n    two\n\nText with `inline code` only.\n");
        let h = to_html(&src);
        assert_eq!(h.matches(r#"<div class="code-block code-block-icon">"#).count(), 3, "{h}");
        assert_eq!(h.matches(r#"<button type="button" class="code-copy code-copy-icon" aria-label="Copy" title="Copy""#).count(), 3, "{h}");
        assert_eq!(h.matches(COPY_ICON).count(), 3, "{h}");
        // Whole text; the fence's own line end dropped, a blank last line of the block's own kept.
        assert_eq!(copies(&h), vec![long.clone(), "sudo systemctl restart a\n".to_owned(), "indented one\ntwo".to_owned()]);
        // The block itself is drawn as before, inside the wrapper; inline code has no button.
        assert!(h.contains("<div class=\"code-block code-block-icon\">\n<pre><code class=\"language-bash\">curl"), "{h}");
        assert!(h.contains("<code>inline code</code>") && !h.contains("inline code\">"), "{h}");
        // A file path inside a block is not linked, and the button does not change that.
        assert!(!h.contains("file-link"), "{h}");
    }

    #[test]
    fn code_copy_while_streaming_and_with_raw_characters() {
        // An unclosed fence (still streaming): its button holds what has come so far.
        let h = to_html("```py\nprint(1)\nprint(");
        assert_eq!(copies(&h), vec!["print(1)\nprint(".to_owned()]);
        assert!(h.trim_end().ends_with("</button></div>"), "{h}");
        // A carriage return and quotes survive the attribute exactly.
        let h = to_html("```\na\r\nb \"q\" </pre>\n```\n");
        assert_eq!(copies(&h).len(), 1);
        assert!(!h.contains("</pre>\"") && h.contains("&lt;/pre&gt;"), "{h}");
        assert_eq!(code_block_text("a\n\n"), "a\n");
        assert_eq!(code_block_text("a"), "a");
    }

    #[test]
    fn image_alt_buffers_plain_text_and_blocks_attribute_breakout_xss() {
        let link = |_: &str| None;
        let image = |p: &str| Some(format!("/folder-files/77/{p}"));

        // Inline code with quotes/onerror inside alt must stay escaped inside one alt attribute.
        let h = to_html_page(r#"![`x" onerror=alert(1)`](img.png)"#, &link, &image);
        assert_eq!(
            h.trim(),
            r#"<p><img class="md-img" src="/folder-files/77/img.png" alt="x&quot; onerror=alert(1)"></p>"#
        );
        assert!(!h.contains("<code>") && !h.contains("\" onerror="), "{h}");

        // Nested emphasis, raw HTML, links, and line breaks inside alt collapse to escaped plain text.
        let nested = to_html_page(
            "![*bold* <b>tag</b> [lnk](https://example.org)\nnext](pic.png)",
            &link,
            &image,
        );
        assert_eq!(
            nested.trim(),
            r#"<p><img class="md-img" src="/folder-files/77/pic.png" alt="bold tag lnk next"></p>"#
        );
        assert!(!nested.contains("<em>") && !nested.contains("<a ") && !nested.contains("<b>"), "{nested}");

        // javascript: / vbscript: URLs are never emitted as `<img src=...>` even if an image resolver returns them.
        let permissive_img = |p: &str| Some(p.to_owned());
        let js_img = to_html_page("![click](javascript:alert(1))", &link, &permissive_img);
        assert!(!js_img.contains("<img") && !js_img.contains("javascript:"), "{js_img}");
    }

    #[test]
    fn markdown_renders() {
        let h = to_html("### Steps\n\n1. **one**\n2. `two`\n\n```rust\nfn x() {}\n```\n");
        assert!(h.contains("<h3>Steps</h3>") && h.contains("<strong>one</strong>") && h.contains("<code>two</code>"));
        assert!(h.contains(r#"<pre><code class="language-rust">"#), "{h}");
    }
}
