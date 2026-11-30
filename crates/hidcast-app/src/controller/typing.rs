//! "Type text": turn a text (the clipboard, a file, a snippet) into paced
//! keystrokes on the target. Pure planning (line endings, unsupported
//! characters, size limits, chunks, time estimates) plus the runner.
//!
//! The text is typed in chunks of at most [`CHUNK`] characters; each
//! keystroke is acknowledged by the receiver (the link's Sync), so the pace
//! is the receiver's, and a Stop takes effect within one keystroke.

use std::time::Duration;

use hidcast_link::{Layout, LinkHandle};
use tokio_util::sync::CancellationToken;

use super::JobError;

/// Above this many characters, warn with the estimated time.
pub const WARN_CHARS: usize = 20_000;
/// Above this many characters, refuse.
pub const MAX_CHARS: usize = 200_000;
/// Longest "Wait after each line".
pub const MAX_LINE_WAIT_MS: u32 = 10_000;
/// Characters per link call.
pub const CHUNK: usize = 64;
/// A typical Sync round trip over Bluetooth, for estimates.
const SYNC_RTT: Duration = Duration::from_millis(15);

/// Typing speed: the pause after each key press and release.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Speed {
    #[default]
    Normal,
    /// For old HMIs that drop keys.
    Slow,
    Fast,
}

impl Speed {
    pub const ALL: [Speed; 3] = [Speed::Normal, Speed::Slow, Speed::Fast];
    pub fn key_delay(self) -> Duration {
        Duration::from_millis(match self {
            Speed::Normal => 10,
            Speed::Slow => 30,
            Speed::Fast => 4,
        })
    }
    pub fn label(self) -> &'static str {
        match self {
            Speed::Normal => "Normal",
            Speed::Slow => "Slow",
            Speed::Fast => "Fast",
        }
    }
    /// Stored name.
    pub fn id(self) -> &'static str {
        match self {
            Speed::Normal => "normal",
            Speed::Slow => "slow",
            Speed::Fast => "fast",
        }
    }
    pub fn from_id(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.id() == s)
    }
}

/// Per-receiver typing options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TypeOptions {
    pub speed: Speed,
    /// Leave out empty (or whitespace-only) lines. Otherwise every line
    /// ends with Enter.
    pub skip_blank_lines: bool,
    /// Pause after each line (consoles that need time per command).
    pub line_wait_ms: u32,
}

/// One piece of the work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Chunk {
    Text(String),
    Wait(Duration),
}

/// How the text's size compares with the limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Ok,
    /// More than [`WARN_CHARS`]: show the time first.
    Long,
    /// More than [`MAX_CHARS`]: refused.
    TooLong,
}

/// What the preview shows before sending.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextCheck {
    /// Keystrokes to type (after line handling, unsupported ones included).
    pub chars: usize,
    pub lines: usize,
    /// Char positions in the original text the layout can't type.
    pub unsupported: Vec<usize>,
    /// Those characters, each once, in order of appearance.
    pub unsupported_chars: Vec<char>,
    pub size: Size,
    pub estimate: Duration,
}

/// Line endings normalised to `\n` ("\r\n" and a lone "\r" are one Enter),
/// blank lines dropped when asked.
pub fn normalise(text: &str, opts: &TypeOptions) -> String {
    let t = text.replace("\r\n", "\n").replace('\r', "\n");
    if !opts.skip_blank_lines {
        return t;
    }
    let mut out = String::with_capacity(t.len());
    for line in t.split_inclusive('\n') {
        if !line.trim().is_empty() {
            out.push_str(line);
        }
    }
    out
}

fn line_count(t: &str) -> usize {
    t.split_inclusive('\n').count()
}

/// Estimated typing time: each character is a press and a release, each
/// acknowledged and followed by the speed's pause; plus the line waits.
pub fn estimate(chars: usize, lines: usize, opts: &TypeOptions) -> Duration {
    let per_char = (opts.speed.key_delay() + SYNC_RTT) * 2;
    per_char * chars as u32 + Duration::from_millis(opts.line_wait_ms as u64) * lines as u32
}

/// Check `text` for the preview.
pub fn check(text: &str, layout: Layout, opts: &TypeOptions) -> TextCheck {
    let mut unsupported = Vec::new();
    let mut unsupported_chars = Vec::new();
    for (i, c) in text.chars().enumerate() {
        if c != '\r' && layout.stroke(c).is_none() {
            unsupported.push(i);
            if !unsupported_chars.contains(&c) {
                unsupported_chars.push(c);
            }
        }
    }
    let n = normalise(text, opts);
    let chars = n.chars().count();
    let lines = line_count(&n);
    let size = if text.chars().count() > MAX_CHARS {
        Size::TooLong
    } else if chars > WARN_CHARS {
        Size::Long
    } else {
        Size::Ok
    };
    TextCheck { chars, lines, unsupported, unsupported_chars, size, estimate: estimate(chars, lines, opts) }
}

/// The work for `text`: chunks of at most [`CHUNK`] characters, never
/// crossing a line end, with the line wait after each line. Unsupported
/// characters are left out when `skip_unsupported`, else refused.
pub fn plan(text: &str, layout: Layout, opts: &TypeOptions, skip_unsupported: bool) -> Result<Vec<Chunk>, String> {
    let total = text.chars().count();
    if total > MAX_CHARS {
        return Err(format!(
            "This text has {} characters. HIDCast types at most {} at a time; split it into smaller parts.",
            group(total),
            group(MAX_CHARS)
        ));
    }
    if opts.line_wait_ms > MAX_LINE_WAIT_MS {
        return Err(format!("The wait after each line can be at most {} ms.", MAX_LINE_WAIT_MS));
    }
    let n = normalise(text, opts);
    let bad: Vec<char> = n.chars().filter(|&c| layout.stroke(c).is_none()).collect();
    if !bad.is_empty() && !skip_unsupported {
        let mut uniq: Vec<char> = Vec::new();
        for c in bad {
            if !uniq.contains(&c) {
                uniq.push(c);
            }
        }
        return Err(format!("The {} layout can't type {}. Nothing was sent.", layout.name(), char_list(&uniq)));
    }
    let wait = (opts.line_wait_ms > 0).then(|| Chunk::Wait(Duration::from_millis(opts.line_wait_ms as u64)));
    let mut out = Vec::new();
    for line in n.split_inclusive('\n') {
        let mut cur = String::new();
        let mut len = 0;
        for c in line.chars().filter(|&c| layout.stroke(c).is_some()) {
            cur.push(c);
            len += 1;
            if len == CHUNK {
                out.push(Chunk::Text(std::mem::take(&mut cur)));
                len = 0;
            }
        }
        if !cur.is_empty() {
            out.push(Chunk::Text(cur));
        }
        if line.ends_with('\n')
            && let Some(w) = &wait
        {
            out.push(w.clone());
        }
    }
    Ok(out)
}

/// Characters in a plan.
pub fn plan_chars(p: &[Chunk]) -> usize {
    p.iter().map(|c| if let Chunk::Text(t) = c { t.chars().count() } else { 0 }).sum()
}

/// "'é', '€' and '∑'" (control characters by code).
pub fn char_list(cs: &[char]) -> String {
    let show = |c: &char| if c.is_control() { format!("U+{:04X}", *c as u32) } else { format!("“{c}”") };
    let v: Vec<String> = cs.iter().take(8).map(show).collect();
    let more = cs.len().saturating_sub(8);
    let mut s = match v.len() {
        0 => String::new(),
        1 => v[0].clone(),
        n => format!("{} and {}", v[..n - 1].join(", "), v[n - 1]),
    };
    if more > 0 {
        s.push_str(&format!(" and {more} more"));
    }
    s
}

/// "12,345".
pub fn group(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "about 3 min", "about 40 s", "under a second".
pub fn duration_text(d: Duration) -> String {
    let s = d.as_secs_f64();
    if s < 1.0 {
        "under a second".into()
    } else if s < 90.0 {
        format!("about {} s", s.round() as u64)
    } else if s < 90.0 * 60.0 {
        format!("about {} min", (s / 60.0).round() as u64)
    } else {
        let h = s / 3600.0;
        format!("about {:.1} h", h)
    }
}

/// Time left: from the rate so far once there is enough to go on, else
/// from the estimate.
pub fn time_left(done: usize, total: usize, elapsed: Duration, opts: &TypeOptions) -> Duration {
    let left = total.saturating_sub(done);
    if done >= 20 && !elapsed.is_zero() {
        elapsed.mul_f64(left as f64 / done as f64)
    } else {
        estimate(left, 0, opts)
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

    const O: TypeOptions = TypeOptions { speed: Speed::Normal, skip_blank_lines: false, line_wait_ms: 0 };

    fn texts(p: &[Chunk]) -> Vec<String> {
        p.iter()
            .map(|c| match c {
                Chunk::Text(t) => t.clone(),
                Chunk::Wait(d) => format!("<{}ms>", d.as_millis()),
            })
            .collect()
    }

    #[test]
    fn line_endings() {
        assert_eq!(normalise("a\r\nb\rc\n", &O), "a\nb\nc\n");
        let skip = TypeOptions { skip_blank_lines: true, ..O };
        assert_eq!(normalise("a\n\n  \nb\n\n", &skip), "a\nb\n");
        assert_eq!(normalise("\n\nx", &skip), "x");
        assert_eq!(normalise("a\n\nb", &O), "a\n\nb");
        let c = check("ls\r\n\r\ncd /\n", Layout::EnUs, &O);
        assert_eq!((c.chars, c.lines), (9, 3));
        let c = check("ls\r\n\r\ncd /\n", Layout::EnUs, &skip);
        assert_eq!((c.chars, c.lines), (8, 2));
        assert_eq!(check("", Layout::EnUs, &O).lines, 0);
        assert_eq!(check("one line", Layout::EnUs, &O).lines, 1);
    }

    #[test]
    fn chunks_and_line_waits() {
        let long = "x".repeat(CHUNK * 2 + 5);
        let p = plan(&format!("{long}\nab\n"), Layout::EnUs, &O, false).unwrap();
        assert_eq!(texts(&p), ["x".repeat(CHUNK), "x".repeat(CHUNK), "xxxxx\n".into(), "ab\n".into()]);
        assert_eq!(plan_chars(&p), CHUNK * 2 + 5 + 4);
        let w = TypeOptions { line_wait_ms: 250, ..O };
        let p = plan("dir\r\ncd ..\nexit", Layout::EnUs, &w, false).unwrap();
        assert_eq!(texts(&p), ["dir\n", "<250ms>", "cd ..\n", "<250ms>", "exit"]);
        assert!(p.iter().all(|c| !matches!(c, Chunk::Text(t) if t.chars().count() > CHUNK)));
        assert!(plan("x", Layout::EnUs, &TypeOptions { line_wait_ms: MAX_LINE_WAIT_MS + 1, ..O }, false).is_err());
        assert!(plan("", Layout::EnUs, &O, false).unwrap().is_empty());
    }

    #[test]
    fn unsupported_skip_or_cancel() {
        let t = "café £5 ∑";
        let c = check(t, Layout::EnUs, &O);
        assert_eq!(c.unsupported, vec![3, 5, 8]);
        assert_eq!(c.unsupported_chars, vec!['é', '£', '∑']);
        let e = plan(t, Layout::EnUs, &O, false).unwrap_err();
        assert!(e.contains("“é”, “£” and “∑”") && e.contains("en-US") && e.contains("Nothing was sent"), "{e}");
        assert_eq!(texts(&plan(t, Layout::EnUs, &O, true).unwrap()), ["caf 5 "]);
        // en-GB has £.
        assert_eq!(check(t, Layout::EnGb, &O).unsupported_chars, vec!['é', '∑']);
        assert!(check("tab\there\r\n", Layout::EnUs, &O).unsupported.is_empty());
    }

    #[test]
    fn size_limits_and_estimates() {
        assert_eq!(check(&"a".repeat(WARN_CHARS), Layout::EnUs, &O).size, Size::Ok);
        let c = check(&"a".repeat(WARN_CHARS + 1), Layout::EnUs, &O);
        assert_eq!(c.size, Size::Long);
        assert!(c.estimate > Duration::from_secs(60), "{:?}", c.estimate);
        let huge = "a".repeat(MAX_CHARS + 1);
        assert_eq!(check(&huge, Layout::EnUs, &O).size, Size::TooLong);
        let e = plan(&huge, Layout::EnUs, &O, true).unwrap_err();
        assert!(e.contains("200,001") && e.contains("200,000"), "{e}");
        assert!(plan(&"a".repeat(MAX_CHARS), Layout::EnUs, &O, false).is_ok());
        let slow = TypeOptions { speed: Speed::Slow, ..O };
        let fast = TypeOptions { speed: Speed::Fast, ..O };
        assert!(estimate(100, 1, &slow) > estimate(100, 1, &O) && estimate(100, 1, &O) > estimate(100, 1, &fast));
        assert_eq!(estimate(10, 4, &TypeOptions { line_wait_ms: 500, ..O }) - estimate(10, 4, &O), Duration::from_secs(2));
        assert_eq!(group(1234567), "1,234,567");
        assert_eq!(group(999), "999");
        assert_eq!(duration_text(Duration::from_secs(150)), "about 3 min");
        assert_eq!(duration_text(Duration::from_millis(300)), "under a second");
        assert_eq!(duration_text(Duration::from_secs(40)), "about 40 s");
        assert_eq!(time_left(50, 100, Duration::from_secs(10), &O), Duration::from_secs(10));
        assert_eq!(time_left(0, 10, Duration::ZERO, &O), estimate(10, 0, &O));
        for s in Speed::ALL {
            assert_eq!(Speed::from_id(s.id()), Some(s));
        }
    }
}
