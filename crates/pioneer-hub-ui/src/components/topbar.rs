//! Top Live Bar: Project switcher, Release selector, live probes from `/api/live`,
//! and Refresh button.

use dioxus::prelude::*;
use pioneer_hub_contract::Release;

use crate::graph::latest_release_cut;
use crate::state::HubState;

#[component]
pub fn TopBar(mut state: HubState) -> Element {
    let bundle = state.bundle.read();
    let loading = *state.loading.read();
    let current_project = state.project_id.read().clone();
    let current_release = state.release_id.read().clone();

    let selected=bundle.projects.iter().find(|p|p.id.as_str()==current_project);
    let orientation=selected.and_then(|p|p.extra.get("start_here_doc_id")).and_then(|v|v.as_str()).map(str::to_owned);
    let warning=selected.and_then(|p|p.extra.get("start_here_error")).and_then(|v|v.as_str());
    let prod_editor = bundle
        .live
        .services
        .iter()
        .find(|s| s.service == "editor" && s.env == "prod");
    let prod_memory = bundle
        .live
        .services
        .iter()
        .find(|s| s.service == "memory" && s.env == "prod");

    let releases_only: Vec<Release> = bundle.releases.iter().map(|rv| rv.release.clone()).collect();
    let release_cut = latest_release_cut(&releases_only, &current_release);

    let open_mail = bundle.live.total_open_mail;
    let mail_tip = if bundle.live.mail.is_empty() {
        "No Pioneer Messaging mailboxes probed".to_owned()
    } else {
        bundle
            .live
            .mail
            .iter()
            .map(|m| format!("to-{}: {}", m.mailbox, m.open_count))
            .collect::<Vec<_>>()
            .join(" · ")
    };

    let rel_badge = if current_release == "all" {
        "All".to_owned()
    } else {
        current_release.clone()
    };

    let project_title=selected.map(|p|p.name.clone()).unwrap_or_default();
    let view=(state.view)();
    let urgent=bundle.decisions.iter().filter(|d|d.is_open()).count()
        + state.filtered_stories().iter().filter(|s| s.stage==pioneer_hub_contract::StoryStage::OnTest).count();
    let mut nav_open=use_signal(||false);
    let mut setup=use_signal(||false);
    use_effect(move || { state.view.read(); nav_open.set(false); });
    rsx! {
        header { class: "topbar",
            if cfg!(feature="readability"){
                button{id:"navToggle",class:"select-pill","aria-controls":"sidebar","aria-expanded":nav_open(),
                    onclick:move |_|nav_open.toggle(),"☰ {view.label()} · {urgent} ▾"}
            }
            div { class: "brand",
                span { class: "brand-dot" }
                span { "Pioneer Hub" }
                span { class: "brand-sub", "{rel_badge} · contract v{bundle.schema_version}" }
            }

            select {
                id: "projectSelect",title:"{project_title}",
                class: "select-pill",
                "aria-label": "Project",
                value: "{current_project}",
                onchange: move |ev| {
                    let val = ev.value();
                    state.close_drawer();
                    state.your_turn_tray.set(None);
                    state.refresh(Some(val));
                },
                if bundle.projects.is_empty() {
                    option { value: "", "Project: Loading…" }
                } else {
                    for p in bundle.projects.iter() {
                        option {
                            key: "{p.id}",
                            value: "{p.id}",
                            selected: p.id.as_str() == current_project,
                            if cfg!(feature="readability"){"{p.name}"}else{"Project: {p.name}"}
                        }
                    }
                }
            }

            if cfg!(feature="readability"){
                button{class:"select-pill",id:"hubSettings","aria-expanded":setup(),"aria-controls":"hubMenu",
                    onclick:move |_|setup.toggle(),"More ▾"}
                if setup(){
                    div{id:"hubMenu",class:"hub-options",
                        if cfg!(feature="project_setup"){
                            button{class:"select-pill",id:"newProject",disabled:loading,onclick:move |_|{setup.set(false);state.modal.set(Some(crate::state::ActiveModal::Setup(false)))}, "+ Project"}
                        }
                        if cfg!(feature="start_here"){
                            button{class:"select-pill",id:"setOrientation",disabled:loading,onclick:move |_|{setup.set(false);state.modal.set(Some(crate::state::ActiveModal::Setup(true)))}, "Set guide"}
                        }
                        button{class:"select-pill",id:"inspectData",onclick:move |_|{setup.set(false);state.modal.set(Some(crate::state::ActiveModal::Json(crate::state::JsonTab::Full)))}, "Inspect JSON"}
                        small{"Contract v{bundle.schema_version}"}
                        for service in bundle.live.services.iter(){
                            div{"{service.service} · {service.env} · {service.release.as_deref().unwrap_or_default()}"}
                        }
                        if let Some(cut)=&release_cut{ small{"Cut {cut}"} }
                    }
                }
            }else{
                if cfg!(feature="project_setup") {
                    button { class:"select-pill", id:"newProject", disabled:loading, onclick:move |_| state.modal.set(Some(crate::state::ActiveModal::Setup(false))), "+ Project" }
                }
                if cfg!(feature="start_here") && !loading {
                    button {class:"select-pill",title:"Set Start here",id:"setOrientation",onclick:move |_| state.modal.set(Some(crate::state::ActiveModal::Setup(true))),"Set guide"}
                }
            }
            if cfg!(feature="start_here") && !loading {
                if let Some(doc)=orientation {
                    button { class:"select-pill", id:"startHere", onclick:move |_| state.open_doc_in_reader(doc.clone()), "Start here" }
                } else if let Some(msg)=warning { span { role:"alert", "{msg}" } }
            }
            if cfg!(feature="release_filter"){
                if view.slug()!="priorities" && view!=crate::state::ActiveView::Cockpit && view!=crate::state::ActiveView::Docs && !(cfg!(feature="release_completion") && view==crate::state::ActiveView::Releases){
                    crate::find::ReleasePicker{state}
                }
            }else{
            select {
                id: "releaseSelect",
                class: "select-pill",
                "aria-label": "Release",
                value: "{current_release}",
                onchange: move |ev| {
                    let val = ev.value();
                    state.release_id.set(val);
                    state.close_drawer();
                },
                for rv in bundle.releases.iter() {
                    option {
                        key: "{rv.release.id}",
                        value: "{rv.release.id}",
                        selected: rv.release.id.as_str() == current_release,
                        "Release: {rv.release.name}"
                    }
                }
                option {
                    value: "all",
                    selected: current_release == "all",
                    "Release: All"
                }
            }

            }
            div { class: "live-strip", id: "liveStrip",
                if cfg!(feature="readability"){
                    for service in bundle.live.services.iter().filter(|s|!s.healthy){
                        span{class:"pill amber",role:"alert","{service.service} · {service.env} unavailable"}
                    }
                }else{
                if let Some(ed) = prod_editor {
                    {
                        let rel = ed.release.as_deref().unwrap_or("unknown");
                        let cls = if ed.healthy { "green" } else { "amber" };
                        let tip = format!(
                            "Prod Editor · commit {}",
                            ed.commit.as_deref().unwrap_or("—")
                        );
                        rsx! {
                            span { class: "pill {cls}", title: "{tip}",
                                span { class: "dot" }
                                "Prod Editor "
                                span { style: "font-family:var(--mono);", "{rel}" }
                            }
                        }
                    }
                } else {
                    span { class: "pill", title: "No prod editor symlink found in ~/.local/share/pioneer-chat/prod/current",
                        span { class: "dot" }
                        "Prod Editor · —"
                    }
                }

                if let Some(mem) = prod_memory {
                    {
                        let rel = mem.release.as_deref().unwrap_or("unknown");
                        let cls = if mem.healthy { "green" } else { "amber" };
                        let tip = format!(
                            "Prod Memory · commit {}",
                            mem.commit.as_deref().unwrap_or("—")
                        );
                        rsx! {
                            span { class: "pill {cls}", title: "{tip}",
                                span { class: "dot" }
                                "Prod Memory "
                                span { style: "font-family:var(--mono);", "{rel}" }
                            }
                        }
                    }
                } else {
                    span { class: "pill", title: "No prod memory symlink found in ~/.local/share/pioneer-memory/prod/current",
                        span { class: "dot" }
                        "Prod Memory · —"
                    }
                }

                if let Some(cut) = release_cut {
                    span { class: "pill blue",
                        "Cut "
                        span { style: "font-family:var(--mono);", "{cut}" }
                    }
                }

                }
                span {
                    class: if open_mail > 0 { "pill amber" } else { "pill" },
                    title: "{mail_tip}",
                    "Mail · {open_mail}"
                }

                button {
                    r#type: "button",
                    class: "refresh-btn",
                    disabled: loading,
                    title: "Re-fetch live /api/* snapshot and host probes",
                    onclick: move |_| {
                        let cur = state.project_id.read().clone();
                        state.refresh(Some(cur));
                    },
                    if loading { "↻ Syncing…" } else { "↻ Refresh" }
                }
            }
        }
    }
}
