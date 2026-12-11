//! Pure reducers that fold events into immutable view models; shared by host,
//! phone and desktop (design §2).

pub mod keys;
mod session;
mod term;

pub use session::{
    LiveOutcome, PendingApproval, RenderedMessage, Session, SessionView, TimelineItem, TurnStatus,
    ViewChanges,
};
pub use term::{Screen, TermOutcome, Terminal};
