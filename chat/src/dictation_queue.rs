//! Per-session FIFO voice dictation queue (
//!
//!
//! Pure, UI-independent state machine so all concurrency, out-of-order completion,
//! failure-drain, cancel/abort, cross-pane, and send-while-transcribing invariants
//! are verified deterministically in native unit tests.

use std::collections::{HashMap, VecDeque};

use agent_client_protocol_schema::v1::SessionId;

/// The FIFO voice dictation queue is always enabled.
pub fn dictation_queue_flag() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Recording,
    Transcribing,
    Ready(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictationJob {
    pub id: u32,
    pub session_id: SessionId,
    pub pane_id: Option<String>,
    pub state: JobState,
    /// Snapshot `(orig_draft, anchor_pos)` captured at `StartDictation` when no prior clip is
    /// still queued for this session. Cleared if another clip starts or the prompt is sent.
    pub base: Option<(String, usize)>,
    /// True while this job is the live-preview driver in its composer.
    pub live_active: bool,
    /// True if live interim text was written into the composer draft for this job.
    pub interim_applied: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DrainEvent {
    Commit {
        id: u32,
        text: String,
        base: Option<(String, usize)>,
        interim_applied: bool,
    },
    Failed {
        id: u32,
        error: String,
    },
}

/// Outcome of `start_job`: if an earlier clip in the same session had written unfinished live
/// interim text into the draft, returns its `(orig_draft, anchor_pos)` so the caller can restore
/// clean base text and caret position before recording the next clip.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartOutcome {
    pub revert_draft_to: Option<(String, usize)>,
}

/// Outcome of `on_host_frame`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FrameOutcome {
    pub session_id: Option<SessionId>,
    pub is_live_interim: bool,
    pub drained: Vec<DrainEvent>,
}

/// Per-`SessionId` FIFO queue of voice dictation jobs (`main.rs` is the sole final committer).
#[derive(Debug, Default)]
pub struct DictationQueues {
    queues: HashMap<SessionId, VecDeque<DictationJob>>,
    id_to_session: HashMap<u32, SessionId>,
}

impl DictationQueues {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enqueue a new recording job for `session_id`.
    ///
    /// If an earlier job is still in the queue for `session_id`, disables live-preview ownership
    /// on all prior jobs so they append cleanly in FIFO order once drained, and returns
    /// `revert_draft_to` if a prior job had written partial live interim text into the draft.
    pub fn start_job(
        &mut self,
        id: u32,
        session_id: SessionId,
        pane_id: Option<String>,
        base: Option<(String, usize)>,
    ) -> StartOutcome {
        let mut outcome = StartOutcome::default();
        let q = self.queues.entry(session_id.clone()).or_default();
        let has_prior = !q.is_empty();
        for prev in q.iter_mut() {
            if prev.interim_applied {
                if let Some((orig, pos)) = prev.base.take() {
                    outcome.revert_draft_to = Some((orig, pos));
                }
                prev.interim_applied = false;
            } else {
                prev.base = None;
            }
            prev.live_active = false;
        }
        let job_base = if has_prior { None } else { base };
        q.push_back(DictationJob {
            id,
            session_id: session_id.clone(),
            pane_id,
            state: JobState::Recording,
            base: job_base,
            live_active: !has_prior,
            interim_applied: false,
        });
        self.id_to_session.insert(id, session_id);
        outcome
    }

    /// Transition an active recording job on `StopDictation`.
    ///
    /// - `discard == true`: immediately removes ONLY job `id` (never touching earlier
    ///  `Transcribing` jobs!) and drains the session queue.
    /// - `discard == false`: transitions `Recording -> Transcribing`.
    pub fn stop_recording(&mut self, id: u32, discard: bool) -> (Option<SessionId>, Vec<DrainEvent>) {
        if discard {
            return self.abort_job(id);
        }
        let Some(sid) = self.id_to_session.get(&id).cloned() else {
            return (None, Vec::new());
        };
        if let Some(q) = self.queues.get_mut(&sid) {
            if let Some(job) = q.iter_mut().find(|j| j.id == id) {
                if job.state == JobState::Recording {
                    job.state = JobState::Transcribing;
                }
            }
        }
        let drained = self.drain_session(&sid);
        (Some(sid), drained)
    }

    /// Immediately remove job `id` from its queue and drain (used on `discard: true`,
    /// `Mic::open` error, `needs_model`, and `mic-opened-too-late` where the host never sends
    /// a `HostToPage:Dictation` reply —).
    pub fn abort_job(&mut self, id: u32) -> (Option<SessionId>, Vec<DrainEvent>) {
        let Some(sid) = self.id_to_session.remove(&id) else {
            return (None, Vec::new());
        };
        if let Some(q) = self.queues.get_mut(&sid) {
            q.retain(|j| j.id != id);
            if q.is_empty() {
                self.queues.remove(&sid);
                return (Some(sid), Vec::new());
            }
        }
        let drained = self.drain_session(&sid);
        (Some(sid), drained)
    }

    /// Process a `HostToPage::Dictation` frame.
    ///
    /// Silently ignores late/duplicate frames for job IDs no longer in the queue.
    pub fn on_host_frame(
        &mut self,
        id: u32,
        text: String,
        done: bool,
        error: Option<String>,
    ) -> FrameOutcome {
        let Some(sid) = self.id_to_session.get(&id).cloned() else {
            return FrameOutcome::default();
        };
        let mut is_live_interim = false;
        if let Some(q) = self.queues.get_mut(&sid) {
            if let Some(job) = q.iter_mut().find(|j| j.id == id) {
                if let Some(err) = error {
                    job.state = JobState::Failed(err);
                } else if done {
                    job.state = JobState::Ready(text);
                } else if job.state == JobState::Recording && job.live_active {
                    if !text.is_empty() {
                        job.interim_applied = true;
                    }
                    is_live_interim = true;
                }
            }
        }
        let drained = if done || !is_live_interim {
            self.drain_session(&sid)
        } else {
            Vec::new()
        };
        FrameOutcome { session_id: Some(sid), is_live_interim, drained }
    }

    /// Drain all contiguous `Ready` and `Failed` jobs at the head of `session_id`'s queue in
    /// strict FIFO order. Stops at the first `Recording` or `Transcribing` head.
    pub fn drain_session(&mut self, session_id: &SessionId) -> Vec<DrainEvent> {
        let mut out = Vec::new();
        let mut remove_empty = false;
        if let Some(q) = self.queues.get_mut(session_id) {
            while let Some(front) = q.front() {
                match &front.state {
                    JobState::Ready(_) | JobState::Failed(_) => {
                        let job = q.pop_front().expect("front exists");
                        self.id_to_session.remove(&job.id);
                        match job.state {
                            JobState::Ready(text) => {
                                out.push(DrainEvent::Commit {
                                    id: job.id,
                                    text,
                                    base: job.base,
                                    interim_applied: job.interim_applied,
                                });
                            }
                            JobState::Failed(error) => {
                                out.push(DrainEvent::Failed { id: job.id, error });
                            }
                            _ => unreachable!(),
                        }
                    }
                    JobState::Recording | JobState::Transcribing => break,
                }
            }
            remove_empty = q.is_empty();
        }
        if remove_empty {
            self.queues.remove(session_id);
        }
        out
    }

    /// Called when the user sends a prompt for `session_id` while earlier dictation clips are
    /// still transcribing: clears `base` and `live_active` on all in-flight
    /// jobs so completed clips append cleanly into the fresh next draft without restoring
    /// pre-send text.
    pub fn on_session_sent(&mut self, session_id: &SessionId) {
        if let Some(q) = self.queues.get_mut(session_id) {
            for job in q.iter_mut() {
                job.base = None;
                job.live_active = false;
                job.interim_applied = false;
            }
        }
    }

    /// Clear all stuck jobs on WebSocket disconnect (`LinkState::Closed`), returning affected
    /// session IDs so callers can clear pending counters and surface a disconnect notice.
    pub fn on_link_closed(&mut self) -> Vec<SessionId> {
        let sids: Vec<SessionId> = self.queues.keys().cloned().collect();
        self.queues.clear();
        self.id_to_session.clear();
        sids
    }

    /// Number of queued non-recording (`Transcribing` or `Ready`) clips waiting for `session_id`.
    pub fn pending_for(&self, session_id: &SessionId) -> usize {
        self.queues
            .get(session_id)
            .map(|q| {
                q.iter()
                    .filter(|j| matches!(j.state, JobState::Transcribing | JobState::Ready(_)))
                    .count()
            })
            .unwrap_or(0)
    }

    /// Whether `id` is still tracked in any queue.
    pub fn contains(&self, id: u32) -> bool {
        self.id_to_session.contains_key(&id)
    }

    /// Session owning `id`, if still queued.
    pub fn session_of(&self, id: u32) -> Option<SessionId> {
        self.id_to_session.get(&id).cloned()
    }
}

/// Convert a browser DOM UTF-16 code-unit offset (`selectionStart` / `selectionEnd`) into a valid
/// UTF-8 byte offset inside `s`, clamped cleanly to `s.len()`. Always returns a char boundary.
pub fn utf16_to_byte_offset(s: &str, utf16_units: usize) -> usize {
    let mut seen = 0usize;
    for (byte_idx, ch) in s.char_indices() {
        if seen >= utf16_units {
            return byte_idx;
        }
        seen += ch.len_utf16();
    }
    s.len()
}

/// Clamp `byte_offset` down to the nearest valid UTF-8 char boundary `<= s.len()`.
pub fn clamp_char_boundary(s: &str, byte_offset: usize) -> usize {
    let mut at = byte_offset.min(s.len());
    while at > 0 && !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Result of splicing or appending committed dictation text into a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpliceResult {
    pub text: String,
    /// UTF-8 byte offset right at the end of the newly inserted dictation text (always a valid
    /// char boundary `<= text.len()`).
    pub caret_byte: usize,
    /// `true` when text was spliced at the clip's captured `(orig, pos)` anchor; `false` when
    /// appended to `current` (e.g., sequential queued clips or user typed while transcribing).
    pub spliced_at_anchor: bool,
}

/// Splice committed dictation text at `base = Some((orig, pos))` when the draft still matches
/// `orig` (or holds live interim preview for this clip), otherwise append cleanly to `current`
/// with a single space separator so manual typing while transcribing is never clobbered.
/// Returns the resulting text alongside the exact UTF-8 byte caret offset after the inserted text.
pub fn splice_or_append_with_caret(
    current: &str,
    text: &str,
    base: Option<(&str, usize)>,
    interim_applied: bool,
) -> SpliceResult {
    let text = text.trim();
    let effective_base = match base {
        Some((orig, pos)) if interim_applied || current == orig => Some((orig, pos)),
        _ => None,
    };
    match effective_base {
        Some((orig, pos)) => {
            let pos = clamp_char_boundary(orig, pos);
            if text.is_empty() {
                return SpliceResult {
                    text: orig.to_owned(),
                    caret_byte: pos,
                    spliced_at_anchor: true,
                };
            }
            let sep_before = if pos > 0 && !orig[..pos].ends_with(char::is_whitespace) {
                " "
            } else {
                ""
            };
            let sep_after = if pos < orig.len() && !orig[pos..].starts_with(char::is_whitespace) {
                " "
            } else {
                ""
            };
            let head = format!("{}{}{}", &orig[..pos], sep_before, text);
            let caret_byte = head.len();
            let out = format!("{}{}{}", head, sep_after, &orig[pos..]);
            SpliceResult { text: out, caret_byte, spliced_at_anchor: true }
        }
        None => {
            if text.is_empty() {
                return SpliceResult {
                    text: current.to_owned(),
                    caret_byte: current.len(),
                    spliced_at_anchor: false,
                };
            }
            let out = if current.is_empty() {
                text.to_owned()
            } else if current.ends_with(char::is_whitespace) {
                format!("{current}{text}")
            } else {
                format!("{current} {text}")
            };
            let caret_byte = out.len();
            SpliceResult { text: out, caret_byte, spliced_at_anchor: false }
        }
    }
}

/// Splice committed dictation text at `base = Some((orig, pos))` when the draft still matches
/// `orig` (or holds live interim preview for this clip), otherwise append cleanly to `current`
/// with a single space separator so manual typing while transcribing is never clobbered.
pub fn splice_or_append(
    current: &str,
    text: &str,
    base: Option<(&str, usize)>,
    interim_applied: bool,
) -> String {
    splice_or_append_with_caret(current, text, base, interim_applied).text
}

/// Safety timeout (ms) for a deferred send waiting on in-flight dictation transcription
/// Prevents an indefinite wait if STT never answers.
pub const PENDING_SEND_TIMEOUT_MS: i32 = 15_000;

/// What pressing Enter or clicking Send should do given current dictation state
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendAction {
    /// No dictation is in flight: send synchronously with zero delay.
    SendNow,
    /// Dictation stop/finalization is still in flight: hold the send until transcription commits,
    /// then emit the single complete prompt once.
    DeferUntilTranscribed,
    /// Microphone is actively recording: never send mid-recording.
    IgnoreWhileListening,
}

/// Decide whether a user-triggered send runs immediately, waits for in-flight transcription,
/// or is ignored because the microphone is still open.
pub fn decide_send(listening: bool, pending_transcriptions: usize) -> SendAction {
    if listening {
        SendAction::IgnoreWhileListening
    } else if pending_transcriptions > 0 {
        SendAction::DeferUntilTranscribed
    } else {
        SendAction::SendNow
    }
}

/// How an armed deferred send resolves as dictation state updates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingSendResolution {
    /// Still transcribing — keep waiting.
    KeepWaiting,
    /// Queue drained cleanly with non-empty final draft text — send the single complete prompt now.
    FlushNow,
    /// Abort deferred send without sending (transcription errored, new recording started, or final text empty).
    Cancel,
}

pub fn resolve_pending_send(
    listening: bool,
    pending_transcriptions: usize,
    has_dictation_error: bool,
    draft_trimmed_non_empty: bool,
) -> PendingSendResolution {
    if listening || has_dictation_error {
        return PendingSendResolution::Cancel;
    }
    if pending_transcriptions > 0 {
        return PendingSendResolution::KeepWaiting;
    }
    if draft_trimmed_non_empty {
        PendingSendResolution::FlushNow
    } else {
        PendingSendResolution::Cancel
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sid(s: &str) -> SessionId {
        SessionId::new(s)
    }

    fn apply_drains(draft: &mut String, events: &[DrainEvent]) -> Vec<String> {
        let mut errs = Vec::new();
        for ev in events {
            match ev {
                DrainEvent::Commit { text, base, interim_applied, .. } => {
                    *draft = splice_or_append(
                        draft,
                        text,
                        base.as_ref().map(|(o, p)| (o.as_str(), *p)),
                        *interim_applied,
                    );
                }
                DrainEvent::Failed { error, .. } => errs.push(error.clone()),
            }
        }
        errs
    }

    #[test]
    fn rapid_fire_out_of_order_completions_commit_in_strict_fifo_order() {
        let mut q = DictationQueues::new();
        let s = sid("chat-1");
        let mut draft = String::new();

        // Clip 1 starts & stops (Transcribing).
        q.start_job(1, s.clone(), Some("p1".into()), Some((draft.clone(), 0)));
        assert!(q.stop_recording(1, false).1.is_empty());
        assert_eq!(q.pending_for(&s), 1);

        // Clip 2 starts & stops BEFORE clip 1 returns.
        q.start_job(2, s.clone(), Some("p1".into()), Some((draft.clone(), 0)));
        assert!(q.stop_recording(2, false).1.is_empty());
        assert_eq!(q.pending_for(&s), 2);

        // Clip 3 starts & stops BEFORE clips 1 & 2 return.
        q.start_job(3, s.clone(), Some("p1".into()), Some((draft.clone(), 0)));
        assert!(q.stop_recording(3, false).1.is_empty());
        assert_eq!(q.pending_for(&s), 3);

        // Clip 3 finishes FIRST -> stays queued behind 1 & 2.
        let r3 = q.on_host_frame(3, "third".into(), true, None);
        assert!(r3.drained.is_empty());

        // Clip 2 finishes SECOND -> stays queued behind 1.
        let r2 = q.on_host_frame(2, "second".into(), true, None);
        assert!(r2.drained.is_empty());

        // Clip 1 finishes LAST -> drains 1, 2, 3 in strict FIFO spoken order!
        let r1 = q.on_host_frame(1, "first".into(), true, None);
        assert_eq!(r1.drained.len(), 3);
        apply_drains(&mut draft, &r1.drained);
        assert_eq!(draft, "first second third");
        assert_eq!(q.pending_for(&s), 0);
    }

    #[test]
    fn escape_discard_and_abort_never_cancel_earlier_transcribing_or_deadlock() {
        let mut q = DictationQueues::new();
        let s = sid("chat-1");
        let mut draft = String::new();

        // Clip 1 transcribing, Clip 2 recording -> Escape cancels ONLY Clip 2!
        q.start_job(1, s.clone(), None, Some((draft.clone(), 0)));
        q.stop_recording(1, false);
        q.start_job(2, s.clone(), None, Some((draft.clone(), 0)));
        let (_, d_esc) = q.stop_recording(2, true);
        assert!(d_esc.is_empty());
        assert!(!q.contains(2));
        assert!(q.contains(1));

        // Clip 1 completes cleanly.
        let r1 = q.on_host_frame(1, "kept".into(), true, None);
        apply_drains(&mut draft, &r1.drained);
        assert_eq!(draft, "kept");

        // Late duplicate frame for discarded Clip 2 is silently ignored.
        let late = q.on_host_frame(2, "ghost".into(), true, None);
        assert!(late.drained.is_empty());
        assert_eq!(draft, "kept");

        // Head-of-line abort (e.g. mic-open error on Clip 3 while Clip 4 is already Ready) drains immediately!
        q.start_job(3, s.clone(), None, None);
        q.start_job(4, s.clone(), None, None);
        q.stop_recording(4, false);
        q.on_host_frame(4, "after-abort".into(), true, None);
        let (_, drained_after_abort) = q.abort_job(3);
        apply_drains(&mut draft, &drained_after_abort);
        assert_eq!(draft, "kept after-abort");
    }

    #[test]
    fn failed_head_drains_non_blocking_so_later_clips_land() {
        let mut q = DictationQueues::new();
        let s = sid("chat-1");
        let mut draft = String::new();

        q.start_job(1, s.clone(), None, None);
        q.stop_recording(1, false);
        q.start_job(2, s.clone(), None, None);
        q.stop_recording(2, false);

        // Clip 2 arrives Ready first; Clip 1 then fails.
        assert!(q.on_host_frame(2, "good clip".into(), true, None).drained.is_empty());
        let r1 = q.on_host_frame(1, String::new(), true, Some("timeout".into()));
        let errs = apply_drains(&mut draft, &r1.drained);
        assert_eq!(errs, vec!["timeout"]);
        assert_eq!(draft, "good clip");
        assert_eq!(q.pending_for(&s), 0);
    }

    #[test]
    fn cross_pane_sessions_drain_independently() {
        let mut q = DictationQueues::new();
        let sa = sid("chat-a");
        let sb = sid("chat-b");
        let (mut draft_a, mut draft_b) = (String::new(), String::new());

        q.start_job(1, sa.clone(), Some("pane-a".into()), None);
        q.stop_recording(1, false);
        q.start_job(2, sb.clone(), Some("pane-b".into()), None);
        q.stop_recording(2, false);

        // Pane B finishes first and commits immediately without waiting on Pane A!
        let rb = q.on_host_frame(2, "for b".into(), true, None);
        assert_eq!(rb.session_id.as_ref(), Some(&sb));
        apply_drains(&mut draft_b, &rb.drained);
        assert_eq!(draft_b, "for b");
        assert_eq!(q.pending_for(&sa), 1);
        assert_eq!(q.pending_for(&sb), 0);

        // Pane A finishes later and commits to Pane A.
        let ra = q.on_host_frame(1, "for a".into(), true, None);
        apply_drains(&mut draft_a, &ra.drained);
        assert_eq!(draft_a, "for a");
        assert_eq!(q.pending_for(&sa), 0);
    }

    #[test]
    fn send_while_transcribing_clears_base_so_clip_appends_into_fresh_draft() {
        let mut q = DictationQueues::new();
        let s = sid("chat-1");
        let mut draft = "already sent".to_owned();

        q.start_job(1, s.clone(), None, Some((draft.clone(), draft.len())));
        q.stop_recording(1, false);

        // User hits Send while Clip 1 is transcribing -> draft clears and queue drops pre-send base.
        draft.clear();
        q.on_session_sent(&s);

        let r1 = q.on_host_frame(1, "next message".into(), true, None);
        apply_drains(&mut draft, &r1.drained);
        assert_eq!(draft, "next message", "must never restore pre-send draft");
    }

    #[test]
    fn local_live_interim_reverts_cleanly_when_second_clip_starts_early() {
        let mut q = DictationQueues::new();
        let s = sid("chat-1");
        let mut draft = "Hello".to_owned();

        q.start_job(1, s.clone(), None, Some((draft.clone(), 5)));
        let interim = q.on_host_frame(1, "wor".into(), false, None);
        assert!(interim.is_live_interim);
        draft = "Hello wor".into();
        q.stop_recording(1, false);

        // Second clip starts before clip 1's final done arrives -> tells caller to revert partial interim!
        let st = q.start_job(2, s.clone(), None, Some((draft.clone(), draft.len())));
        assert_eq!(st.revert_draft_to, Some(("Hello".to_owned(), 5)));
        draft = st.revert_draft_to.unwrap().0;
        q.stop_recording(2, false);

        q.on_host_frame(2, "again".into(), true, None);
        let r1 = q.on_host_frame(1, "world".into(), true, None);
        apply_drains(&mut draft, &r1.drained);
        assert_eq!(draft, "Hello world again");
    }

    #[test]
    fn link_closed_clears_all_stuck_jobs() {
        let mut q = DictationQueues::new();
        let sa = sid("chat-a");
        q.start_job(1, sa.clone(), None, None);
        q.stop_recording(1, false);
        assert_eq!(q.pending_for(&sa), 1);
        let affected = q.on_link_closed();
        assert_eq!(affected, vec![sa.clone()]);
        assert_eq!(q.pending_for(&sa), 0);
        assert!(!q.contains(1));
    }

    #[test]
    fn typing_while_transcribing_is_never_clobbered_by_stale_base() {
        let mut q = DictationQueues::new();
        let s = sid("chat-1");
        let mut draft = String::new();

        q.start_job(1, s.clone(), None, Some((draft.clone(), 0)));
        q.stop_recording(1, false);

        // User manually types while Clip 1 is transcribing -> final commit appends instead of overwriting!
        draft.push_str("typed while waiting");
        let r1 = q.on_host_frame(1, "spoken words".into(), true, None);
        apply_drains(&mut draft, &r1.drained);
        assert_eq!(draft, "typed while waiting spoken words");
    }

    #[test]
    fn utf16_to_byte_offset_handles_ascii_multibyte_and_surrogate_pairs() {
        let s = "🚀 héllo 日本";
        assert_eq!(utf16_to_byte_offset(s, 0), 0);
        // '🚀' is 2 UTF-16 code units, 4 UTF-8 bytes.
        assert_eq!(utf16_to_byte_offset(s, 2), 4);
        // "🚀 " is 3 UTF-16 units, 5 UTF-8 bytes.
        assert_eq!(utf16_to_byte_offset(s, 3), 5);
        // "🚀 hé" is 5 UTF-16 units, 8 UTF-8 bytes ('é' = 2 bytes, 1 UTF-16 unit).
        assert_eq!(utf16_to_byte_offset(s, 5), 8);
        assert_eq!(utf16_to_byte_offset(s, 999), s.len());
        // Mid-surrogate (1 UTF-16 unit inside '🚀') advances cleanly to a valid char boundary (4).
        assert!(s.is_char_boundary(utf16_to_byte_offset(s, 1)));
        // clamp_char_boundary never panics on mid-character byte indices.
        assert_eq!(clamp_char_boundary(s, 2), 0);
        assert_eq!(clamp_char_boundary(s, 7), 6);
        assert_eq!(clamp_char_boundary(s, 999), s.len());
    }

    #[test]
    fn splice_or_append_with_caret_reports_exact_post_commit_byte_offset() {
        // 1. End-of-box after shorter streaming partial -> caret lands at very end of final text.
        let r1 = splice_or_append_with_caret(
            "the cursor doesn't go to the end of the",
            "the end of the dictation.",
            Some(("the cursor doesn't go to", 24)),
            true,
        );
        assert_eq!(r1.text, "the cursor doesn't go to the end of the dictation.");
        assert_eq!(r1.caret_byte, r1.text.len());
        assert!(r1.spliced_at_anchor);

        // 2. Mid-sentence insertion -> caret lands right after inserted dictation, before trailing text.
        let r2 = splice_or_append_with_caret(
            "Hello brave world",
            "brave new",
            Some(("Hello world", 5)),
            true,
        );
        assert_eq!(r2.text, "Hello brave new world");
        assert_eq!(r2.caret_byte, "Hello brave new".len());
        assert!(r2.spliced_at_anchor);

        // 3. Mid-sentence insertion after emoji using UTF-16 -> UTF-8 conversion.
        let orig = "🚀 alpha omega";
        let pos = utf16_to_byte_offset(orig, "🚀 alpha".encode_utf16().count());
        let r3 = splice_or_append_with_caret(orig, "beta gamma", Some((orig, pos)), false);
        assert_eq!(r3.text, "🚀 alpha beta gamma omega");
        assert_eq!(r3.caret_byte, "🚀 alpha beta gamma".len());
        assert!(r3.spliced_at_anchor);

        // 4. Append branch (queued clip #2 or manual typing while transcribing).
        let r4 = splice_or_append_with_caret("First sentence.", "Second sentence.", None, false);
        assert_eq!(r4.text, "First sentence. Second sentence.");
        assert_eq!(r4.caret_byte, r4.text.len());
        assert!(!r4.spliced_at_anchor);

        // 5. Empty final transcription after interim -> reverts to orig and restores caret to anchor.
        let r5 = splice_or_append_with_caret("Hello partial world", "   ", Some(("Hello world", 5)), true);
        assert_eq!(r5.text, "Hello world");
        assert_eq!(r5.caret_byte, 5);
        assert!(r5.spliced_at_anchor);
    }

    #[test]
    fn deferred_send_waits_for_final_transcript_sends_once_and_leaves_composer_empty() {
        let mut q = DictationQueues::new();
        let s = sid("chat-send-race");
        let mut draft = String::new();
        let mut sent: Vec<String> = Vec::new();

        // Ordinary typing (pending == 0, not listening) sends immediately with zero delay.
        assert_eq!(decide_send(false, q.pending_for(&s)), SendAction::SendNow);

        // Start recording, receive live interim preview, then stop (now transcribing).
        q.start_job(1, s.clone(), Some("p1".into()), Some((draft.clone(), 0)));
        assert_eq!(decide_send(true, q.pending_for(&s)), SendAction::IgnoreWhileListening);
        let interim = q.on_host_frame(1, "fix the log".into(), false, None);
        assert!(interim.is_live_interim);
        draft = "fix the log".into();
        q.stop_recording(1, false);
        assert_eq!(q.pending_for(&s), 1);

        // User hits Enter immediately while final transcription is still in flight -> defer!
        assert_eq!(decide_send(false, q.pending_for(&s)), SendAction::DeferUntilTranscribed);
        assert_eq!(
            resolve_pending_send(false, q.pending_for(&s), false, !draft.trim().is_empty()),
            PendingSendResolution::KeepWaiting
        );
        assert!(sent.is_empty(), "must not send interim preview early");

        // Final transcript arrives -> replaces interim atomically, pending hits 0 -> flush once!
        let fin = q.on_host_frame(1, "fix the login bug cleanly".into(), true, None);
        apply_drains(&mut draft, &fin.drained);
        assert_eq!(q.pending_for(&s), 0);
        assert_eq!(
            resolve_pending_send(false, q.pending_for(&s), false, !draft.trim().is_empty()),
            PendingSendResolution::FlushNow
        );
        sent.push(draft.trim().to_owned());
        draft.clear();
        q.on_session_sent(&s);

        assert_eq!(sent, vec!["fix the login bug cleanly"]);
        assert!(draft.is_empty(), "composer must be empty after deferred send");

        // Late duplicate/straggler packet for completed job 1 must never resurrect into composer.
        let late = q.on_host_frame(1, "fix the login bug cleanly".into(), true, None);
        apply_drains(&mut draft, &late.drained);
        assert!(draft.is_empty(), "late packet must not duplicate into composer");
    }

    #[test]
    fn deferred_send_cancels_on_error_empty_final_or_new_recording() {
        assert_eq!(
            resolve_pending_send(false, 0, true, true),
            PendingSendResolution::Cancel,
            "failed transcription must never auto-send partial draft"
        );
        assert_eq!(
            resolve_pending_send(false, 0, false, false),
            PendingSendResolution::Cancel,
            "empty final transcript must not send empty prompt"
        );
        assert_eq!(
            resolve_pending_send(true, 1, false, true),
            PendingSendResolution::Cancel,
            "starting a new recording cancels prior pending send"
        );
    }
}
