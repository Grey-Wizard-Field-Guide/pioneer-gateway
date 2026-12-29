use super::*;
#[wasm_bindgen(module = "/static/priority.js")]
extern "C" {
    fn connect(project: &str, open: &js_sys::Function, drawer: bool);
    fn disconnect();
}
#[component]
pub fn Panel(mut state: HubState) -> Element {
    // Re-enter Dioxus before the drawer spawns its detail request.
    let show_story = use_callback(move |id: String| {
        state.open_story(id, crate::state::DrawerTab::Overview, None)
    });
    let callback = use_hook(move || {
        std::rc::Rc::new(Closure::<dyn FnMut(String)>::new(move |id| {
            show_story.call(id)
        }))
    });
    use_effect(move || {
        connect(
            &(state.project_id)(),
            callback.as_ref().as_ref().unchecked_ref(),
            (state.selected_story_id)().is_some(),
        )
    });
    use_drop(|| disconnect());
    rsx! {section{id:"priority-panel",class:"main-scroll","aria-label":"Priorities"}}
}
