//! Pure reducers that fold events into immutable view models; shared by host,
//! phone and desktop (design §2).

mod session;
mod term;

pub use session::{
    LiveOutcome, PendingApproval, RenderedMessage, Session, SessionView, TimelineItem, TurnStatus,
};
pub use term::{Screen, TermOutcome, Terminal};
