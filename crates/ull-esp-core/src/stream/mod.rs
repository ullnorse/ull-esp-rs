//! Real-time media streaming controllers: bounded in-flight frame windows
//! ([`SendWindow`]), AIMD live JPEG quantization control ([`AdaptiveQuality`]),
//! and frame-delivery stall diagnostics ([`GapWatch`]).

pub mod adaptive;
pub mod gap;
pub mod window;

pub use adaptive::{AdaptiveQuality, Quality};
pub use gap::{Gap, GapWatch, Moment};
pub use window::SendWindow;
