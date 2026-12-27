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

#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex, MutexGuard};

use haltd_contracts::{IdentityError, SessionId, SessionStamp};
use probe_api::actor::{Priority, ProbeActor, ProbeHandle};
use probe_api::{ConnectCfg, Probe, ProbeError};
use tokio::sync::{oneshot, Semaphore};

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
    executing: bool,
}

impl Authority {
    fn validate(&self, stamp: SessionStamp) -> Result<()> {
        if self.owner == Owner::Retired {
            return Err(SessionError::Retired);
        }
        self.current.validate(stamp)?;
        if self.owner != Owner::Held {
            return Err(SessionError::NotOwner);
        }
        Ok(())
    }

    fn invalidate(&mut self, next: Owner) -> Result<()> {
        // Fail closed even when invoked by Controller::drop, which cannot return an error.
        self.owner = Owner::Retired;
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
    fn lock(&self) -> MutexGuard<'_, Authority> {
        self.state.lock().expect("session authority lock")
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
            state.executing = true;
        }
        let _execution = Execution(self);
        command.run(probe)
    }
}

struct Execution<'a>(&'a Gate);

impl Drop for Execution<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.executing = false;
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
        let id = SessionId::generate().map_err(SessionError::CreateId)?;
        let actor = ProbeActor::spawn(probe);
        actor
            .handle()
            .call_blocking(Priority::P0, move |p| p.connect(&config))??;
        Ok(Self {
            actor,
            gate: Arc::new(Gate {
                state: Mutex::new(Authority {
                    current: SessionStamp::initial(id),
                    owner: Owner::Vacant,
                    executing: false,
                }),
                slots: Arc::new(Semaphore::new(MAX_PENDING)),
            }),
        })
    }

    pub fn stamp(&self) -> SessionStamp {
        self.gate.lock().current
    }

    fn controller(&self, issued: SessionStamp) -> Controller {
        Controller {
            issued,
            gate: Arc::clone(&self.gate),
            handle: self.actor.handle(),
        }
    }

    /// Grant a vacant slot. Competing clients cannot evict an existing holder.
    pub fn acquire(&self) -> Result<Controller> {
        let mut state = self.gate.lock();
        match state.owner {
            Owner::Retired => return Err(SessionError::Retired),
            Owner::Held => return Err(SessionError::Occupied),
            Owner::Vacant if state.executing => return Err(SessionError::InFlight),
            Owner::Vacant => state.owner = Owner::Held,
        }
        Ok(self.controller(state.current))
    }

    /// Atomically replace a controller. Already queued jobs retain their old stamps.
    pub fn handoff(&self, from: &Controller) -> Result<Controller> {
        let mut state = self.gate.lock();
        state.validate(from.issued)?;
        if !Arc::ptr_eq(&self.gate, &from.gate) {
            return Err(SessionError::NotOwner);
        }
        if state.executing {
            return Err(SessionError::InFlight);
        }
        state.invalidate(Owner::Held)?;
        Ok(self.controller(state.current))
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

/// Non-cloneable control capability. Dropping it revokes queued commands and
/// yields control without disconnecting the probe or interrupting an active call.
#[must_use = "dropping a controller immediately relinquishes its authority"]
pub struct Controller {
    issued: SessionStamp,
    gate: Arc<Gate>,
    handle: ProbeHandle,
}

impl Controller {
    pub fn stamp(&self) -> SessionStamp {
        self.issued
    }

    /// Validate at admission, then revalidate the unchanged request on P0.
    pub fn submit(&self, submitted: SessionStamp, command: Command) -> Result<Pending> {
        let state = self.gate.lock();
        // A displaced client must not regain authority by guessing the new stamp.
        state.validate(self.issued)?;
        self.issued.validate(submitted)?;
        let slot = Arc::clone(&self.gate.slots)
            .try_acquire_owned()
            .map_err(|_| SessionError::QueueFull)?;
        let gate = Arc::clone(&self.gate);
        let reply = self.handle.call(Priority::P0, move |probe| {
            // A client dropping its reply must not free a still-queued slot.
            let _slot = slot;
            gate.execute(submitted, command, probe)
        })?;
        drop(state); // Order admission and enqueue together with respect to handoff.
        Ok(Pending(reply))
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        let mut state = self.gate.lock();
        if state.owner == Owner::Held && state.current == self.issued {
            let _ = state.invalidate(Owner::Vacant);
        }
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
