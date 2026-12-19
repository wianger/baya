//! Headless ACP client process: one per agent session (design §6).

mod beyond;
pub mod client_v1;
pub mod client_v2;
pub mod close;
pub mod content;
pub mod core;
pub mod detach;
pub mod fold;
pub mod fs;
pub mod ids;
pub mod import;
pub mod link;
pub mod list;
pub mod mcp;
pub mod mention;
pub mod patch;
pub mod retitle;
pub mod runtime;
pub mod serve;
pub mod steer;
mod streamed;
pub mod system;
pub mod terminal;
pub mod v1;
pub mod v2;
