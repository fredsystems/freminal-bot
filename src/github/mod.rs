//! Everything that talks to, or decodes data from, GitHub.

pub mod client;
pub mod device;
pub mod event;
pub mod model;
pub mod signature;

pub use client::{GitHub, GitHubError};
