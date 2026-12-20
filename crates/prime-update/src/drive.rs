//! The I/O driver for the sans-I/O state machines: writes what
//! [`prime_proto::ota::Transfer`] or [`prime_proto::screensaver::Upload`]
//! asks for on a [`Session`], feeds them every frame that arrives, and stops
//! them when the caller's cancel signal fires. Both `prime-ctl` and the app
//! run their transfers through [`drive`].

use prime_ble::Session;
use prime_proto::{ota, screensaver, Frame};
use std::future::Future;
use std::time::Duration;
use tokio::time::Instant;

/// What a machine asks for next.
pub enum Step<O> {
    /// Write this request now, then poll again.
    Send {
        function: u8,
        opcode: u16,
        plain: Vec<u8>,
    },
    /// Listen until `until` (time since the start), passing every frame on.
    Wait {
        until: Duration,
    },
    Finished(O),
}

/// A transfer state machine the driver can run.
pub trait Machine {
    type Event;
    type Outcome;
    fn step(&mut self, now: Duration) -> Step<Self::Outcome>;
    fn on_frame(&mut self, now: Duration, frame: &Frame, plain: &[u8]);
    /// Stop: nothing more is sent, and the next step finishes.
    fn abort(&mut self);
    fn take_events(&mut self) -> Vec<Self::Event>;
    /// Packets or chunks acknowledged, and the total.
    fn acked(&self) -> (u16, u16);
}

impl Machine for ota::Transfer {
    type Event = ota::Event;
    type Outcome = ota::Outcome;
    fn step(&mut self, now: Duration) -> Step<ota::Outcome> {
        match self.poll(now) {
            ota::Action::Send(o) => Step::Send {
                function: o.function,
                opcode: o.opcode,
                plain: o.plain,
            },
            ota::Action::Wait { until } => Step::Wait { until },
            ota::Action::Finished(o) => Step::Finished(o),
        }
    }
    fn on_frame(&mut self, now: Duration, frame: &Frame, plain: &[u8]) {
        ota::Transfer::on_frame(self, now, frame, plain)
    }
    fn abort(&mut self) {
        ota::Transfer::abort(self)
    }
    fn take_events(&mut self) -> Vec<ota::Event> {
        ota::Transfer::take_events(self)
    }
    fn acked(&self) -> (u16, u16) {
        let p = self.progress();
        (p.acked, p.total)
    }
}

impl Machine for screensaver::Upload {
    type Event = screensaver::Event;
    type Outcome = screensaver::Outcome;
    fn step(&mut self, now: Duration) -> Step<screensaver::Outcome> {
        match self.poll(now) {
            screensaver::Action::Send(o) => Step::Send {
                function: o.function,
                opcode: o.opcode,
                plain: o.plain,
            },
            screensaver::Action::Wait { until } => Step::Wait { until },
            screensaver::Action::Finished(o) => Step::Finished(o),
        }
    }
    fn on_frame(&mut self, now: Duration, frame: &Frame, plain: &[u8]) {
        screensaver::Upload::on_frame(self, now, frame, plain)
    }
    fn abort(&mut self) {
        screensaver::Upload::abort(self)
    }
    fn take_events(&mut self) -> Vec<screensaver::Event> {
        screensaver::Upload::take_events(self)
    }
    fn acked(&self) -> (u16, u16) {
        let p = self.progress();
        (p.acked, p.total)
    }
}

/// The link failed under a transfer. The machine has been aborted.
#[derive(Debug)]
pub struct Broken {
    pub error: prime_ble::Error,
    /// Acknowledged so far, and the total.
    pub acked: u16,
    pub total: u16,
    /// Writing failed (rather than the link dropping while listening).
    pub during_send: bool,
}

/// Run `m` on `s` until it finishes. `cancel` stops it (once, on its first
/// completion); `on_event` sees every event the machine reports, with the
/// machine. Returns the outcome, or how the link broke.
pub async fn drive<M: Machine>(
    s: &mut Session,
    m: &mut M,
    cancel: impl Future<Output = ()>,
    mut on_event: impl FnMut(&M::Event, &M),
) -> Result<M::Outcome, Broken> {
    let start = Instant::now();
    tokio::pin!(cancel);
    let mut cancelled = false;
    let flush = |m: &mut M, on_event: &mut dyn FnMut(&M::Event, &M)| {
        for e in m.take_events() {
            on_event(&e, m);
        }
    };
    let broken = |m: &mut M, error, during_send| {
        m.abort();
        let (acked, total) = m.acked();
        Broken {
            error,
            acked,
            total,
            during_send,
        }
    };
    let outcome = loop {
        flush(m, &mut on_event);
        match m.step(start.elapsed()) {
            Step::Send {
                function,
                opcode,
                plain,
            } => {
                if let Err(e) = s.send(function, opcode, &plain).await {
                    return Err(broken(m, e, true));
                }
            }
            Step::Wait { until } => {
                let left = until.saturating_sub(start.elapsed());
                tokio::select! {
                    r = s.recv(left) => match r {
                        Ok(Some(i)) => {
                            if let Some(p) = &i.plain {
                                m.on_frame(start.elapsed(), &i.frame, p);
                            }
                        }
                        Ok(None) => {}
                        Err(e) => return Err(broken(m, e, false)),
                    },
                    _ = &mut cancel, if !cancelled => {
                        cancelled = true;
                        m.abort();
                    }
                }
            }
            Step::Finished(o) => break o,
        }
    };
    flush(m, &mut on_event);
    Ok(outcome)
}
