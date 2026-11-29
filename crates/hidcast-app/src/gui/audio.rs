//! Audio cues (PLAN.md §5c): rising tone on capture, falling on release, a
//! distinct warning on auto-release. Generated sine tones played through
//! rodio on a dedicated thread, so the UI never waits on the audio device.

use std::num::NonZero;
use std::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    Capture,
    Release,
    Warning,
}

const RATE: u32 = 44_100;

/// Samples for one cue (mono, `RATE` Hz).
pub fn samples(cue: Cue) -> Vec<f32> {
    // (frequency Hz, ms) segments; 0 Hz = silence.
    let segs: &[(f32, u32)] = match cue {
        Cue::Capture => &[(660.0, 70), (880.0, 70), (1175.0, 110)],
        Cue::Release => &[(1175.0, 70), (880.0, 70), (587.0, 110)],
        Cue::Warning => &[(440.0, 110), (0.0, 50), (440.0, 110), (0.0, 50), (440.0, 160)],
    };
    let mut out = Vec::new();
    let mut phase = 0f32;
    for &(f, ms) in segs {
        let n = (RATE * ms / 1000) as usize;
        let fade = (RATE / 200) as usize; // 5 ms ramps: no clicks
        for i in 0..n {
            let env = (i.min(n - 1 - i) as f32 / fade as f32).min(1.0);
            let v = if f > 0.0 {
                phase += f / RATE as f32 * std::f32::consts::TAU;
                let s = phase.sin();
                // Warning: add a harmonic so it sounds harsher.
                if cue == Cue::Warning { 0.7 * s + 0.3 * (3.0 * phase).sin() } else { s }
            } else {
                0.0
            };
            out.push(0.22 * env * v);
        }
    }
    out
}

pub struct Audio {
    tx: mpsc::Sender<Cue>,
}

impl Audio {
    /// Start the audio thread. The output device opens on the first cue; if
    /// there is none, cues are silently dropped.
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<Cue>();
        let _ = std::thread::Builder::new().name("hidcast-audio".into()).spawn(move || {
            let mut sink: Option<rodio::MixerDeviceSink> = None;
            let mut failed = false;
            while let Ok(cue) = rx.recv() {
                if sink.is_none() && !failed {
                    match rodio::DeviceSinkBuilder::open_default_sink() {
                        Ok(mut s) => {
                            s.log_on_drop(false);
                            sink = Some(s);
                        }
                        Err(e) => {
                            log::warn!("no audio output for cues: {e}");
                            failed = true;
                        }
                    }
                }
                if let Some(s) = &sink {
                    let buf = rodio::buffer::SamplesBuffer::new(NonZero::new(1).unwrap(), NonZero::new(RATE).unwrap(), samples(cue));
                    s.mixer().add(buf);
                }
            }
        });
        Self { tx }
    }

    pub fn play(&self, cue: Cue) {
        let _ = self.tx.send(cue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cues_are_short_and_bounded() {
        for c in [Cue::Capture, Cue::Release, Cue::Warning] {
            let s = samples(c);
            assert!(s.len() > RATE as usize / 10 && s.len() < RATE as usize, "{c:?}");
            assert!(s.iter().all(|v| v.abs() <= 0.25));
        }
        assert_ne!(samples(Cue::Capture), samples(Cue::Release));
    }
}
