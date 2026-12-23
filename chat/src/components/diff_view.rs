//! A line diff, drawn one way everywhere: the edit card, the gate and the review.

use dioxus::prelude::*;
use wire::diff::{Line, lines};

#[component]
pub fn DiffView(
    /// The text before; `None` for a new file.
    old: Option<String>,
    new: String,
    /// Where the snippet starts in its file (1 when the texts are whole files).
    #[props(default = 1)]
    start_line: usize,
    /// Show old and new line numbers (the review), or one column (the thread).
    #[props(default = false)]
    two_columns: bool,
) -> Element {
    let old_text = old.clone().unwrap_or_default();
    let ls = lines(&old_text, &new, 3, start_line);
    rsx! {
        div { class: "diff font-mono text-[11.5px] leading-[18px] bg-code py-1.5 overflow-x-auto",
            for (i, l) in ls.into_iter().enumerate() {
                {
                    let (cls, a, b, sign, text) = match l {
                        Line::Hunk { old_start, new_start } => ("dl hunk", String::new(), String::new(), String::new(),
                            format!("@@ -{old_start} +{new_start} @@")),
                        Line::Same { old, new, text } => ("dl", old.to_string(), new.to_string(), " ".into(), text),
                        Line::Added { new, text } => ("dl add", String::new(), new.to_string(), "+".into(), text),
                        Line::Removed { old, text } => ("dl del", old.to_string(), String::new(), "−".into(), text),
                    };
                    let one = if b.is_empty() { a.clone() } else { b.clone() };
                    rsx! {
                        div { key: "{i}", class: "{cls} flex whitespace-pre pr-3",
                            if two_columns {
                                span { class: "no w-10 shrink-0 text-right pr-2.5", "{a}" }
                                span { class: "no w-10 shrink-0 text-right pr-2.5", "{b}" }
                            } else {
                                span { class: "no w-11 shrink-0 text-right pr-2.5", "{one}" }
                            }
                            span { class: "sg w-4 shrink-0", "{sign}" }
                            span { class: "cd", "{text}" }
                        }
                    }
                }
            }
        }
    }
}
