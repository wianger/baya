//! Pure reducers that fold events into immutable view models; shared by host,
//! phone and desktop (design §2).

pub mod backlog;
pub mod keys;
pub mod links;
pub mod mouse;
pub mod selection;
mod session;
mod term;

pub use session::{
    LiveOutcome, PendingApproval, RenderedMessage, Session, SessionView, TimelineItem, TurnStatus,
    ViewChanges,
};
pub use term::{Screen, TermOutcome, Terminal};
