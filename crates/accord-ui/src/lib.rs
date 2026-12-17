//! Accord's local web editor for the configuration repository
//! (`<data>/config/`): plans, selector, projects, skills and history.
//!
//! The daemon mounts [`router`] on its loopback server with its own
//! [`ConfigBackend`] (the Git-backed repository) and a [`UiAuth`] built from
//! its user-token verifier. [`MemoryBackend`] is an in-memory stand-in for
//! tests and the `accord-ui-dev` binary.
//!
//! The front end is hand-written HTML, CSS and ES modules under `assets/`,
//! embedded with `include_bytes!`; it needs no build step and no network.

pub mod assets;
mod backend;
pub mod diff;
pub mod fields;
mod folder;
mod local_tools;
mod memory;
mod preview;
pub mod schema;
mod server;
pub mod types;
mod updates;
pub mod validate;

pub use backend::{BackendError, BackendResult, ConfigBackend};
pub use memory::MemoryBackend;
pub use preview::PreviewLimits;
pub use server::{CSP, EditorPort, TokenVerifier, UiAuth, constant_time_eq, router, valid_name};
pub use types::*;
