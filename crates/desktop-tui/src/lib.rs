//! The host's terminal desktop (design §10), level with collied and
//! independent of it: sessions and approvals come straight from the
//! session logs and the workers.
//!
//! - [`feed`]: reads the host and follows its workers.
//! - [`collied`]: asks collied for the lifecycle of sessions.
//! - [`model`]: the desktop's state; keys and the feed change it, and it
//!   says what should happen outside as effects.
//! - [`view`]: draws the model.
//! - [`kept`]: what the desk keeps between runs.

pub mod changes;
pub mod collied;
pub mod commands;
pub mod companions;
pub mod copying;
pub mod crash;
pub mod diff;
pub mod editor;
pub mod feed;
pub mod finding;
pub mod highlight;
pub mod input;
pub mod journal;
pub mod kept;
pub mod keys;
pub mod layout;
pub mod lifecycle;
pub mod markdown;
pub mod model;
pub mod opener;
pub mod outer;
pub mod panes;
pub mod pointer;
pub mod reading;
pub mod saves;
pub mod shells;
pub mod sidebar;
pub mod staged;
pub mod terminal;
pub mod text;
pub mod troubles;
pub mod view;
pub mod vt;
pub mod wrap;
