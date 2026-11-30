//! Playing a macro over the link.

use std::time::Duration;

use hidcast_capture::HidKey;
use hidcast_link::{Layout, LinkHandle};
use hidcast_proto::hid::KeyboardState;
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

    fn set(&mut self, link: &LinkHandle, k: HidKey, down: bool) {
        match k {
            HidKey::Keyboard(u) => {
                if down { self.kb.press(u) } else { self.kb.release(u) };
                link.set_keyboard(self.kb.report());
            }
            HidKey::Consumer(u) => {
                self.consumer = if down { u } else if self.consumer == u { 0 } else { self.consumer };
                link.set_consumer(self.consumer);
            }
            HidKey::System(u) => {
                self.system = if down { u } else if self.system == u { 0 } else { self.system };
                link.set_system(self.system);
            }
        }
    }
}

/// Play `m` on the target.
///
/// - The macro is [`validate`]d against `layout` first; nothing is sent if
///   that fails.
/// - `chord` steps use [`LinkHandle::send_chord`] (or, while `press` keys are
///   held, the same press-in-order/hold/release on top of them); `type` steps
///   use [`LinkHandle::type_text`] with `layout`, so per-key pacing is the
///   link's [`LinkConfig::key_delay`](hidcast_link::LinkConfig::key_delay).
///   Every report is acknowledged by the receiver (`Sync`) before the next.
/// - `key_delay` is an extra pause after each non-`delay` step (zero for none).
/// - **Cancellation**: cancel `cancel` (e.g. on the hotkey prefix or a UI
///   button). The current step is abandoned at once (delays and typing too),
///   `ReleaseAll` is sent, and `run` returns [`MacroError::Cancelled`].
/// - On any error `ReleaseAll` is sent too, so no key is left held; keys
///   still held by `press` at the end are released.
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
    if !link.is_active() {
        return Err(hidcast_link::LinkError::NotActive.into());
    }
    let total = m.steps.len();
    let mut held = Held::default();
    progress(0, total);
    for (i, step) in m.steps.iter().enumerate() {
        let r = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(MacroError::Cancelled),
            r = exec(link, step, layout, &mut held) => r,
        };
        if let Err(e) = r {
            return abort(link, e).await;
        }
        progress(i + 1, total);
        if !key_delay.is_zero() && i + 1 < total && !matches!(step, Step::Delay(_)) {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return abort(link, MacroError::Cancelled).await,
                _ = tokio::time::sleep(key_delay) => {}
            }
        }
    }
    if held.any() {
        link.release_all();
        link.sync().await?;
    }
    Ok(())
}

async fn abort(link: &LinkHandle, e: MacroError) -> Result<()> {
    log::info!("macro aborted ({e}); releasing all keys");
    link.release_all();
    // Best effort: make sure it went out (fails fast if the link is down,
    // and then the receiver's failsafe releases everything anyway).
    let _ = link.sync().await;
    Err(e)
}

async fn exec(link: &LinkHandle, step: &Step, layout: Layout, held: &mut Held) -> Result<()> {
    match step {
        Step::Chord(keys) if !held.any() => link.send_chord(keys).await?,
        Step::Chord(keys) => {
            let before = (held.kb.clone(), held.consumer, held.system);
            for &k in keys {
                held.set(link, k, true);
                link.sync().await?;
            }
            let hold = hidcast_capture::chord_hold_ms(keys, link.config().chord_hold.as_millis() as u64);
            tokio::time::sleep(std::time::Duration::from_millis(hold)).await;
            (held.kb, held.consumer, held.system) = before;
            link.set_keyboard(held.kb.report());
            link.set_consumer(held.consumer);
            link.set_system(held.system);
            link.sync().await?;
        }
        Step::Press(keys) | Step::Release(keys) => {
            let down = matches!(step, Step::Press(_));
            for &k in keys {
                held.set(link, k, down);
                link.sync().await?;
            }
        }
        Step::Type(t) => link.type_text(t, layout).await?,
        Step::Delay(d) => tokio::time::sleep(*d).await,
    }
    Ok(())
}
