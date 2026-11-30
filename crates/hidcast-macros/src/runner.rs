//! Playing a macro over the link.

use std::time::Duration;

use hidcast_capture::HidKey;
use hidcast_link::{Layout, LinkHandle, LinkJob};
use hidcast_proto::hid::{KeyboardReport, KeyboardState};
use tokio_util::sync::CancellationToken;

use crate::{Macro, MacroError, Result, Step, validate};

/// Keys held by `press` steps.
#[derive(Default)]
struct Held {
    kb: KeyboardState,
    consumer: u16,
    system: u8,
}

impl Held {
    fn any(&self) -> bool {
        self.kb.any_pressed() || self.consumer != 0 || self.system != 0
    }

    fn set(&mut self, job: &LinkJob<'_>, k: HidKey, down: bool) {
        match k {
            HidKey::Keyboard(u) => {
                if down { self.kb.press(u) } else { self.kb.release(u) };
                job.set_keyboard(self.kb.report());
            }
            HidKey::Consumer(u) => {
                self.consumer = if down { u } else if self.consumer == u { 0 } else { self.consumer };
                job.set_consumer(self.consumer);
            }
            HidKey::System(u) => {
                self.system = if down { u } else if self.system == u { 0 } else { self.system };
                job.set_system(self.system);
            }
        }
    }
}

/// Play `m` on the target.
///
/// - The macro is [`validate`]d against `layout` first; nothing is sent if
///   that fails.
/// - The whole macro is one job on the link ([`LinkHandle::begin_job`]): it
///   waits for a chord or text that is being sent, and from its first step
///   to its last the keyboard, consumer and system reports are the macro's
///   alone. Keys the user holds are released on the target when it starts,
///   and keys pressed meanwhile don't mix into any step, pauses between
///   steps included; what is still held when the macro ends, fails or is
///   cancelled is pressed again then.
/// - `chord` steps press their keys in order on top of the keys held by
///   `press`, hold them for the link's
///   [`LinkConfig::chord_hold`](hidcast_link::LinkConfig::chord_hold) and
///   release them again. `type` steps type with `layout`, paced by the
///   link's [`LinkConfig::key_delay`](hidcast_link::LinkConfig::key_delay).
///   Every report is acknowledged by the receiver (`Sync`) before the next.
/// - A `type` step sends each character alone on the keyboard report, which
///   is why [`validate`] refuses one while keys are held by `press`.
/// - `key_delay` is an extra pause after each non-`delay` step (zero for none).
/// - **Cancellation**: cancel `cancel` (e.g. on the hotkey prefix or a UI
///   button). The current step is abandoned at once (delays and typing too),
///   `ReleaseAll` is sent, and `run` returns [`MacroError::Cancelled`]. A
///   macro cancelled while it waits for another job has sent nothing, and
///   sends no `ReleaseAll` either.
/// - On any error `ReleaseAll` is sent too, so no key is left held, and so
///   it is when keys are still held by `press` at the end. Dropping the
///   future part-way has the same effect.
/// - `progress(done, total)` is called with `(0, n)` first and after each
///   completed step.
pub async fn run(
    link: &LinkHandle,
    m: &Macro,
    layout: Layout,
    key_delay: Duration,
    cancel: &CancellationToken,
    mut progress: impl FnMut(usize, usize),
) -> Result<()> {
    validate(m, layout)?;
    let job = tokio::select! {
        biased;
        // First, so that a macro which gets its turn always goes through
        // the same motions, whenever the cancellation arrived.
        j = link.begin_job() => j?,
        _ = cancel.cancelled() => return Err(MacroError::Cancelled),
    };
    // The job inherits whatever the user holds, and live input can't take it
    // back while the macro runs: a key let go of during a `delay` would stay
    // down on the target (and repeat) until the macro's next report for it.
    job.set_keyboard(KeyboardReport::EMPTY);
    job.set_consumer(0);
    job.set_system(0);
    let total = m.steps.len();
    let mut held = Held::default();
    progress(0, total);
    for (i, step) in m.steps.iter().enumerate() {
        let r = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(MacroError::Cancelled),
            r = exec(&job, link, step, layout, &mut held) => r,
        };
        if let Err(e) = r {
            return abort(link, job, e).await;
        }
        progress(i + 1, total);
        if !key_delay.is_zero() && i + 1 < total && !matches!(step, Step::Delay(_)) {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return abort(link, job, MacroError::Cancelled).await,
                _ = tokio::time::sleep(key_delay) => {}
            }
        }
    }
    if held.any() {
        // Not finished in the link's sense: keys are down. Ending the job
        // like this makes the target release everything.
        drop(job);
        link.sync().await?;
    } else {
        job.finish();
    }
    Ok(())
}

async fn abort(link: &LinkHandle, job: LinkJob<'_>, e: MacroError) -> Result<()> {
    log::info!("macro aborted ({e}); releasing all keys");
    // The unfinished job makes the link send `ReleaseAll` and then what the
    // user holds. (`LinkHandle::release_all` here would release the same
    // keys but also forget the user's, which would then stay up on the
    // target while physically down.)
    drop(job);
    // Best effort: make sure it went out (fails fast if the link is down,
    // and then the receiver's failsafe releases everything anyway).
    let _ = link.sync().await;
    Err(e)
}

async fn exec(job: &LinkJob<'_>, link: &LinkHandle, step: &Step, layout: Layout, held: &mut Held) -> Result<()> {
    match step {
        Step::Chord(keys) => {
            let before = (held.kb.clone(), held.consumer, held.system);
            for &k in keys {
                held.set(job, k, true);
                job.sync().await?;
            }
            let hold = hidcast_capture::chord_hold_ms(keys, link.config().chord_hold.as_millis() as u64);
            tokio::time::sleep(std::time::Duration::from_millis(hold)).await;
            (held.kb, held.consumer, held.system) = before;
            job.set_keyboard(held.kb.report());
            job.set_consumer(held.consumer);
            job.set_system(held.system);
            job.sync().await?;
        }
        Step::Press(keys) | Step::Release(keys) => {
            let down = matches!(step, Step::Press(_));
            for &k in keys {
                held.set(job, k, down);
                job.sync().await?;
            }
        }
        Step::Type(t) => job.type_text(t, layout).await?,
        Step::Delay(d) => tokio::time::sleep(*d).await,
    }
    Ok(())
}
