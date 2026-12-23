//! Pioneer's internal `AcpClient` transport seam.
//!
//! Abstracts over live ACP v1 (`Client.v1()`) and ACP v2 (`Client.v2()`) connections so `host/src/agents.rs`
//! runs ONE uniform session lifecycle, permission policy, transcript spool, and command loop across all
//! harnesses — without ever clobbering ACP v2 agents (`codex-acp 2.14.1`, `claude-agent-acp 0.117.1`)
//! down to v1 on live chat open.

use std::sync::{Arc, Mutex};

use agent_client_protocol::{
    Agent, Error, UntypedMessage,
    v1::ConnectionTo as V1ConnectionTo,
    v2::{ConnectionTo as V2ConnectionTo, schema as v2s},
};
use agent_client_protocol_schema::v1::{self as v1s, RequestId};

use crate::standing::Opening;

/// Protocol-neutral callback for settling a pending permission gate (whether the underlying wire
/// connection speaks ACP v1 or ACP v2).
pub struct PermissionResponder {
    send: Box<dyn FnOnce(v1s::RequestPermissionResponse) + Send>,
}

impl PermissionResponder {
    pub fn new(f: impl FnOnce(v1s::RequestPermissionResponse) + Send + 'static) -> Self {
        Self { send: Box::new(f) }
    }

    pub fn respond(self, resp: v1s::RequestPermissionResponse) {
        (self.send)(resp);
    }
}

/// Normalized result of opening a session (new, resume, load, or fork) over either ACP v1 or ACP v2.
pub struct OpenedSession {
    pub session_id: v1s::SessionId,
    pub modes: Option<v1s::SessionModeState>,
    pub config_options: Option<Vec<v1s::SessionConfigOption>>,
}

/// Active foreground turn tracked on an ACP v2 connection (where `session/prompt` returns `messageId`
/// immediately and the turn finishes asynchronously on `StateUpdate::Idle(stop_reason)`).
#[derive(Debug, Clone)]
pub struct V2ActiveTurn {
    pub id: RequestId,
    pub prompt_no: u64,
}

pub type V2TurnState = Arc<Mutex<Option<V2ActiveTurn>>>;

/// Unified ACP client handle wrapping either a live ACP v1 or live ACP v2 connection.
#[derive(Clone)]
pub enum AcpClient {
    V1(V1ConnectionTo<Agent>),
    V2(V2ConnectionTo<Agent>),
}

impl AcpClient {
    pub fn is_v2(&self) -> bool {
        matches!(self, Self::V2(_))
    }

    pub async fn new_session(&self, opening: &Opening) -> Result<OpenedSession, Error> {
        match self {
            Self::V1(cx) => {
                let s = cx.send_request(opening.new_session()).block_task().await?;
                Ok(OpenedSession {
                    session_id: s.session_id,
                    modes: s.modes,
                    config_options: s.config_options,
                })
            }
            Self::V2(cx) => {
                let cwd = v2_abs_path(&opening.cwd)?;
                let mut req = v2s::NewSessionRequest::new(cwd);
                req.mcp_servers = super::v2::translate_mcp_servers(&opening.mcp);
                req.system_prompt = opening.standing.as_ref().and_then(super::v2::translate_system_prompt);
                req.meta = opening.meta.clone();
                let s = cx.send_request(req).block_task().await?;
                let opts = super::v2::translate_config_options(&s.config_options);
                Ok(OpenedSession {
                    session_id: v1s::SessionId::new(s.session_id.0),
                    modes: None,
                    config_options: (!opts.is_empty()).then_some(opts),
                })
            }
        }
    }

    pub async fn resume_session(
        &self,
        opening: &Opening,
        sid: v1s::SessionId,
        replay: bool,
    ) -> Result<OpenedSession, Error> {
        match self {
            Self::V1(cx) => {
                if replay {
                    let loaded = cx.send_request(opening.load(sid.clone())).block_task().await?;
                    Ok(OpenedSession {
                        session_id: sid,
                        modes: loaded.modes,
                        config_options: loaded.config_options,
                    })
                } else {
                    let resumed = cx.send_request(opening.resume(sid.clone())).block_task().await?;
                    Ok(OpenedSession {
                        session_id: sid,
                        modes: resumed.modes,
                        config_options: resumed.config_options,
                    })
                }
            }
            Self::V2(cx) => {
                let cwd = v2_abs_path(&opening.cwd)?;
                let mut req = v2s::ResumeSessionRequest::new(v2s::SessionId::new(sid.0.clone()), cwd);
                req.mcp_servers = super::v2::translate_mcp_servers(&opening.mcp);
                req.system_prompt = opening.standing.as_ref().and_then(super::v2::translate_system_prompt);
                req.meta = opening.meta.clone();
                if replay {
                    req.replay_from = Some(v2s::ReplayFrom::Start(v2s::ReplayFromStart::new()));
                }
                let resumed = cx.send_request(req).block_task().await?;
                let opts = super::v2::translate_config_options(&resumed.config_options);
                Ok(OpenedSession {
                    session_id: sid,
                    modes: None,
                    config_options: (!opts.is_empty()).then_some(opts),
                })
            }
        }
    }

    pub async fn load_session(&self, opening: &Opening, sid: v1s::SessionId) -> Result<OpenedSession, Error> {
        self.resume_session(opening, sid, true).await
    }

    pub async fn fork_session(
        &self,
        opening: &Opening,
        from: v1s::SessionId,
        at: Option<serde_json::Value>,
    ) -> Result<OpenedSession, Error> {
        match self {
            Self::V1(cx) => {
                let mut req = opening.fork(from);
                if let Some(point) = at {
                    let mut meta = req.meta.take().unwrap_or_default();
                    meta.insert("jetbrains".into(), serde_json::json!({ "air": { "fork": point } }));
                    req = req.meta(meta);
                }
                let f = cx.send_request(req).block_task().await?;
                Ok(OpenedSession {
                    session_id: f.session_id,
                    modes: f.modes,
                    config_options: f.config_options,
                })
            }
            Self::V2(cx) => {
                let cwd = v2_abs_path(&opening.cwd)?;
                let mut req = v2s::ForkSessionRequest::new(v2s::SessionId::new(from.0), cwd);
                req.mcp_servers = super::v2::translate_mcp_servers(&opening.mcp);
                req.system_prompt = opening.standing.as_ref().and_then(super::v2::translate_system_prompt);
                let mut meta = opening.meta.clone().unwrap_or_default();
                if let Some(point) = at {
                    meta.insert("jetbrains".into(), serde_json::json!({ "air": { "fork": point } }));
                }
                if !meta.is_empty() {
                    req.meta = Some(meta);
                }
                let f = cx.send_request(req).block_task().await?;
                let opts = super::v2::translate_config_options(&f.config_options);
                Ok(OpenedSession {
                    session_id: v1s::SessionId::new(f.session_id.0),
                    modes: None,
                    config_options: (!opts.is_empty()).then_some(opts),
                })
            }
        }
    }

    pub async fn set_config_option_blocking(
        &self,
        sid: v1s::SessionId,
        config_id: v1s::SessionConfigId,
        value: v1s::SessionConfigOptionValue,
    ) -> Result<Vec<v1s::SessionConfigOption>, Error> {
        match self {
            Self::V1(cx) => {
                let set = v1s::SetSessionConfigOptionRequest::new(sid, config_id, value);
                let r = cx.send_request(set).block_task().await?;
                Ok(r.config_options)
            }
            Self::V2(cx) => {
                let v2_val = super::v2::translate_config_option_value(&value)
                    .ok_or_else(|| Error::invalid_params().data("unsupported config option value for ACP v2"))?;
                let set = v2s::SetSessionConfigOptionRequest::new(
                    v2s::SessionId::new(sid.0),
                    v2s::SessionConfigId::new(config_id.0),
                    v2_val,
                );
                let r = cx.send_request(set).block_task().await?;
                Ok(super::v2::translate_config_options(&r.config_options))
            }
        }
    }

    pub async fn set_mode_blocking(&self, sid: v1s::SessionId, mode_id: String) -> Result<(), Error> {
        match self {
            Self::V1(cx) => {
                let set = v1s::SetSessionModeRequest::new(sid, mode_id);
                cx.send_request(set).block_task().await?;
                Ok(())
            }
            Self::V2(cx) => {
                // ACP v2 models permission/session mode as a `mode` config option.
                let set = v2s::SetSessionConfigOptionRequest::new(
                    v2s::SessionId::new(sid.0),
                    v2s::SessionConfigId::new("mode"),
                    v2s::SessionConfigOptionValue::id(mode_id),
                );
                cx.send_request(set).block_task().await?;
                Ok(())
            }
        }
    }

    pub fn send_cancel(&self, sid: v1s::SessionId) -> Result<(), Error> {
        match self {
            Self::V1(cx) => cx.send_notification(v1s::CancelNotification::new(sid)),
            Self::V2(cx) => cx.send_notification(v2s::CancelSessionNotification::new(v2s::SessionId::new(sid.0))),
        }
    }

    pub fn send_untyped_request<F, Fut>(&self, msg: UntypedMessage, on_result: F) -> Result<(), Error>
    where
        F: FnOnce(Result<serde_json::Value, Error>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), Error>> + Send + 'static,
    {
        match self {
            Self::V1(cx) => cx.send_request(msg).on_receiving_result(on_result),
            Self::V2(cx) => cx.send_request(msg).on_receiving_result(on_result),
        }
    }

    pub fn send_set_config_option_async<F, Fut>(
        &self,
        request: v1s::SetSessionConfigOptionRequest,
        on_result: F,
    ) -> Result<(), Error>
    where
        F: FnOnce(Result<Vec<v1s::SessionConfigOption>, Error>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), Error>> + Send + 'static,
    {
        match self {
            Self::V1(cx) => cx.send_request(request).on_receiving_result(async move |res| {
                on_result(res.map(|r| r.config_options)).await
            }),
            Self::V2(cx) => {
                let v2_val = super::v2::translate_config_option_value(&request.value)
                    .ok_or_else(|| Error::invalid_params().data("unsupported config option value for ACP v2"))?;
                let set = v2s::SetSessionConfigOptionRequest::new(
                    v2s::SessionId::new(request.session_id.0),
                    v2s::SessionConfigId::new(request.config_id.0),
                    v2_val,
                );
                cx.send_request(set).on_receiving_result(async move |res| {
                    on_result(res.map(|r| super::v2::translate_config_options(&r.config_options))).await
                })
            }
        }
    }

    pub fn send_set_mode_async<F, Fut>(
        &self,
        request: v1s::SetSessionModeRequest,
        on_result: F,
    ) -> Result<(), Error>
    where
        F: FnOnce(Result<serde_json::Value, Error>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), Error>> + Send + 'static,
    {
        match self {
            Self::V1(cx) => cx.send_request(request).on_receiving_result(async move |res| {
                on_result(res.map(|r| serde_json::to_value(r).unwrap_or_default())).await
            }),
            Self::V2(cx) => {
                let set = v2s::SetSessionConfigOptionRequest::new(
                    v2s::SessionId::new(request.session_id.0),
                    v2s::SessionConfigId::new("mode"),
                    v2s::SessionConfigOptionValue::id(request.mode_id.0),
                );
                cx.send_request(set).on_receiving_result(async move |res| {
                    on_result(res.map(|r| serde_json::to_value(r).unwrap_or_default())).await
                })
            }
        }
    }
}

fn v2_abs_path(p: &std::path::Path) -> Result<v2s::AbsolutePath, Error> {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/")).join(p)
    };
    Ok(v2s::AbsolutePath::from(abs))
}
