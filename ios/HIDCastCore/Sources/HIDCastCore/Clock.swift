import Foundation

/// The monotonic millisecond clock every `HidcastDriver` call takes as `nowMs`.
/// Uptime, not wall time: it never jumps when the user changes the clock.
public enum HidcastClock {
    public static func nowMs() -> UInt64 {
        DispatchTime.now().uptimeNanoseconds / 1_000_000
    }
}
