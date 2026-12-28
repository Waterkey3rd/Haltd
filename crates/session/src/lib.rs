//! Single-owner run control for one open probe.
//!
//! The application keeps the [`SessionKernel`]; an adapter receives only a
//! [`Controller`]. A [`SessionStamp`] identifies the request context, but
//! possession of the stamp alone never grants control. The actor thread is the
//! only place where commands can touch the backend.
//!
//! Use [`SessionKernel::shutdown`] for an orderly disconnect. Dropping the
//! kernel invalidates capabilities and stops the worker, but does not issue
//! a driver disconnect command.
//!
//! For an engine which already owns an actor use [`compat::CompatHost`]
//! **instead of** opening another [`SessionKernel`].

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex, MutexGuard};

use haltd_contracts::{IdentityError, SessionId, SessionStamp};
use probe_api::actor::{Priority, ProbeActor, ProbeHandle};
use probe_api::{ConnectCfg, Probe, ProbeError};
use tokio::sync::{oneshot, Semaphore};

pub mod broker;
pub mod compat;
pub mod tool_spec;

#[cfg(test)]
mod tests;

/// Bound queued plus running commands across all controller generations.
pub const MAX_PENDING: usize = 32;

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("cannot mint a session ID: {0}")]
    CreateId(#[source] std::io::Error),
    #[error(transparent)]
    Identity(#[from] IdentityError),
    #[error("another controller owns this session")]
    Occupied,
    #[error("not the current controller")]
    NotOwner,
    #[error("a probe operation is already executing")]
    InFlight,
    #[error("session retired")]
    Retired,
    #[error("control queue is full")]
    QueueFull,
    #[error("operation is no longer current")]
    StaleOperation,
    #[error("probe state uncertain; recovery required: {0}")]
    RecoveryRequired(Arc<str>),
    #[error("engine error: {0}")]
    Engine(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error(transparent)]
    Probe(#[from] ProbeError),
}

pub type Result<T> = std::result::Result<T, SessionError>;

/// No arbitrary closures, register writes or raw handles cross this boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Halt,
    Resume,
    StepInstruction,
    IsHalted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Done,
    Halted(bool),
}

impl Command {
    fn run(self, probe: &mut dyn Probe) -> Result<Reply> {
        match self {
            Self::Halt => probe.halt()?,
            Self::Resume => probe.resume()?,
            Self::StepInstruction => probe.step_instr()?,
            Self::IsHalted => return Ok(Reply::Halted(probe.is_halted()?)),
        }
        Ok(Reply::Done)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Owner {
    Vacant,
    Held,
    Retired,
}

struct Authority {
    current: SessionStamp,
    owner: Owner,
    phase: Phase,
    sequence: u64,
}

enum Phase {
    Idle,
    SingleCall,
    Starting,
    Queued(compat::OperationId),
    Stepping(compat::Operation),
    RecoveryRequired(Arc<str>),
}

impl Authority {
    fn live(&self) -> Result<()> {
        if let Phase::RecoveryRequired(reason) = &self.phase {
            return Err(SessionError::RecoveryRequired(Arc::clone(reason)));
        }
        if self.owner == Owner::Retired {
            return Err(SessionError::Retired);
        }
        Ok(())
    }

    fn validate(&self, stamp: SessionStamp) -> Result<()> {
        self.live()?;
        self.current.validate(stamp)?;
        if self.owner != Owner::Held {
            return Err(SessionError::NotOwner);
        }
        Ok(())
    }

    fn invalidate(&mut self, next: Owner) -> Result<()> {
        // Fail closed even when invoked by Controller::drop, which cannot return an error.
        self.owner = Owner::Retired;
        match &self.phase {
            Phase::Queued(_) => self.phase = Phase::Idle,
            Phase::Stepping(op) => op.cancel(),
            _ => {}
        }
        self.current.generation.advance()?;
        self.owner = next;
        Ok(())
    }
}

struct Gate {
    state: Mutex<Authority>,
    slots: Arc<Semaphore>,
}

impl Gate {
    fn new(phase: Phase) -> Result<Arc<Self>> {
        let id = SessionId::generate().map_err(SessionError::CreateId)?;
        Ok(Arc::new(Self {
            state: Mutex::new(Authority {
                current: SessionStamp::initial(id),
                owner: Owner::Vacant,
                phase,
                sequence: 0,
            }),
            slots: Arc::new(Semaphore::new(MAX_PENDING)),
        }))
    }

    fn lock(&self) -> MutexGuard<'_, Authority> {
        self.state.lock().expect("session authority lock")
    }

    fn acquire(self: &Arc<Self>) -> Result<Lease> {
        let mut state = self.lock();
        state.live()?;
        if state.owner == Owner::Held {
            return Err(SessionError::Occupied);
        }
        if !matches!(state.phase, Phase::Idle) {
            return Err(SessionError::InFlight);
        }
        state.owner = Owner::Held;
        Ok(Lease {
            issued: state.current,
            gate: Arc::clone(self),
        })
    }

    fn handoff(self: &Arc<Self>, from: &Lease) -> Result<Lease> {
        let mut state = self.lock();
        from.check(self, &state)?;
        if !matches!(state.phase, Phase::Idle | Phase::Queued(_)) {
            return Err(SessionError::InFlight);
        }
        state.invalidate(Owner::Held)?;
        Ok(Lease {
            issued: state.current,
            gate: Arc::clone(self),
        })
    }

    fn execute(
        &self,
        submitted: SessionStamp,
        command: Command,
        probe: &mut dyn Probe,
    ) -> Result<Reply> {
        {
            let mut state = self.lock();
            state.validate(submitted)?;
            // This is the execution fence. A handoff either precedes the check
            // or sees InFlight. Do not hold the authority lock across probe I/O.
            state.phase = Phase::SingleCall;
        }
        let _execution = Execution(self);
        command.run(probe)
    }
}

struct Execution<'a>(&'a Gate);

impl Drop for Execution<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.phase = Phase::Idle;
        if std::thread::panicking() {
            state.owner = Owner::Retired;
        }
    }
}

/// Trusted session owner. Handing off control does not reopen or reset the probe.
pub struct SessionKernel {
    actor: ProbeActor,
    gate: Arc<Gate>,
}

impl SessionKernel {
    /// Connect on the probe thread. Call from a synchronous host thread.
    pub fn connect(probe: Box<dyn Probe>, config: ConnectCfg) -> Result<Self> {
        let gate = Gate::new(Phase::Idle)?;
        let actor = ProbeActor::spawn(probe);
        actor
            .handle()
            .call_blocking(Priority::P0, move |p| p.connect(&config))??;
        Ok(Self { actor, gate })
    }

    pub fn stamp(&self) -> SessionStamp {
        self.gate.lock().current
    }

    fn controller(&self, lease: Lease) -> Controller {
        Controller {
            lease,
            handle: self.actor.handle(),
        }
    }

    /// Grant a vacant slot. Competing clients cannot evict an existing holder.
    pub fn acquire(&self) -> Result<Controller> {
        Ok(self.controller(self.gate.acquire()?))
    }

    /// Atomically replace a controller. Already queued jobs retain their old stamps.
    pub fn handoff(&self, from: &Controller) -> Result<Controller> {
        Ok(self.controller(self.gate.handoff(&from.lease)?))
    }

    /// Retire queued work, then disconnect behind any in-flight operation.
    /// Call from a synchronous host thread.
    pub fn shutdown(self) -> Result<()> {
        self.gate.lock().owner = Owner::Retired;
        self.actor
            .handle()
            .call_blocking(Priority::P0, |p| p.disconnect())??;
        Ok(())
    }
}

impl Drop for SessionKernel {
    fn drop(&mut self) {
        self.gate.lock().owner = Owner::Retired;
    }
}

/// Single-owner capability independent of the engine, probe and queue.
#[must_use = "dropping a lease immediately relinquishes its authority"]
pub struct Lease {
    issued: SessionStamp,
    gate: Arc<Gate>,
}

impl Lease {
    pub fn stamp(&self) -> SessionStamp {
        self.issued
    }

    fn check(&self, gate: &Arc<Gate>, state: &Authority) -> Result<()> {
        if !Arc::ptr_eq(gate, &self.gate) {
            return Err(SessionError::NotOwner);
        }
        state.validate(self.issued)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.gate.lock();
        if state.owner == Owner::Held && state.current == self.issued {
            let _ = state.invalidate(Owner::Vacant);
        }
    }
}

/// Non-cloneable control capability. Dropping it revokes queued commands and
/// yields control without disconnecting the probe or interrupting an active call.
#[must_use = "dropping a controller immediately relinquishes its authority"]
pub struct Controller {
    lease: Lease,
    handle: ProbeHandle,
}

impl Controller {
    pub fn stamp(&self) -> SessionStamp {
        self.lease.stamp()
    }

    /// Validate at admission, then revalidate the unchanged request on P0.
    pub fn submit(&self, submitted: SessionStamp, command: Command) -> Result<Pending> {
        let state = self.lease.gate.lock();
        // A displaced client must not regain authority by guessing the new stamp.
        state.validate(self.lease.issued)?;
        self.lease.issued.validate(submitted)?;
        let slot = Arc::clone(&self.lease.gate.slots)
            .try_acquire_owned()
            .map_err(|_| SessionError::QueueFull)?;
        let gate = Arc::clone(&self.lease.gate);
        let reply = self.handle.call(Priority::P0, move |probe| {
            // A client dropping its reply must not free a still-queued slot.
            let _slot = slot;
            gate.execute(submitted, command, probe)
        })?;
        drop(state); // Order admission and enqueue together with respect to handoff.
        Ok(Pending(reply))
    }
}

/// Dropping this receiver does not cancel the command or free a queue slot.
#[must_use = "retain the pending reply to observe the actual command outcome"]
#[derive(Debug)]
pub struct Pending(oneshot::Receiver<Result<Reply>>);

impl Pending {
    pub async fn resolve(self) -> Result<Reply> {
        self.0.await.map_err(|_| ProbeError::ActorStopped)?
    }

    /// Synchronous counterpart of [`Self::resolve`]. Never call in an async context.
    pub fn wait(self) -> Result<Reply> {
        self.0
            .blocking_recv()
            .map_err(|_| ProbeError::ActorStopped)?
    }
}
