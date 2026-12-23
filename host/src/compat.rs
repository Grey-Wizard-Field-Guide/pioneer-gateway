//! What the Codex and Claude adapters send in `_meta`, outside the stable schema, made readable.
//!
//! The terminal display (Zed's convention, which the Editor asks for in `initialize`'s
//! `_meta.terminal_output`): a command's card carries a terminal (`terminal_info`, and terminal content),
//! its output as it comes (`terminal_output`) and its end (`terminal_exit` {exit_code, signal}). Both
//! codex-acp 2.6.0 and claude-agent-acp 0.106.0 send it to any client that asks; a card whose
//! terminal has not ended when its turn ends, or that is handed off (claude's background Bash: completed,
//! the terminal still open), is a command running in the background. [`task_note`] carries the
//! host's state of one as an update of its card.

use agent_client_protocol_schema::v1::ToolCallContent;
use serde_json::{Value, json};

/// Whether a card's content shows a terminal.
pub fn has_terminal(content: &[ToolCallContent]) -> bool {
    content.iter().any(|c| matches!(c, ToolCallContent::Terminal(_)))
}

/// A card's `_meta.terminal_exit`, if it carries one: the command ended, with its exit code when the agent
/// gives one (claude-agent-acp gives none for a background command).
pub fn terminal_exit(meta: Option<&serde_json::Map<String, Value>>) -> Option<Option<i64>> {
    let e = meta?.get("terminal_exit")?;
    Some(e.get("exit_code").and_then(|c| c.as_i64()))
}

/// The host's state of a background command as an update of its card, under the session the card is in;
/// `None` when no card is named.
pub fn task_note(task: &wire::TaskEntry) -> Option<Value> {
    let tc = task.tool_call_id.clone()?;
    Some(json!({ "sessionId": task.owner, "update": {
        "sessionUpdate": "tool_call_update", "toolCallId": tc, "_meta": { wire::TASK_META: task },
    }}))
}

/// A sub-agent's state as a load's replay gives it, taken as history: working, waiting on the person,
/// or not said (an announcement in parts) is finished, its stop reason left to the replay's own end or the
/// current state the agent sends after the load's answer. An end it gives stays as it is.
pub fn replayed_state(update: &mut agent_client_protocol_schema::v1::SubagentUpdate) {
    use agent_client_protocol_schema::{MaybeUndefined, v1::{IdleStateUpdate, StateUpdate}};
    if !matches!(update.state, MaybeUndefined::Value(StateUpdate::Idle(_))) {
        update.state = MaybeUndefined::Value(StateUpdate::Idle(IdleStateUpdate::default()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_client_protocol_schema::v1::{SessionNotification, SessionUpdate};

    /// A load's replay: claude-agent-acp 0.106.0 announces each replayed child `running`, codex-acp in parts
    /// with no state; both are taken as finished. An end the replay gives keeps its stop reason.
    #[test]
    fn a_replayed_subagent_is_never_working() {
        let state = |v: serde_json::Value| {
            let n: SessionNotification = serde_json::from_value(json!({"sessionId": "p", "update": v})).unwrap();
            let SessionUpdate::SubagentUpdate(mut s) = n.update else { panic!("not a sub-agent update") };
            replayed_state(&mut s);
            serde_json::to_value(&s.state).unwrap()
        };
        assert_eq!(state(json!({"sessionUpdate": "subagent_update", "sessionId": "c", "title": "Find greet", "state": {"state": "running"}})), json!({"state": "idle"}));
        assert_eq!(state(json!({"sessionUpdate": "subagent_update", "sessionId": "c", "title": "Find greet"})), json!({"state": "idle"}));
        assert_eq!(state(json!({"sessionUpdate": "subagent_update", "sessionId": "c", "state": {"state": "idle", "stopReason": "cancelled"}})),
                   json!({"state": "idle", "stopReason": "cancelled"}));
    }

    /// The shapes in the raw logs (`~/tmp-acp-plain`): claude-agent-acp 0.106.0's handed-off Bash
    /// and its later end with no code; codex-acp 2.6.0's end with its code.
    #[test]
    fn terminal_cards_and_their_end_are_read() {
        let opened: SessionNotification = serde_json::from_value(json!({"sessionId": "p", "update": {"sessionUpdate": "tool_call",
            "toolCallId": "toolu_1", "title": "Terminal", "kind": "execute", "status": "pending", "rawInput": {},
            "content": [{"type": "terminal", "terminalId": "toolu_1"}], "_meta": {"terminal_info": {"terminal_id": "toolu_1"}}}})).unwrap();
        let SessionUpdate::ToolCall(t) = &opened.update else { panic!("not a card") };
        assert!(has_terminal(&t.content));
        let claude_end = json!({"terminal_exit": {"terminal_id": "toolu_1", "exit_code": null, "signal": null}});
        assert_eq!(terminal_exit(claude_end.as_object()), Some(None));
        let codex_end = json!({"terminal_exit": {"terminal_id": "exec-1", "exit_code": 0, "signal": null}});
        assert_eq!(terminal_exit(codex_end.as_object()), Some(Some(0)));
        assert_eq!(terminal_exit(json!({"terminal_output": {"data": "x"}}).as_object()), None);
        assert_eq!(terminal_exit(None), None);
        let t: wire::TaskEntry = serde_json::from_value(json!({"id": "call_1", "owner": "p", "tool_call_id": "call_1", "name": "npm run dev", "state": "running", "started_at": ""})).unwrap();
        let n: SessionNotification = serde_json::from_value(task_note(&t).unwrap()).unwrap();
        let SessionUpdate::ToolCallUpdate(u) = n.update else { panic!("not a card's update") };
        assert_eq!(wire::task_of(u.meta.as_ref()), Some(t));
    }
}
