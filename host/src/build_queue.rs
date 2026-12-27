//! Gateway-managed cooperative Rust build queueing.
//!
//! Keeps parallel Rust builds from piling up linkers simultaneously by granting bounded
//! concurrency slots (`Quiet: 1`, `Balanced: 2`, `Fast: 3`) over a narrow per-session loopback
//! streaming HTTP route (`POST /build-slot/acquire`), with instant EOF release on crash/`SIGKILL`,
//! round-robin multi-waiter fairness, bounded `10 s` post-restart reclaim, and an internal
//! [`BuildScheduler`] trait seam.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

/// Narrow per-session token env var passed to spawned agents (strictly separate from `mcp_key`).
pub const BUILD_SLOT_TOKEN_ENV: &str = "PIONEER_BUILD_SLOT_TOKEN";
/// Loopback build-slot acquire URL env var (`http://127.0.0.1:<port>/build-slot/acquire`).
pub const BUILD_SLOT_URL_ENV: &str = "PIONEER_BUILD_SLOT_URL";
/// Set by `shims/cargo` on its child `cargo` process to prevent 1-slot nested-`cargo` self-deadlock.
pub const BUILD_SLOT_HELD_ENV: &str = "PIONEER_BUILD_SLOT_HELD";
/// Spawn-time fallback job count used by `shims/cargo` when Gateway is unreachable (leaves
/// `CARGO_BUILD_JOBS` unset at spawn so live slot `jobs` grants update running chats immediately).
pub const DEFAULT_CARGO_BUILD_JOBS_ENV: &str = "PIONEER_DEFAULT_CARGO_BUILD_JOBS";

/// Maximum hold time before a slot is returned to the pool (without killing the running build).
pub const MAX_HOLD_SECS: u64 = 15 * 60;
/// Maximum time a waiter queues before starting with `CARGO_BUILD_JOBS=1`.
pub const MAX_WAIT_SECS: u64 = 120;
/// Post-startup window during which `reclaim: true` is accepted (at most 1/session, capped at slot cap).
pub const RECLAIM_WINDOW_SECS: u64 = 10;
/// Hard request body limit on `POST /build-slot/acquire` (token + subcommand + reclaim only).
pub const MAX_ACQUIRE_BODY_BYTES: usize = 256;
/// Maximum concurrent open acquire streams per session token.
pub const MAX_OPEN_CONNS_PER_TOKEN: usize = 8;
/// Maximum concurrent open acquire streams across the entire Gateway.
pub const MAX_OPEN_CONNS_GLOBAL: usize = 64;

/// Target execution pool for the [`BuildScheduler`] trait seam.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildTarget {
    Local,
}

pub use wire::{ActiveSlotInfo, BuildQueueSnapshot};

/// Clean internal scheduler trait factoring local slot pooling away from future remote build nodes.
pub trait BuildScheduler: Send + Sync {
    fn target(&self) -> BuildTarget;
    fn snapshot(&self, is_private_session: &dyn Fn(&str) -> bool) -> BuildQueueSnapshot;
    fn set_limits(&self, max_slots: usize, jobs_per_slot: usize);
    fn release_slot(&self, lease_id: u64) -> bool;
    fn release_oldest_slot(&self) -> bool;
}

/// Strictly validated request payload for `POST /build-slot/acquire` (never accepts args or cwd).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcquireRequest {
    pub token: String,
    pub subcommand: String,
    #[serde(default)]
    pub reclaim: bool,
}

/// Minimal response events streamed back to `shims/cargo` (zero other-session names or counts).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum AcquireEvent {
    Queued { queued: bool, position: usize },
    Granted { granted: bool, jobs: usize },
}

#[derive(Debug, Clone)]
pub struct TokenInfo {
    pub session_id: String,
    pub label: String,
}

#[derive(Debug)]
struct ActiveLease {
    lease_id: u64,
    session_id: String,
    label: String,
    subcommand: String,
    started_at: Instant,
    released_early: bool,
}

struct Waiter {
    waiter_id: u64,
    subcommand: String,
    tx: oneshot::Sender<(u64, usize)>,
}

struct SessionWaitQueue {
    session_id: String,
    label: String,
    waiters: VecDeque<Waiter>,
}

struct PoolInner {
    started_at: Instant,
    max_slots: usize,
    jobs_per_slot: usize,
    max_hold: Duration,
    reclaim_window: Duration,
    next_id: u64,
    tokens: HashMap<String, TokenInfo>,
    reclaimed_sessions: HashSet<String>,
    open_conns_by_token: HashMap<String, usize>,
    open_conns_global: usize,
    active: Vec<ActiveLease>,
    queues: VecDeque<SessionWaitQueue>,
}

/// Gateway's local in-memory Rust build slot pool.
pub struct LocalBuildPool {
    inner: Mutex<PoolInner>,
}

/// RAII guard tracking an open `/build-slot/acquire` HTTP connection against per-token & global caps.
pub struct ConnGuard {
    pool: Arc<LocalBuildPool>,
    token: String,
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        let mut g = self.pool.inner.lock().unwrap();
        g.open_conns_global = g.open_conns_global.saturating_sub(1);
        if let Some(c) = g.open_conns_by_token.get_mut(&self.token) {
            *c = c.saturating_sub(1);
            if *c == 0 {
                g.open_conns_by_token.remove(&self.token);
            }
        }
    }
}

/// RAII guard that releases an active build slot immediately when the client stream drops/EOF's.
pub struct LeaseGuard {
    pool: Arc<LocalBuildPool>,
    lease_id: u64,
}

impl LeaseGuard {
    pub fn lease_id(&self) -> u64 {
        self.lease_id
    }
}

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        self.pool.drop_lease(self.lease_id);
    }
}

/// RAII guard that removes a queued waiter if the client disconnects before being granted a slot.
pub struct WaiterGuard {
    pool: Arc<LocalBuildPool>,
    waiter_id: u64,
    armed: bool,
}

impl WaiterGuard {
    pub fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for WaiterGuard {
    fn drop(&mut self) {
        if self.armed {
            self.pool.cancel_waiter(self.waiter_id);
        }
    }
}

/// Outcome of calling [`LocalBuildPool::try_acquire_or_enqueue`].
pub enum AcquireOutcome {
    Granted { guard: LeaseGuard, jobs: usize },
    Queued {
        waiter_guard: WaiterGuard,
        position: usize,
        rx: oneshot::Receiver<(u64, usize)>,
    },
}

/// Clamp `jobs` cleanly to `[1, 16]` and `1..=max(1, cores - 2)`.
pub fn clamp_build_jobs(jobs: usize, cores: usize) -> usize {
    let max_cores = cores.saturating_sub(2).max(1).min(16);
    jobs.clamp(1, max_cores)
}

/// Sanitize a Cargo subcommand name received from `shims/cargo` (ASCII alnum / `-` / `_`, max 32 chars).
pub fn sanitize_subcommand(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.len() > 32 {
        return None;
    }
    if s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
        Some(s.to_owned())
    } else {
        None
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn generate_token_128bit() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    let mut f = std::fs::File::open("/dev/urandom").expect("open /dev/urandom for build-slot token");
    f.read_exact(&mut bytes).expect("read /dev/urandom for build-slot token");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Process-wide registry of minted build-slot token values so transcript and memory redaction
/// scrubs bare token values (e.g. `echo $PIONEER_BUILD_SLOT_TOKEN`) as well as `KEY=value` forms.
static REDACT_TOKENS: std::sync::OnceLock<Mutex<VecDeque<String>>> = std::sync::OnceLock::new();
const MAX_TRACKED_REDACT_TOKENS: usize = 128;

fn register_token_for_redaction(tok: &str) {
    let reg = REDACT_TOKENS.get_or_init(|| Mutex::new(VecDeque::new()));
    let mut g = reg.lock().unwrap();
    if !g.iter().any(|x| x == tok) {
        if g.len() >= MAX_TRACKED_REDACT_TOKENS {
            g.pop_front();
        }
        g.push_back(tok.to_owned());
    }
}

/// Redact any `PIONEER_BUILD_SLOT_TOKEN=<value>` occurrence AND any bare minted build-slot token
/// value from transcripts or memory capture text.
pub fn redact_build_slot_tokens(text: &str) -> String {
    const PREFIX: &str = "PIONEER_BUILD_SLOT_TOKEN=";
    let mut current = if text.contains(PREFIX) {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(idx) = rest.find(PREFIX) {
            out.push_str(&rest[..idx]);
            out.push_str(PREFIX);
            out.push_str("<redacted>");
            let after = &rest[idx + PREFIX.len()..];
            let skip = after
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_' || *b == b'-')
                .count();
            rest = &after[skip..];
        }
        out.push_str(rest);
        out
    } else {
        text.to_owned()
    };
    if let Some(reg) = REDACT_TOKENS.get() {
        let tokens: Vec<String> = reg.lock().unwrap().iter().cloned().collect();
        for tok in tokens {
            if !tok.is_empty() && current.contains(&tok) {
                current = current.replace(&tok, "<redacted-build-slot-token>");
            }
        }
    }
    current
}

impl LocalBuildPool {
    pub fn new(max_slots: usize, jobs_per_slot: usize) -> Arc<Self> {
        Self::with_durations(
            max_slots,
            jobs_per_slot,
            Duration::from_secs(MAX_HOLD_SECS),
            Duration::from_secs(RECLAIM_WINDOW_SECS),
        )
    }

    pub fn with_durations(
        max_slots: usize,
        jobs_per_slot: usize,
        max_hold: Duration,
        reclaim_window: Duration,
    ) -> Arc<Self> {
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        Arc::new(Self {
            inner: Mutex::new(PoolInner {
                started_at: Instant::now(),
                max_slots: max_slots.clamp(1, 8),
                jobs_per_slot: clamp_build_jobs(jobs_per_slot, cores),
                max_hold,
                reclaim_window,
                next_id: 1,
                tokens: HashMap::new(),
                reclaimed_sessions: HashSet::new(),
                open_conns_by_token: HashMap::new(),
                open_conns_global: 0,
                active: Vec::new(),
                queues: VecDeque::new(),
            }),
        })
    }

    /// Mint a fresh 128-bit build-slot token bound strictly to `session_id`.
    pub fn mint_token(&self, session_id: &str, label: &str) -> String {
        let tok = generate_token_128bit();
        register_token_for_redaction(&tok);
        let mut g = self.inner.lock().unwrap();
        g.tokens.insert(
            tok.clone(),
            TokenInfo {
                session_id: session_id.to_owned(),
                label: label.to_owned(),
            },
        );
        tok
    }

    /// Revoke a single specific token (e.g. if an agent fails to spawn before binding a session).
    pub fn revoke_token(&self, token: &str) {
        let mut g = self.inner.lock().unwrap();
        g.tokens.remove(token);
    }

    /// Update the real `session_id` / display `label` once an agent session opens (`session/new`).
    pub fn bind_token(&self, token: &str, session_id: &str, label: &str) {
        let mut g = self.inner.lock().unwrap();
        if let Some(info) = g.tokens.get_mut(token) {
            info.session_id = session_id.to_owned();
            info.label = label.to_owned();
        }
    }

    /// Invalidate every build-slot token belonging to `session_id` when the session ends.
    pub fn revoke_session(&self, session_id: &str) {
        let mut g = self.inner.lock().unwrap();
        g.tokens.retain(|_, info| info.session_id != session_id);
        g.reclaimed_sessions.remove(session_id);
    }

    /// Verify a presented build-slot token using constant-time byte comparison.
    pub fn verify_token(&self, presented: &str) -> Option<TokenInfo> {
        if presented.len() != 32 || !presented.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let g = self.inner.lock().unwrap();
        for (stored, info) in &g.tokens {
            if constant_time_eq(stored.as_bytes(), presented.as_bytes()) {
                return Some(info.clone());
            }
        }
        None
    }

    /// Track an open `/build-slot/acquire` stream against per-token & global connection limits.
    pub fn track_connection(self: &Arc<Self>, token: &str) -> Option<ConnGuard> {
        let mut g = self.inner.lock().unwrap();
        if g.open_conns_global >= MAX_OPEN_CONNS_GLOBAL {
            return None;
        }
        let per_tok = g.open_conns_by_token.get(token).copied().unwrap_or(0);
        if per_tok >= MAX_OPEN_CONNS_PER_TOKEN {
            return None;
        }
        g.open_conns_global += 1;
        *g.open_conns_by_token.entry(token.to_owned()).or_insert(0) += 1;
        Some(ConnGuard {
            pool: Arc::clone(self),
            token: token.to_owned(),
        })
    }

    /// Expire any active leases past `max_hold` (freeing their slot without killing the build)
    /// and wake waiting builds in round-robin order.
    pub fn sweep_expired(&self) {
        let mut g = self.inner.lock().unwrap();
        Self::expire_locked(&mut g);
        Self::dispatch_locked(&mut g);
    }

    /// Acquire a build slot immediately (including bounded post-startup `reclaim: true`) or enqueue
    /// FIFO behind this session's waiters in the cross-session round-robin queue.
    pub fn try_acquire_or_enqueue(
        self: &Arc<Self>,
        info: &TokenInfo,
        subcommand: String,
        reclaim: bool,
    ) -> AcquireOutcome {
        let mut g = self.inner.lock().unwrap();
        Self::expire_locked(&mut g);

        let counting_active = g.active.iter().filter(|a| !a.released_early).count();
        let can_reclaim = reclaim
            && g.started_at.elapsed() <= g.reclaim_window
            && !g.reclaimed_sessions.contains(&info.session_id)
            && counting_active < g.max_slots;

        // Cooperative fast path: when no other session is queued, any session may use available
        // free slots (including multiple slots from one session); once contention builds and the
        // wait queue is non-empty, round-robin gives each waiting session one turn per cycle.
        if can_reclaim || (counting_active < g.max_slots && g.queues.is_empty()) {
            if can_reclaim {
                g.reclaimed_sessions.insert(info.session_id.clone());
            }
            let lease_id = g.next_id;
            g.next_id += 1;
            let jobs = g.jobs_per_slot;
            g.active.push(ActiveLease {
                lease_id,
                session_id: info.session_id.clone(),
                label: info.label.clone(),
                subcommand,
                started_at: Instant::now(),
                released_early: false,
            });
            return AcquireOutcome::Granted {
                guard: LeaseGuard { pool: Arc::clone(self), lease_id },
                jobs,
            };
        }

        // Enqueue FIFO inside this session's wait queue (round-robin across sessions; never fails!).
        let waiter_id = g.next_id;
        g.next_id += 1;
        let (tx, rx) = oneshot::channel();
        let waiter = Waiter { waiter_id, subcommand, tx };
        if let Some(sq) = g.queues.iter_mut().find(|q| q.session_id == info.session_id) {
            sq.waiters.push_back(waiter);
        } else {
            let mut waiters = VecDeque::new();
            waiters.push_back(waiter);
            g.queues.push_back(SessionWaitQueue {
                session_id: info.session_id.clone(),
                label: info.label.clone(),
                waiters,
            });
        }
        let position = Self::position_of_locked(&g, waiter_id);
        AcquireOutcome::Queued {
            waiter_guard: WaiterGuard {
                pool: Arc::clone(self),
                waiter_id,
                armed: true,
            },
            position,
            rx,
        }
    }

    /// Wrap a granted `lease_id` received from a waiter's oneshot channel into an RAII [`LeaseGuard`].
    pub fn wrap_granted_lease(self: &Arc<Self>, lease_id: u64) -> LeaseGuard {
        LeaseGuard { pool: Arc::clone(self), lease_id }
    }

    /// Current 1-based queue position of a waiting request.
    pub fn waiter_position(&self, waiter_id: u64) -> usize {
        let g = self.inner.lock().unwrap();
        Self::position_of_locked(&g, waiter_id)
    }

    fn position_of_locked(g: &PoolInner, waiter_id: u64) -> usize {
        // Compute round-robin dispatch order position (1-based).
        let mut pos = 0usize;
        let max_depth = g.queues.iter().map(|q| q.waiters.len()).max().unwrap_or(0);
        for depth in 0..max_depth {
            for sq in &g.queues {
                if let Some(w) = sq.waiters.get(depth) {
                    pos += 1;
                    if w.waiter_id == waiter_id {
                        return pos;
                    }
                }
            }
        }
        pos.max(1)
    }

    fn expire_locked(g: &mut PoolInner) {
        let max_hold = g.max_hold;
        for a in &mut g.active {
            if !a.released_early && a.started_at.elapsed() >= max_hold {
                a.released_early = true;
            }
        }
    }

    fn drop_lease(&self, lease_id: u64) {
        let mut g = self.inner.lock().unwrap();
        g.active.retain(|a| a.lease_id != lease_id);
        Self::expire_locked(&mut g);
        Self::dispatch_locked(&mut g);
    }

    fn cancel_waiter(&self, waiter_id: u64) {
        let mut g = self.inner.lock().unwrap();
        for sq in &mut g.queues {
            sq.waiters.retain(|w| w.waiter_id != waiter_id);
        }
        g.queues.retain(|sq| !sq.waiters.is_empty());
    }

    fn dispatch_locked(g: &mut PoolInner) {
        while g.active.iter().filter(|a| !a.released_early).count() < g.max_slots {
            let Some(mut sq) = g.queues.pop_front() else {
                break;
            };
            let Some(waiter) = sq.waiters.pop_front() else {
                continue;
            };
            let session_id = sq.session_id.clone();
            let label = sq.label.clone();
            if !sq.waiters.is_empty() {
                // Rotate remaining waiters from this session to the back for cross-session round-robin!
                g.queues.push_back(sq);
            }
            let lease_id = g.next_id;
            g.next_id += 1;
            let jobs = g.jobs_per_slot;
            if waiter.tx.send((lease_id, jobs)).is_ok() {
                g.active.push(ActiveLease {
                    lease_id,
                    session_id,
                    label,
                    subcommand: waiter.subcommand,
                    started_at: Instant::now(),
                    released_early: false,
                });
            }
        }
    }
}

impl BuildScheduler for LocalBuildPool {
    fn target(&self) -> BuildTarget {
        BuildTarget::Local
    }

    fn snapshot(&self, is_private_session: &dyn Fn(&str) -> bool) -> BuildQueueSnapshot {
        let mut g = self.inner.lock().unwrap();
        Self::expire_locked(&mut g);
        Self::dispatch_locked(&mut g);
        let active: Vec<ActiveSlotInfo> = g
            .active
            .iter()
            .filter(|a| !a.released_early)
            .map(|a| ActiveSlotInfo {
                lease_id: a.lease_id,
                label: if is_private_session(&a.session_id) {
                    "Private chat".to_owned()
                } else {
                    a.label.clone()
                },
                subcommand: a.subcommand.clone(),
                elapsed_secs: a.started_at.elapsed().as_secs(),
            })
            .collect();
        let waiting_count: usize = g.queues.iter().map(|q| q.waiters.len()).sum();
        BuildQueueSnapshot {
            active_slots: active.len(),
            max_slots: g.max_slots,
            waiting_count,
            jobs_per_slot: g.jobs_per_slot,
            active,
        }
    }

    fn set_limits(&self, max_slots: usize, jobs_per_slot: usize) {
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
        let mut g = self.inner.lock().unwrap();
        g.max_slots = max_slots.clamp(1, 8);
        g.jobs_per_slot = clamp_build_jobs(jobs_per_slot, cores);
        Self::expire_locked(&mut g);
        Self::dispatch_locked(&mut g);
    }

    fn release_slot(&self, lease_id: u64) -> bool {
        let mut g = self.inner.lock().unwrap();
        let mut released = false;
        for a in &mut g.active {
            if a.lease_id == lease_id && !a.released_early {
                a.released_early = true;
                released = true;
                break;
            }
        }
        if released {
            Self::dispatch_locked(&mut g);
        }
        released
    }

    fn release_oldest_slot(&self) -> bool {
        let mut g = self.inner.lock().unwrap();
        let mut released = false;
        if let Some(a) = g.active.iter_mut().find(|a| !a.released_early) {
            a.released_early = true;
            released = true;
        }
        if released {
            Self::dispatch_locked(&mut g);
        }
        released
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn round_robin_multi_waiter_fifo_never_errors_and_releases_on_drop() {
        let pool = LocalBuildPool::new(1, 3);
        let tok_a = pool.mint_token("sess-a", "Chat A");
        let tok_b = pool.mint_token("sess-b", "Chat B");
        let info_a = pool.verify_token(&tok_a).unwrap();
        let info_b = pool.verify_token(&tok_b).unwrap();

        // Slot 1 granted immediately to A.
        let guard_a1 = match pool.try_acquire_or_enqueue(&info_a, "build".into(), false) {
            AcquireOutcome::Granted { guard, jobs } => {
                assert!(jobs >= 1);
                guard
            }
            AcquireOutcome::Queued { .. } => panic!("first build must be granted immediately"),
        };

        // 2nd and 3rd parallel calls from A queue FIFO without erroring, and B queues too.
        let (mut wg_a2, rx_a2) = match pool.try_acquire_or_enqueue(&info_a, "test".into(), false) {
            AcquireOutcome::Queued { waiter_guard, rx, .. } => (waiter_guard, rx),
            AcquireOutcome::Granted { .. } => panic!("expected queued"),
        };
        let (mut wg_a3, rx_a3) = match pool.try_acquire_or_enqueue(&info_a, "clippy".into(), false) {
            AcquireOutcome::Queued { waiter_guard, rx, .. } => (waiter_guard, rx),
            AcquireOutcome::Granted { .. } => panic!("expected queued"),
        };
        let (mut wg_b1, rx_b1) = match pool.try_acquire_or_enqueue(&info_b, "build".into(), false) {
            AcquireOutcome::Queued { waiter_guard, rx, .. } => (waiter_guard, rx),
            AcquireOutcome::Granted { .. } => panic!("expected queued"),
        };

        // Drop A1 -> A2 gets next (A queued first), and A's remaining waiter A3 rotates behind B1!
        drop(guard_a1);
        let (lid_a2, _) = rx_a2.await.unwrap();
        wg_a2.disarm();
        let guard_a2 = pool.wrap_granted_lease(lid_a2);

        // Live preset switch updates jobs for subsequent grants without restarting chats!
        pool.set_limits(1, 2);

        // Drop A2 -> B1 MUST run BEFORE A3 (round-robin fairness across sessions)!
        drop(guard_a2);
        let (lid_b1, jobs_b1) = rx_b1.await.unwrap();
        wg_b1.disarm();
        assert_eq!(jobs_b1, 2.min(std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).saturating_sub(2).max(1)));
        let guard_b1 = pool.wrap_granted_lease(lid_b1);

        // Drop B1 -> A3 runs cleanly!
        drop(guard_b1);
        let (lid_a3, _) = rx_a3.await.unwrap();
        wg_a3.disarm();
        let _guard_a3 = pool.wrap_granted_lease(lid_a3);
    }

    #[tokio::test]
    async fn max_hold_and_owner_release_free_slot_without_killing_and_reclaim_is_bounded() {
        let pool = LocalBuildPool::with_durations(
            1,
            2,
            Duration::from_millis(60),
            Duration::from_millis(200),
        );
        let tok_a = pool.mint_token("sess-a", "Private Secret Project");
        let tok_b = pool.mint_token("sess-b", "Public Chat");
        let info_a = pool.verify_token(&tok_a).unwrap();
        let info_b = pool.verify_token(&tok_b).unwrap();

        // Bounded reclaim succeeds once inside startup window when capacity available.
        let guard_r = match pool.try_acquire_or_enqueue(&info_a, "test".into(), true) {
            AcquireOutcome::Granted { guard, .. } => guard,
            AcquireOutcome::Queued { .. } => panic!("first reclaim should succeed"),
        };
        // Privacy Mode server-side masking on snapshot:
        let snap = pool.snapshot(&|sid| sid == "sess-a");
        assert_eq!(snap.active_slots, 1);
        assert_eq!(snap.active[0].label, "Private chat");

        // Second reclaim from same session while slot is full MUST queue, not bypass cap!
        let (mut wg_b, rx_b) = match pool.try_acquire_or_enqueue(&info_b, "build".into(), true) {
            AcquireOutcome::Queued { waiter_guard, rx, .. } => (waiter_guard, rx),
            AcquireOutcome::Granted { .. } => panic!("reclaim must never exceed max_slots"),
        };

        // Wait past max_hold (60 ms) and sweep -> B gets slot even though guard_r is still held!
        tokio::time::sleep(Duration::from_millis(80)).await;
        pool.sweep_expired();
        let (lid_b, _) = rx_b.await.unwrap();
        wg_b.disarm();
        let _guard_b = pool.wrap_granted_lease(lid_b);

        // Owner Release slot frees B's slot without dropping _guard_b.
        assert!(pool.release_slot(lid_b));
        assert_eq!(pool.snapshot(&|_| false).active_slots, 0);
        drop(guard_r);
    }

    #[test]
    fn token_redaction_and_subcommand_validation_work() {
        let fake_tok = "0123456789abcdef".repeat(2);
        let line = format!("env PIONEER_BUILD_SLOT_TOKEN={fake_tok} PATH=/usr/bin");
        let red = redact_build_slot_tokens(&line);
        assert!(!red.contains(&fake_tok));
        assert!(red.contains("PIONEER_BUILD_SLOT_TOKEN=<redacted>"));

        // Value-based redaction: bare minted token values (e.g. `echo $PIONEER_BUILD_SLOT_TOKEN`
        // or JSON env dump) are also scrubbed anywhere they appear.
        let pool = LocalBuildPool::new(1, 2);
        let minted = pool.mint_token("sess-redact", "Redact");
        let bare = format!("output: {{\"tok\": \"{minted}\"}}");
        let red_bare = redact_build_slot_tokens(&bare);
        assert!(!red_bare.contains(&minted));
        assert!(red_bare.contains("<redacted-build-slot-token>"));
        pool.revoke_token(&minted);
        assert!(pool.verify_token(&minted).is_none());

        assert_eq!(sanitize_subcommand("test"), Some("test".into()));
        assert_eq!(sanitize_subcommand("cargo-nextest"), Some("cargo-nextest".into()));
        assert_eq!(sanitize_subcommand("../evil"), None);
        assert_eq!(sanitize_subcommand("build --token=xyz"), None);
    }
}
