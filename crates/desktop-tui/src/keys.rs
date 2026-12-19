//! The keys of the terminal the desk runs in, read on threads of their
//! own until they stop coming.
//!
//! crossterm reads them (its level-triggered source, so a burst is read to
//! its end). A terminal that hangs up is watched for apart: crossterm's
//! source then neither reads nor fails, it polls again at once, so the
//! hang-up is told from the descriptor itself and ends the keys.

use crossterm::event::{self, Event};

/// What the reader says: a key, a paste, a resize…, or why no more come.
pub type Read = Result<Event, String>;

/// Reads until `give` says it wants no more or the keys stop; the last
/// thing given is then the `Err` saying why. A thread that cannot stop
/// (crossterm's, once the terminal is gone) ends with the process.
pub fn start(give: impl Fn(Read) -> bool + Send + Sync + 'static) {
    let give = std::sync::Arc::new(give);
    #[cfg(unix)]
    {
        let give = std::sync::Arc::clone(&give);
        std::thread::spawn(move || {
            if let Some(why) = hung_up() {
                give(Err(why));
            }
        });
    }
    std::thread::spawn(move || {
        loop {
            let read = event::read().map_err(|e| e.to_string());
            let ended = read.is_err();
            if !give(read) || ended {
                return;
            }
        }
    });
}

/// Waits until the terminal on stdin hangs up or fails, and says so;
/// `None` if it cannot be watched.
#[cfg(unix)]
fn hung_up() -> Option<String> {
    use rustix::event::{PollFd, PollFlags, poll};
    let stdin = rustix::stdio::stdin();
    loop {
        // No events asked: only a hang-up or an error wakes it.
        let mut fds = [PollFd::new(&stdin, PollFlags::empty())];
        match poll(&mut fds, None) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => return None,
        }
        let revents = fds[0].revents();
        if revents.contains(PollFlags::HUP) {
            return Some("the terminal hung up".to_owned());
        }
        if revents.intersects(PollFlags::ERR | PollFlags::NVAL) {
            return Some("the terminal failed".to_owned());
        }
    }
}
