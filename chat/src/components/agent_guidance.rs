//! Agent guidance, behind the development flag `agent-guidance`: every part here is
//! reached only from a place that asks `crate::agents::on(AGENT_GUIDANCE)` first, so with the flag off none of it shows.
//!
//! Pioneer does not install or update agents itself; instead it links users to each maker's
//! download page and explains clearly what action is needed both on the main page and in Settings.
//! Per agent: on this machine or not (if not, its maker's download link and install instructions), signed in or not (if
//! not, its own sign-in command), a "Check harnesses" button that finds them again, and its terms. An agent's terms
//! show in Settings › Harnesses only, never in New chat, to avoid adding friction when starting a chat:
//! picking an agent in New chat starts it at once.
//! Everything is read from the agent's entry (its availability, its sign-in, its agents.toml links in `guide`): no
//! agent is named here.

use dioxus::prelude::*;
use wire::{AgentEntry, Availability};

use super::AgentIcon;
use crate::model::ChatIntent;

/// What the person has to do before an agent can be used here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Need {
    /// Not on this machine: get it from its maker (`download`, when its table has one) and install it yourself.
    Get { download: Option<String> },
    /// On this machine but older than supported: update it yourself.
    Update { has: String, needs: String, download: Option<String> },
    /// Not signed in: its own sign-in command, run in a terminal.
    SignIn { how: String },
    /// It can't start for another reason, in the Gateway's words.
    Other { reason: String },
}

/// What `a` needs, or `None` when it is ready (or not one the person installs: not yet in this build).
pub fn need(a: &AgentEntry) -> Option<Need> {
    let download = a.guide.as_ref().and_then(|g| g.download.clone());
    match &a.availability {
        Availability::NotInstalled { .. } => Some(Need::Get { download }),
        Availability::TooOld { has, needs } => Some(Need::Update { has: has.clone(), needs: needs.clone(), download }),
        _ if a.sign_in.as_ref().is_some_and(|s| !s.signed_in) => Some(Need::SignIn { how: a.sign_in.as_ref().map(|s| s.how.clone()).unwrap_or_default() }),
        Availability::Unavailable { reason } => Some(Need::Other { reason: reason.clone() }),
        _ => None,
    }
}

/// Settings › Agents' status column with guidance on: the state in a word or two, since the guidance line under the
/// row carries the command or link; `None` when it needs nothing.
pub fn short_words(a: &AgentEntry) -> Option<String> {
    Some(match need(a)? {
        Need::Get { .. } => "Not installed".into(),
        Need::Update { .. } => "Update required".into(),
        Need::SignIn { .. } => "Sign in required".into(),
        Need::Other { reason } => reason,
    })
}

/// The agent's name as shown.
pub fn name(a: &AgentEntry) -> String {
    a.look.as_ref().map(|l| l.name.clone()).unwrap_or_else(|| a.label.clone())
}

/// A link out to a maker's page, in its own browser tab.
#[component]
fn Out(href: String, label: String, #[props(default)] class: String) -> Element {
    rsx! {
        a { class: "guide-link text-blue underline decoration-blue/40 underline-offset-2 hover:decoration-blue break-all {class}",
            href: "{href}", target: "_blank", rel: "noopener noreferrer", title: "{href}", "{label}" }
    }
}

/// "Check harnesses": find the harnesses and their sign-in again. Says "Checking…" until the registry the Gateway
/// sends back counts one more check, then "checked" beside it.
#[component]
pub fn CheckAgentsButton(on_intent: EventHandler<ChatIntent>, #[props(default)] small: bool) -> Element {
    let agents = use_context::<crate::agents::AgentsCtx>();
    let checked = agents.0.read().agents_checked;
    let mut asked_at = use_signal(|| None::<u32>);
    let checking = asked_at().is_some_and(|n| n == checked);
    let done = asked_at().is_some_and(|n| checked > n);
    let size = if small { "h-6 px-2 text-[11.5px]" } else { "h-7 px-2.5 text-[12px]" };
    rsx! {
        span { class: "inline-flex items-center gap-2",
            button { class: "check-agents {size} whitespace-nowrap inline-flex items-center gap-1.5 rounded-[7px] border border-line2 bg-card text-fg cursor-pointer hover:border-blue disabled:cursor-default disabled:text-faint",
                "data-checking": if checking { "yes" } else { "no" },
                "data-checked": "{checked}",
                disabled: checking,
                title: "Look for each harness on this machine and its sign-in again",
                onclick: move |_| {
                    asked_at.set(Some(checked));
                    on_intent.call(ChatIntent::CheckAgents);
                },
                if checking { "Checking…" } else { "Check harnesses" }
            }
            if done {
                span { class: "check-agents-done text-faint text-[11.5px]", "checked" }
            }
        }
    }
}

/// Settings › Harnesses, under a harness's row: shown only when the harness needs action (install, update, sign-in).
#[component]
pub fn AgentGuideRow(agent: AgentEntry) -> Element {
    let n = name(&agent);
    let Some(need) = need(&agent) else {
        return rsx! {};
    };
    let state = match &need {
        Need::Get { .. } => "get",
        Need::Update { .. } => "update",
        Need::SignIn { .. } => "signin",
        Need::Other { .. } => "other",
    };
    rsx! {
        div { class: "agent-guide flex flex-col gap-1 pl-[46px] pr-4 pt-0.5 pb-2.5 border-b border-raised text-[12px] leading-relaxed min-w-0",
            "data-agent": "{agent.id.0}", "data-need": "{state}",
            match need {
                Need::Get { download } => rsx! {
                    div { class: "agent-guide-what text-yellow min-w-0 break-words",
                        "Not found on this machine. Pioneer doesn't install harnesses: get {n} from its maker and install it yourself, then press Check harnesses."
                    }
                    if let Some(d) = download {
                        div { class: "text-fg-dim min-w-0 break-words", "Get it: " Out { href: d.clone(), label: d } }
                    }
                },
                Need::Update { has, needs, download } => rsx! {
                    div { class: "agent-guide-what text-yellow min-w-0 break-words",
                        if has.is_empty() { "Found, but its version couldn't be read; " } else { "Found {n} {has}, older than Pioneer supports; " }
                        "it needs {needs} or newer. Update it yourself, then press Check harnesses."
                    }
                    if let Some(d) = download {
                        div { class: "text-fg-dim min-w-0 break-words", "From its maker: " Out { href: d.clone(), label: d } }
                    }
                },
                Need::SignIn { how } => rsx! {
                    div { class: "agent-guide-what text-yellow min-w-0 break-words",
                        "Sign in once in a terminal: "
                        code { class: "agent-guide-cmd font-mono text-fg bg-card px-1 rounded select-all break-all", "{how}" }
                        " then press Check harnesses."
                    }
                },
                Need::Other { reason } => rsx! {
                    div { class: "agent-guide-what text-yellow min-w-0 break-words", "{reason}" }
                },
            }
        }
    }
}

/// The rail's foot, above the agent list (where a new person lands): the agents that need something before they can
/// be used, each with what to do, and Check agent harness. Nothing while every agent offered is ready.
#[component]
pub fn RailNotice(on_intent: EventHandler<ChatIntent>) -> Element {
    let agents = use_context::<crate::agents::AgentsCtx>();
    let prefs = try_use_context::<crate::prefs::PrefsCtx>();
    let rows: Vec<(AgentEntry, Need)> = agents
        .0
        .read()
        .agents
        .iter()
        .filter(|a| prefs.is_none_or(|p| p.state.read().settings.agent(&a.id.0).on))
        .filter_map(|a| need(a).map(|n| (a.clone(), n)))
        .collect();
    if rows.is_empty() {
        return rsx! {};
    }
    rsx! {
        div { class: "agent-notice mx-2.5 mt-2.5 mb-1 rounded-[9px] border border-yellow/40 bg-yellow/5 px-2.5 py-2 flex flex-col gap-1.5 text-[11.5px] leading-snug",
            div { class: "text-fg-strong font-semibold text-[12px]", "Before you start" }
            for (a, n) in rows {
                div { key: "{a.id.0}", class: "agent-notice-row flex items-start gap-1.5 text-fg-dim", "data-agent": "{a.id.0}",
                    span { class: "mt-[1px] shrink-0", AgentIcon { kind: a.kind } }
                    span { class: "min-w-0",
                        span { class: "text-fg font-semibold", "{name(&a)}" }
                        match n {
                            Need::Get { download } => rsx! {
                                " isn't on this machine. "
                                if let Some(d) = download { Out { href: d, label: "Get it from its maker".to_owned() } " and install it yourself." } else { "Install it yourself." }
                            },
                            Need::Update { needs, download, .. } => rsx! {
                                " is older than supported (needs {needs} or newer). "
                                if let Some(d) = download { Out { href: d, label: "Update it yourself".to_owned() } "." } else { "Update it yourself." }
                            },
                            Need::SignIn { how } => rsx! {
                                " isn't signed in. Run in a terminal:"
                                code { class: "block mt-0.5 font-mono text-fg bg-card px-1 rounded select-all break-words w-fit", "{how}" }
                            },
                            Need::Other { reason } => rsx! { ": {reason}" },
                        }
                    }
                }
            }
            div { class: "flex flex-wrap items-center gap-x-3 gap-y-1 pt-0.5 whitespace-nowrap",
                CheckAgentsButton { on_intent, small: true }
                button { class: "agent-notice-settings text-blue text-[11.5px] cursor-pointer hover:underline whitespace-nowrap",
                    onclick: move |_| on_intent.call(ChatIntent::OpenSettings { section: Some(crate::model::Section::Harnesses), folder: None }),
                    "Settings › Harnesses"
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wire::{AgentGuide, AgentId, AgentKind, SignIn};

    fn entry(availability: Availability, sign_in: Option<SignIn>, guide: Option<AgentGuide>) -> AgentEntry {
        AgentEntry {
            id: AgentId("x".into()),
            kind: AgentKind::of("x"),
            label: "x".into(),
            availability,
            modes: vec![],
            sign_in,
            source: None,
            models: vec![],
            efforts: vec![],
            look: None,
            contract: vec![],
            media: None,
            preset_modes: false,
            learns_options: true,
            reviews: false,
            rules_here: None,
            sessions: None,
            folder: None,
            guide,
            shows_pages: false,
            mcp_bounded_approval: false,
            memory_label: None,
            permission_meta: None,
            page_marker: None,
            memory_capture: None,
            version_unread: None,
            observed_capabilities: None,
            declared_protocol: None,
        }
    }

    fn signin(on: bool) -> Option<SignIn> {
        Some(SignIn { signed_in: on, what: "a login".into(), how: "x login".into() })
    }

    #[test]
    fn what_each_state_needs_read_from_the_entry_alone() {
        let g = Some(AgentGuide { download: Some("https://maker/get".into()), licence: None, note: None });
        assert_eq!(need(&entry(Availability::NotInstalled { needs: "1.0.0".into() }, None, g.clone())), Some(Need::Get { download: Some("https://maker/get".into()) }));
        assert_eq!(need(&entry(Availability::NotInstalled { needs: "1.0.0".into() }, None, None)), Some(Need::Get { download: None }));
        assert!(matches!(need(&entry(Availability::TooOld { has: "0.9.0".into(), needs: "1.0.0".into() }, None, g.clone())), Some(Need::Update { .. })));
        assert_eq!(need(&entry(Availability::Unavailable { reason: "not signed in: run `x login`".into() }, signin(false), g.clone())), Some(Need::SignIn { how: "x login".into() }));
        assert_eq!(need(&entry(Availability::Ready, signin(false), None)), Some(Need::SignIn { how: "x login".into() }));
        assert_eq!(need(&entry(Availability::Ready, signin(true), g.clone())), None);
        assert_eq!(need(&entry(Availability::Ready, None, None)), None);
        assert_eq!(short_words(&entry(Availability::Unavailable { reason: "not signed in: run `x login`".into() }, signin(false), None)).as_deref(), Some("Sign in required"));
        assert_eq!(short_words(&entry(Availability::NotInstalled { needs: "1.0.0".into() }, None, None)).as_deref(), Some("Not installed"));
        assert_eq!(short_words(&entry(Availability::Ready, signin(true), None)), None);
    }
}
