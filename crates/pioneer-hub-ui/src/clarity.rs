use super::*;
#[wasm_bindgen(module = "/static/clarity.js")]
extern "C" {
    fn mount(root: &str, project: &str, id: &str, model: &str, action: &js_sys::Function);
    fn unmount(root: &str);
}
#[component]
pub fn Workflow(mut state: HubState, id: String) -> Element {
    let root = if id.is_empty() { "wf-lane" } else { "wf-story" };
    let dispatch = use_callback(move |value: String| {
        if let Some(doc) = value.strip_prefix("doc:") {
            state.open_doc_modal(doc.to_owned());
        } else if value.is_empty() {
            state.refresh(Some(state.project_id.peek().clone()));
        } else {
            state.open_story(value, crate::state::DrawerTab::Overview, None)
        }
    });
    let callback = use_hook(move || {
        std::rc::Rc::new(Closure::<dyn FnMut(String)>::new(move |v| dispatch.call(v)))
    });
    let sid = id;
    use_effect(move || {
        let id = sid.clone();
        let b = state.bundle.read();
        let project = (state.project_id)();
        let Some(v) = b.workflow.as_ref().filter(|v| v["project"] == project) else {
            unmount(root);
            return;
        };
        mount(
            root,
            &project,
            &id,
            &v.to_string(),
            callback.as_ref().as_ref().unchecked_ref(),
        )
    });
    use_drop(move || unmount(root));
    rsx! {section{id:root,class:"wf-box"}}
}
