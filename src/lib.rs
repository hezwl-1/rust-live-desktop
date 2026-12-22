//! Pure Rust collector + localhost transport. No Node runtime is required by the desktop app.

pub mod avatars;
pub mod collector;
pub mod events;
pub mod gifts;
pub mod hub;
pub mod parse;
pub mod protocol;

pub use events::*;
