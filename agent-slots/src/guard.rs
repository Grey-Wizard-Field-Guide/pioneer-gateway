//! What a guarded slot call is (step 4 of "Agent readers: the existing slots made general", Plugin principles 3;
//! audit, 1): the call runs on a thread of its own, a panic is caught, and it is bounded by its slot's limit
//! ([`crate::Slot::limit`]). The Gateway alone calls slots, and only it guards them (`host/src/agent/guard.rs`, behind
//! `agent-slots-guarded`); this is the part the behaviour suite proves too, so it lives with the interface.
//!
//! For Running elsewhere the guard, not the agent's reader, fails closed ([`elsewhere`]): "can't tell", a timeout and a
//! panic alike count as held elsewhere, so a reader that forgets the rule, hangs or panics cannot let two apps write one
//! chat.
//!
//! What a guard in the same process cannot catch: an abort, a crash in foreign code, a stack overflow, memory running
//! out. A call that runs out of time cannot be stopped (a thread cannot be killed from outside): its answer is dropped
//! when it comes.

use std::{fmt, sync::mpsc, time::Duration};

use crate::{
    Elsewhere,
    history::{HistoryAt, Next, Stream},
    mirror::Ev,
};

/// Why a guarded call gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    /// It panicked (its message).
    Panicked(String),
    /// It took longer than its slot's limit.
    TimedOut(Duration),
    /// An earlier call of the same slot ran out of time and has not answered yet, so it is not called again until it
    /// has.
    Busy,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::Panicked(m) => write!(f, "it failed ({m})"),
            Fault::TimedOut(d) => write!(f, "it took longer than {} s", d.as_secs_f64()),
            Fault::Busy => write!(f, "an earlier read has not answered yet"),
        }
    }
}

/// A panic's message, as it was given.
fn message(p: &(dyn std::any::Any + Send)) -> String {
    p.downcast_ref::<&str>().map(|s| (*s).to_owned()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "a panic".to_owned())
}

/// Run `f` on a thread of its own, its panic caught, its answer waited for at most `limit`. A call that runs out of
/// time goes on until it ends; its answer is dropped then.
pub fn run<T: Send + 'static>(limit: Duration, f: impl FnOnce() -> T + Send + 'static) -> Result<T, Fault> {
    let (tx, rx) = mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new().name("agent-slot".into()).spawn(move || {
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).map_err(|p| message(&*p));
        // Nobody waits any more after a timeout: the answer is dropped.
        let _ = tx.send(out);
    });
    if let Err(e) = spawned {
        return Err(Fault::Panicked(format!("no thread to read on: {e}")));
    }
    match rx.recv_timeout(limit) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(m)) => Err(Fault::Panicked(m)),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Fault::TimedOut(limit)),
        // The thread ended without sending: only a panic while sending, so a panic.
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(Fault::Panicked("it ended without an answer".into())),
    }
}

/// The words a chat held closed shows as the app holding it ("Live in {HELD} — Start here once it lets go"): the
/// Gateway can't tell whether another app has it.
pub const HELD: &str = "another app, maybe (Pioneer can't tell)";

/// Running elsewhere, failing closed: the reader's answer when it could tell; else (`Err`, why) every one of its
/// conversations counts as held elsewhere: a reader that said "can't tell" ([`Elsewhere::cant_tell`]), timed out or
/// panicked.
pub fn elsewhere(answer: Result<Elsewhere, Fault>) -> Result<Elsewhere, String> {
    match answer {
        Ok(e) if e.cant_tell => Err("it can't tell which of its chats another app has open".into()),
        Ok(e) => Ok(e),
        Err(f) => Err(f.to_string()),
    }
}

/// How a guarded history stream ended (step 5; audit, 1: streams are bounded per item, not per call).
#[derive(Debug, Clone, PartialEq)]
pub enum End {
    /// It caught up here and ended.
    Caught(HistoryAt),
    /// It caught up here, then had nothing new for the idle limit: closed, to be opened again from here.
    Idle(HistoryAt),
    /// It ended without saying where it caught up (the last line's place, if any, holds).
    Ended,
    /// It stepped aside on a record in a shape it does not know (why).
    Aside(String),
    /// It failed: a panic, or an item that took longer than the limit for one item.
    Fault(Fault),
}

/// What a guarded history stream gave: each record's events with the place after it, and how it ended.
#[derive(Debug, Clone, PartialEq)]
pub struct Followed {
    pub lines: Vec<(Vec<Ev>, HistoryAt)>,
    pub end: End,
}

impl Followed {
    /// Every event, in order.
    pub fn events(&self) -> Vec<Ev> {
        self.lines.iter().flat_map(|(e, _)| e.iter().cloned()).collect()
    }

    /// Where to go on from: where it caught up, else after its last record read (`None`: where it was opened).
    pub fn at(&self) -> Option<&HistoryAt> {
        match &self.end {
            End::Caught(at) | End::Idle(at) => Some(at),
            _ => self.lines.last().map(|(_, at)| at),
        }
    }
}

/// Follow a history stream on a thread of its own, its panic caught: each next answer waited for at most `item`, and
/// once it has caught up at most `idle` (nothing new by then: closed, not a fault). A fault or a step aside keeps
/// what came before it. A stream left waiting goes on until its next answer; that answer is dropped.
pub fn follow(item: Duration, idle: Duration, open: impl FnOnce() -> Stream + Send + 'static) -> Followed {
    let (tx, rx) = mpsc::sync_channel::<Result<Next, String>>(16);
    let spawned = std::thread::Builder::new().name("agent-history".into()).spawn(move || {
        let fed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            for n in open() {
                if tx.send(Ok(n)).is_err() {
                    // Nobody follows it any more.
                    return;
                }
            }
        }));
        if let Err(p) = fed {
            let _ = tx.send(Err(message(&*p)));
        }
    });
    let mut lines = Vec::new();
    if let Err(e) = spawned {
        return Followed { lines, end: End::Fault(Fault::Panicked(format!("no thread to read on: {e}"))) };
    }
    let mut caught: Option<HistoryAt> = None;
    loop {
        let wait = if caught.is_some() { idle } else { item };
        let end = match rx.recv_timeout(wait) {
            Ok(Ok(Next::Line(e, at))) => {
                caught = None;
                lines.push((e, at));
                continue;
            }
            Ok(Ok(Next::Caught(at))) => {
                caught = Some(at);
                continue;
            }
            Ok(Ok(Next::Aside(why))) => End::Aside(why),
            Ok(Err(m)) => End::Fault(Fault::Panicked(m)),
            Err(mpsc::RecvTimeoutError::Timeout) => match caught.take() {
                Some(at) => End::Idle(at),
                None => End::Fault(Fault::TimedOut(item)),
            },
            Err(mpsc::RecvTimeoutError::Disconnected) => match caught.take() {
                Some(at) => End::Caught(at),
                None => End::Ended,
            },
        };
        return Followed { lines, end };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(offset: u64) -> HistoryAt {
        HistoryAt { source: "/r".into(), offset, open_turn: false, child: false }
    }

    /// A stream that catches up and ends is read whole; one that caught up and then stays quiet is closed at the idle
    /// limit (not a fault) at the place it caught up; one whose next item overruns the item limit is a fault, keeping
    /// what came before; a step aside and a panic keep what came before.
    #[test]
    fn a_stream_is_bounded_per_item_and_closed_when_idle() {
        let (item, idle) = (Duration::from_millis(200), Duration::from_millis(100));
        let line = |n| Next::Line(vec![], at(n));
        let whole = follow(item, idle, move || Box::new(vec![line(1), line(2), Next::Caught(at(2))].into_iter()));
        assert_eq!((whole.lines.len(), whole.end.clone(), whole.at()), (2, End::Caught(at(2)), Some(&at(2))));
        let t = std::time::Instant::now();
        let quiet = follow(item, idle, move || Box::new(vec![line(1), Next::Caught(at(1))].into_iter().chain(std::iter::from_fn(|| {
            std::thread::sleep(Duration::from_secs(2));
            None
        }))));
        assert_eq!(quiet.end, End::Idle(at(1)));
        assert!(t.elapsed() < Duration::from_millis(1500), "waited past the idle limit");
        let slow = follow(item, idle, move || Box::new(vec![line(1)].into_iter().chain(std::iter::from_fn(|| {
            std::thread::sleep(Duration::from_secs(2));
            None
        }))));
        assert_eq!((slow.lines.len(), slow.end.clone(), slow.at()), (1, End::Fault(Fault::TimedOut(item)), Some(&at(1))));
        let aside = follow(item, idle, move || Box::new(vec![line(1), Next::Aside("x".into()), line(9)].into_iter()));
        assert_eq!((aside.lines.len(), aside.end.clone(), aside.at()), (1, End::Aside("x".into()), Some(&at(1))));
        let panics = follow(item, idle, move || Box::new(vec![line(1)].into_iter().chain(std::iter::from_fn(|| panic!("a bad record")))));
        assert_eq!((panics.lines.len(), panics.end.clone()), (1, End::Fault(Fault::Panicked("a bad record".into()))));
    }

    #[test]
    fn an_answer_in_time_is_the_answer() {
        assert_eq!(run(Duration::from_secs(5), || 7), Ok(7));
    }

    #[test]
    fn a_panic_is_caught_with_its_message() {
        assert_eq!(run(Duration::from_secs(5), || -> u8 { panic!("bad line") }), Err(Fault::Panicked("bad line".into())));
        let n = 3;
        assert_eq!(run(Duration::from_secs(5), move || -> u8 { panic!("line {n}") }), Err(Fault::Panicked("line 3".into())));
    }

    #[test]
    fn a_call_past_its_limit_times_out() {
        let t = std::time::Instant::now();
        let r = run(Duration::from_millis(50), || std::thread::sleep(Duration::from_millis(400)));
        assert_eq!(r, Err(Fault::TimedOut(Duration::from_millis(50))));
        assert!(t.elapsed() < Duration::from_millis(300), "waited for the slow call");
    }

    #[test]
    fn running_elsewhere_fails_closed() {
        let free = Elsewhere::default();
        assert!(elsewhere(Ok(free.clone())).is_ok());
        assert!(elsewhere(Ok(Elsewhere { cant_tell: true, ..free })).is_err());
        assert!(elsewhere(Err(Fault::Panicked("x".into()))).is_err());
        assert!(elsewhere(Err(Fault::TimedOut(Duration::from_secs(1)))).is_err());
        assert!(elsewhere(Err(Fault::Busy)).is_err());
    }
}
