//! Shared domain types for live sessions and offline runs.
//!
//! A session identifies a hardware owner, not a DAP connection. A run identifies
//! captured evidence and can outlive its session. Neither ID grants authority.
//! Wire representations and recording layouts belong in their respective adapters.
//!
//! ```compile_fail
//! use haltd_contracts::{RunId, SessionId};
//! fn open_recording(_: RunId) {}
//! open_recording(SessionId::new(1).unwrap());
//! ```

#![forbid(unsafe_code)]

mod clock;
mod identity;

pub use clock::{Clock, ClockError, ManualClock, SystemClock};
pub use identity::{Generation, IdentityError, RunId, SessionId, SessionStamp, StopId};

mod stream;
pub use stream::{read_byte_chunks_since, ByteChunk, TimeQuality};
