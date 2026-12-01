//! "Type text" on the desktop: the planning is shared with the phone
//! ([`hidcast_core::typing`]); this adds the progress the window shows and
//! the runner over the link.

use std::time::Duration;

use hidcast_link::{Layout, LinkHandle};
use tokio_util::sync::CancellationToken;

pub use hidcast_core::typing::*;

use super::JobError;

/// Typing in progress (the "Type text" section's progress bar).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypingProgress {
    pub done: usize,
    pub total: usize,
    pub started: std::time::Instant,
    pub options: TypeOptions,
}

impl TypingProgress {
    pub fn fraction(&self) -> f32 {
        if self.total == 0 { 0. } else { self.done as f32 / self.total as f32 }
    }
    pub fn time_left(&self) -> Duration {
        time_left(self.done, self.total, self.started.elapsed(), &self.options)
    }
}

/// Type `plan` on the target, reporting characters done after each chunk.
/// Stops at once when `cancel` fires: the keystroke in flight is dropped.
///
/// A chunk that is cancelled or fails part-way can leave its last key down.
/// The link deals with that itself when the chunk's future ends: it tells
/// the target to release everything and then holds again what the user
/// holds (see [`LinkHandle::type_text`]). So nothing is released from here;
/// [`LinkHandle::release_all`] would also drop the user's own held keys.
pub async fn run(
    link: &LinkHandle,
    plan: &[Chunk],
    layout: Layout,
    key_delay: Duration,
    cancel: &CancellationToken,
    mut progress: impl FnMut(usize) + Send,
) -> Result<(), JobError> {
    let mut done = 0;
    for c in plan {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(JobError::Cancelled),
            r = async {
                match c {
                    Chunk::Text(t) => link.type_text_paced(t, layout, key_delay).await,
                    Chunk::Wait(d) => {
                        tokio::time::sleep(*d).await;
                        Ok(())
                    }
                }
            } => r?,
        }
        if let Chunk::Text(t) = c {
            done += t.chars().count();
            progress(done);
        }
    }
    Ok(())
}
