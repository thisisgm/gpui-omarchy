//! Optional motion primitives for GPUI.

pub mod oklab;
pub mod presence;
pub mod spring;
pub mod stagger;
pub mod velocity;

pub use oklab::{Oklab, OklabSpring, lerp_oklab};
pub use presence::{Presence, PresenceState};
pub use spring::{Spring, SpringConfig, SpringState};
pub use stagger::Stagger;
pub use velocity::VelocityTracker;
