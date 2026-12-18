//! Hardware-free TCP networking state machines: tail-loss probing
//! ([`Recovery`]) and ascending-slot multi-listener coordination
//! ([`AcceptSlots`]).

pub mod listen;
pub mod recovery;

pub use listen::AcceptSlots;
pub use recovery::Recovery;
