//! Saves the desk asks for off its loop (a selection, a closed screen):
//! each followed until the desk heard how it went, and waited for when
//! the desk closes.

/// Saves under way, off the loop: each numbered, and done with once it
/// ended and the desk heard how it went. Closing waits for the rest and
/// says each failure the desk never heard.
#[derive(Debug, Default)]
pub struct Saves {
    running: tokio::task::JoinSet<(u64, Result<String, String>)>,
    next: u64,
    /// Heard by the desk, not yet seen to end here.
    heard: std::collections::BTreeSet<u64>,
    /// Ended, not yet heard: how each went.
    ended: std::collections::BTreeMap<u64, Result<String, String>>,
}

impl Saves {
    pub fn spawn(&mut self, save: impl FnOnce(u64) -> Result<String, String> + Send + 'static) {
        let number = self.next;
        self.next += 1;
        self.running.spawn_blocking(move || (number, save(number)));
        self.reap();
    }

    /// The desk said how `save` went.
    pub fn heard(&mut self, save: u64) {
        if self.ended.remove(&save).is_none() {
            self.heard.insert(save);
        }
        self.reap();
    }

    fn reap(&mut self) {
        while let Some(joined) = self.running.try_join_next() {
            self.joined(joined);
        }
    }

    fn joined(&mut self, joined: Result<(u64, Result<String, String>), tokio::task::JoinError>) {
        match joined {
            Ok((save, saved)) => {
                if !self.heard.remove(&save) {
                    self.ended.insert(save, saved);
                }
            }
            Err(e) => {
                let next = self.next;
                self.next += 1;
                self.ended
                    .insert(next, Err(format!("a save failed before it ended: {e}")));
            }
        }
    }

    /// Waits until `until` for the saves under way; what failed unheard,
    /// and what was not done, is said.
    pub async fn close(&mut self, until: tokio::time::Instant) -> Vec<String> {
        let mut failed = Vec::new();
        loop {
            match tokio::time::timeout_at(until, self.running.join_next()).await {
                Ok(Some(joined)) => self.joined(joined),
                Ok(None) => break,
                Err(_) => {
                    failed.push(format!(
                        "{} file(s) asked to be saved were not saved as the desk closed",
                        self.running.len()
                    ));
                    break;
                }
            }
        }
        failed.extend(
            std::mem::take(&mut self.ended)
                .into_values()
                .filter_map(Result::err)
                .map(|why| format!("a file was not saved: {why}")),
        );
        failed
    }
}
