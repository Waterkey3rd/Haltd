//! One synchronous engine, one probe actor, one outstanding step per owner.
//!
//! The actor admits the transaction but never runs the engine: a step calls
//! back into that same actor synchronously. Only the coordinator owns the
//! engine. Cancellation, handoff and link loss never wait on its mailbox.

mod probe;
#[cfg(test)]
mod tests;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};

use haltd_contracts::SessionStamp;
use probe_api::actor::{Priority, ProbeHandle};
use probe_api::{Probe, ProbeError};
use tokio::sync::{oneshot, OwnedSemaphorePermit};

use super::{Authority, Gate, Lease, Owner, Phase, Result, SessionError};

/// A generation can contain many operations. Never use a stamp alone to
/// cancel or commit the current operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperationId {
    stamp: SessionStamp,
    sequence: u64,
}

impl OperationId {
    pub(crate) fn new(stamp: SessionStamp, sequence: u64) -> Self {
        Self { stamp, sequence }
    }

    pub fn stamp(&self) -> SessionStamp {
        self.stamp
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }
}

pub(super) struct Operation {
    id: OperationId,
    cancel: Arc<AtomicBool>,
}

impl Operation {
    pub(super) fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }
}

impl Authority {
    fn begin(&mut self, id: OperationId, cancel: Arc<AtomicBool>) -> Result<()> {
        self.validate(id.stamp)?;
        if !matches!(self.phase, Phase::Queued(queued) if queued == id) {
            return Err(SessionError::StaleOperation);
        }
        self.phase = Phase::Stepping(Operation { id, cancel });
        Ok(())
    }

    // Keep the first failure: rejected cleanup must not mask e.g. a lost
    // resume ACK, and a late successful completion must not clear the latch.
    fn recovery_required(&mut self, reason: impl Into<Arc<str>>) -> SessionError {
        if let Phase::RecoveryRequired(cause) = &self.phase {
            return SessionError::RecoveryRequired(Arc::clone(cause));
        }
        let _ = self.invalidate(Owner::Retired);
        let cause = reason.into();
        self.phase = Phase::RecoveryRequired(Arc::clone(&cause));
        SessionError::RecoveryRequired(cause)
    }

    fn finish<S>(&mut self, id: OperationId, result: Result<S>) -> Result<S> {
        if let Phase::RecoveryRequired(reason) = &self.phase {
            return Err(SessionError::RecoveryRequired(Arc::clone(reason)));
        }
        if !matches!(&self.phase, Phase::Stepping(op) if op.id == id) {
            return Err(SessionError::StaleOperation);
        }
        // A failed engine call need not mean that the target was unchanged.
        let stop = result.map_err(|error| self.recovery_required(error.to_string()))?;
        self.phase = Phase::Idle;
        self.validate(id.stamp)?;
        Ok(stop)
    }
}

struct Job<K, S> {
    id: OperationId,
    kind: K,
    cancel: Arc<AtomicBool>,
    reply: oneshot::Sender<Result<S>>,
    _slot: OwnedSemaphorePermit,
}

struct StepGuard<'a, S> {
    binding: &'a AtomicU64,
    authority: &'a Gate,
    reply: Option<oneshot::Sender<Result<S>>>,
}

impl<S> Drop for StepGuard<'_, S> {
    fn drop(&mut self) {
        self.binding.store(0, Ordering::Release);
        if std::thread::panicking() {
            let error = self
                .authority
                .lock()
                .recovery_required("coordinator panicked");
            if let Some(reply) = self.reply.take() {
                let _ = reply.send(Err(error));
            }
        }
    }
}

/// The trusted host constructs the engine once. Clients receive only a [`Lease`];
/// they cannot supply an engine callback, enqueue raw jobs or obtain a probe.
pub struct CompatHost<K, S> {
    gate: Arc<Gate>,
    handle: ProbeHandle,
    jobs: Option<mpsc::Sender<Job<K, S>>>,
    coordinator: Option<JoinHandle<Result<()>>>,
}

impl<K: Send + 'static, S: Send + 'static> CompatHost<K, S> {
    /// `start` must return the original engine and **its own** handle.
    /// `step` must run synchronously through cleanup, with no detached jobs.
    /// Only the trusted assembly supplies these functions; keeping the types
    /// generic avoids a production dependency between session and engine.
    pub fn start<E, Err>(
        probe: Box<dyn Probe>,
        start: impl FnOnce(Box<dyn Probe>) -> std::result::Result<(E, ProbeHandle), Err>,
        mut step: impl FnMut(&mut E, K, Arc<AtomicBool>) -> std::result::Result<S, Err> + Send + 'static,
    ) -> Result<Self>
    where
        E: Send + 'static,
        Err: std::error::Error + Send + Sync + 'static,
    {
        let gate = Gate::new(Phase::Starting)?;
        let binding = Arc::new(AtomicU64::new(0));
        let guarded = probe::GuardedProbe::new(probe, Arc::clone(&gate), Arc::clone(&binding));
        let (mut engine, handle) =
            start(Box::new(guarded)).map_err(|error| SessionError::Engine(Box::new(error)))?;
        {
            let mut state = gate.lock();
            state.live()?;
            state.phase = Phase::Idle;
        }
        let (jobs, queue) = mpsc::channel::<Job<K, S>>();
        let authority = Arc::clone(&gate);
        let actor = handle.clone();
        let coordinator = thread::Builder::new()
            .name("session-coordinator".into())
            .spawn(move || {
                for job in queue {
                    binding.store(job.id.sequence, Ordering::Release);
                    let mut guard = StepGuard {
                        binding: &binding,
                        authority: &authority,
                        reply: Some(job.reply),
                    };
                    let result = step(&mut engine, job.kind, job.cancel)
                        .map_err(|error| SessionError::Engine(Box::new(error)));
                    let reply = guard.reply.take();
                    drop(guard);
                    let mut state = authority.lock();
                    let result = state.finish(job.id, result);
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                }
                // The queue closes only after all submitted P0 fences have
                // run. Disconnect on the actor, then drop the owning engine.
                actor.call_blocking(Priority::P0, |p| p.disconnect())??;
                Ok(())
            })
            .map_err(|error| SessionError::Engine(Box::new(error)))?;
        Ok(Self {
            gate,
            handle,
            jobs: Some(jobs),
            coordinator: Some(coordinator),
        })
    }

    pub fn stamp(&self) -> SessionStamp {
        self.gate.lock().current
    }

    pub fn acquire(&self) -> Result<Lease> {
        self.gate.acquire()
    }

    pub fn handoff(&self, from: &Lease) -> Result<Lease> {
        self.gate.handoff(from)
    }

    /// Check the capability and immutable stamp while ordering admission
    /// against handoff. A second write is rejected, not queued for later.
    pub fn submit(&self, owner: &Lease, stamp: SessionStamp, kind: K) -> Result<PendingStep<S>> {
        let mut state = self.gate.lock();
        owner.check(&self.gate, &state)?;
        owner.stamp().validate(stamp)?;
        if !matches!(state.phase, Phase::Idle) {
            return Err(SessionError::InFlight);
        }
        let slot = Arc::clone(&self.gate.slots)
            .try_acquire_owned()
            .map_err(|_| SessionError::QueueFull)?;
        state.sequence = state.sequence.checked_add(1).ok_or_else(|| {
            state.owner = Owner::Retired;
            SessionError::Retired
        })?;
        let id = OperationId {
            stamp,
            sequence: state.sequence,
        };
        let (reply, receive) = oneshot::channel();
        let job = Job {
            id,
            kind,
            reply,
            cancel: Arc::new(AtomicBool::new(false)),
            _slot: slot,
        };
        let jobs = self.jobs.as_ref().ok_or(SessionError::Retired)?.clone();
        let gate = Arc::clone(&self.gate);
        state.phase = Phase::Queued(id);
        // This job runs on the actual P0 queue, not an adapter's input queue.
        // It only grants the operation and wakes the coordinator; no I/O or wait.
        let queued = self.handle.call(Priority::P0, move |_| {
            let mut state = gate.lock();
            if let Err(error) = state.begin(id, Arc::clone(&job.cancel)) {
                let _ = job.reply.send(Err(error));
            } else if let Err(failed) = jobs.send(job) {
                let error = state.recovery_required("coordinator stopped");
                let _ = failed.0.reply.send(Err(error));
            }
        });
        if let Err(error) = queued {
            return Err(state.recovery_required(error.to_string()));
        }
        Ok(PendingStep { id, receive })
    }

    /// Cancel just this transaction, even if the actor is blocked in the driver.
    pub fn cancel(&self, owner: &Lease, id: OperationId) -> Result<()> {
        let mut state = self.gate.lock();
        owner.check(&self.gate, &state)?;
        match &state.phase {
            Phase::Stepping(op) if op.id == id => op.cancel(),
            Phase::Queued(queued) if *queued == id => state.phase = Phase::Idle,
            _ => return Err(SessionError::StaleOperation),
        }
        Ok(())
    }

    /// Invalidate before processing any late result. This prototype does not
    /// reconnect, replay a write or infer that an interrupted write failed.
    pub fn transport_lost(&self) {
        self.gate.lock().recovery_required("transport lost");
    }

    pub fn shutdown(mut self) -> Result<()> {
        self.close()
    }
}

impl<K, S> CompatHost<K, S> {
    fn close(&mut self) -> Result<()> {
        let Some(worker) = self.coordinator.take() else {
            return Ok(());
        };
        {
            let mut state = self.gate.lock();
            if state.owner != Owner::Retired {
                let _ = state.invalidate(Owner::Retired);
            }
        }
        self.jobs.take();
        worker.join().map_err(|_| ProbeError::ActorStopped)?
    }
}

impl<K, S> Drop for CompatHost<K, S> {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// Dropping a reply does not cancel its operation or free its queue slot.
#[must_use]
#[derive(Debug)]
pub struct PendingStep<S> {
    id: OperationId,
    receive: oneshot::Receiver<Result<S>>,
}

impl<S> PendingStep<S> {
    pub fn id(&self) -> OperationId {
        self.id
    }

    /// Synchronous host thread only.
    pub fn wait(self) -> Result<S> {
        self.receive
            .blocking_recv()
            .map_err(|_| ProbeError::ActorStopped)?
    }
}
