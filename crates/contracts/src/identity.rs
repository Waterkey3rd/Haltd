use std::fmt;
use std::io;
use std::num::{NonZeroU128, NonZeroU64};
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IdentityError {
    #[error("invalid {0}")]
    InvalidId(&'static str),
    #[error("command targets {received}, current session is {current}")]
    WrongSession {
        current: SessionId,
        received: SessionId,
    },
    #[error("command generation {received} does not match current generation {current}")]
    GenerationMismatch {
        current: Generation,
        received: Generation,
    },
    #[error("session generation exhausted; retire the session")]
    GenerationExhausted,
    #[error("stop id exhausted; retire the session")]
    StopIdExhausted,
}

// Keep IDs distinct in Rust and in text. A fixed-width string also avoids
// sending a 128-bit integer through a JavaScript number.
macro_rules! identity {
    ($name:ident, $prefix:literal, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(NonZeroU128);

        impl $name {
            /// Restore an existing ID or construct a deterministic test input.
            pub fn new(value: u128) -> Option<Self> {
                NonZeroU128::new(value).map(Self)
            }

            pub fn get(self) -> u128 {
                self.0.get()
            }

            /// Mint once at creation, independently of host time and process lifetime.
            pub fn generate() -> io::Result<Self> {
                let mut bytes = [0; 16];
                getrandom::fill(&mut bytes)?;
                Self::new(u128::from_be_bytes(bytes))
                    .ok_or_else(|| io::Error::other("ID source returned zero"))
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, concat!($prefix, "{:032x}"), self.get())
            }
        }

        impl FromStr for $name {
            type Err = IdentityError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                s.strip_prefix($prefix)
                    .filter(|hex| {
                        hex.len() == 32
                            && hex.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
                    })
                    .and_then(|hex| u128::from_str_radix(hex, 16).ok())
                    .and_then(Self::new)
                    .ok_or(IdentityError::InvalidId(stringify!($name)))
            }
        }
    };
}

identity!(SessionId, "session_", "Identity of one hardware session.");
identity!(
    RunId,
    "run_",
    "Stable identity of one recording, across segments and reopens."
);

/// A command epoch local to one session. Not a sample sequence or a clock epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Generation(NonZeroU64);

impl Generation {
    pub const INITIAL: Self = Self(NonZeroU64::MIN);

    pub fn new(value: u64) -> Option<Self> {
        NonZeroU64::new(value).map(Self)
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }

    /// Invalidate previous commands on handoff, reconnect or firmware change.
    /// On exhaustion leave the value intact; the owner must retire this session.
    pub fn advance(&mut self) -> Result<(), IdentityError> {
        self.0 = self
            .0
            .checked_add(1)
            .ok_or(IdentityError::GenerationExhausted)?;
        Ok(())
    }
}

impl fmt::Display for Generation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Monotonic identity of one target stop within a debug session.
///
/// Stack frames, scopes, and variable handles bind to a `StopId` and become
/// invalid as soon as the target resumes or reaches a newer stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StopId(NonZeroU64);

impl StopId {
    pub const INITIAL: Self = Self(NonZeroU64::MIN);

    pub fn new(value: u64) -> Option<Self> {
        NonZeroU64::new(value).map(Self)
    }

    pub fn get(self) -> u64 {
        self.0.get()
    }

    /// Mint the next stop identity without ever reusing a prior stop's value.
    pub fn advance(&mut self) -> Result<(), IdentityError> {
        self.0 = self
            .0
            .checked_add(1)
            .ok_or(IdentityError::StopIdExhausted)?;
        Ok(())
    }
}

impl fmt::Display for StopId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Snapshot carried by a queued command. Matching is necessary, not authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionStamp {
    pub session_id: SessionId,
    pub generation: Generation,
}

impl SessionStamp {
    pub fn initial(session_id: SessionId) -> Self {
        Self {
            session_id,
            generation: Generation::INITIAL,
        }
    }

    /// The owner checks the same submitted stamp at admission and again immediately
    /// before execution, using its current state each time.
    pub fn validate(self, submitted: Self) -> Result<(), IdentityError> {
        if self.session_id != submitted.session_id {
            return Err(IdentityError::WrongSession {
                current: self.session_id,
                received: submitted.session_id,
            });
        }
        if self.generation != submitted.generation {
            return Err(IdentityError::GenerationMismatch {
                current: self.generation,
                received: submitted.generation,
            });
        }
        Ok(())
    }
}
