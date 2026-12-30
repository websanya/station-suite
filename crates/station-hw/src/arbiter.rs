//! Resource arbitration + sensor/encoder helpers for `station-hw`.
//!
//! Everything here is pure logic: no sysfs, no threads, no I/O. The daemon
//! ([`super::hw`]) owns the hardware side, this module decides *who gets the
//! ring / the logo / the clock right now*.
//!
//! License: MIT OR Apache-2.0.

use std::time::{Duration, Instant};

use station_protocol::{ClockRequest, LedRequest, Priority};

/// Hard ceiling for any slot TTL: 7 days. Requests asking for more (or for
/// `u64::MAX`) are clamped, so `now + ttl` can never overflow or panic.
pub const MAX_TTL_SECS: u64 = 7 * 86400;

// ---------------------------------------------------------------------------
// Resource arbiter
// ---------------------------------------------------------------------------

/// A tracked slot: the request that won it, its priority and its expiry.
#[derive(Debug, Clone)]
struct Slot<T> {
    req: T,
    priority: Priority,
    /// `None` for persistent slots (`ttl_secs == 0`).
    expires_at: Option<Instant>,
}

impl<T> Slot<T> {
    fn is_expired(&self, now: Instant) -> bool {
        self.expires_at.is_some_and(|e| e <= now)
    }
}

/// Tracks the three controllable display resources of a station:
///
/// * the LED **ring** (owned by a [`LedRequest`]),
/// * the LED **logo** (owned by a separate [`LedRequest`] — logo effects
///   NEVER preempt the ring, fix #7),
/// * the 4-digit **clock** (owned by a [`ClockRequest`]).
///
/// Preemption rules (all slots):
///
/// * a free slot is always acquirable;
/// * an *expired* slot is always acquirable (any priority may take it over);
/// * a live slot is preempted only by `priority >= current`.
///
/// [`ResourceArbiter`] is *not* thread-safe by itself; the daemon wraps it in
/// a `std::sync::Mutex`.
#[derive(Debug, Default)]
pub struct ResourceArbiter {
    ring: Option<Slot<LedRequest>>,
    logo: Option<Slot<LedRequest>>,
    clock: Option<Slot<ClockRequest>>,
}

impl ResourceArbiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Compute a slot expiry. Fix #1 (CRITICAL): the TTL is clamped to
    /// [`MAX_TTL_SECS`] and the addition uses `checked_add`, so even a
    /// `ttl_secs == u64::MAX` request can never overflow or panic.
    fn expiry(now: Instant, ttl_secs: u64) -> Option<Instant> {
        let ttl = ttl_secs.min(MAX_TTL_SECS);
        if ttl == 0 {
            None // persistent until preempted / explicitly cleared
        } else {
            now.checked_add(Duration::from_secs(ttl))
        }
    }

    /// Try to take the ring slot. Returns `true` when the request was accepted
    /// (and is now the active ring effect), `false` when a live, equal-or-
    /// higher priority effect already owns it.
    pub fn acquire_ring(&mut self, req: LedRequest, now: Instant) -> bool {
        let preempt = match &self.ring {
            None => true,
            Some(slot) => slot.is_expired(now) || req.priority >= slot.priority,
        };
        if !preempt {
            return false;
        }
        self.ring = Some(Slot {
            priority: req.priority,
            expires_at: Self::expiry(now, req.ttl_secs),
            req,
        });
        true
    }

    /// Keep the previous effect and its original deadline on I/O failure.
    pub fn apply_ring(
        &mut self,
        req: LedRequest,
        now: Instant,
        paint: impl FnOnce() -> bool,
    ) -> bool {
        let previous = self.ring.clone();
        if !self.acquire_ring(req, now) {
            return false;
        }
        if paint() {
            return true;
        }
        self.ring = previous;
        false
    }

    /// Try to take the **logo** slot (fix #7). Logo effects live in their own
    /// slot and therefore NEVER preempt (or get preempted by) ring effects.
    /// Same preemption rules as [`Self::acquire_ring`].
    pub fn acquire_logo(&mut self, req: LedRequest, now: Instant) -> bool {
        let preempt = match &self.logo {
            None => true,
            Some(slot) => slot.is_expired(now) || req.priority >= slot.priority,
        };
        if !preempt {
            return false;
        }
        self.logo = Some(Slot {
            priority: req.priority,
            expires_at: Self::expiry(now, req.ttl_secs),
            req,
        });
        true
    }

    /// Try to take the clock slot. Same preemption rules as [`Self::acquire_ring`].
    pub fn acquire_clock(&mut self, req: ClockRequest, now: Instant) -> bool {
        let preempt = match &self.clock {
            None => true,
            Some(slot) => slot.is_expired(now) || req.priority >= slot.priority,
        };
        if !preempt {
            return false;
        }
        self.clock = Some(Slot {
            priority: req.priority,
            expires_at: Self::expiry(now, req.ttl_secs),
            req,
        });
        true
    }

    /// Explicitly release whichever slot (ring, logo or clock) is owned by
    /// `prio`. Returns `true` when something was actually cleared.
    pub fn clear_priority(&mut self, prio: Priority) -> bool {
        let mut cleared = false;
        let ring_gone = self.ring.as_ref().is_some_and(|s| s.priority == prio);
        if ring_gone {
            self.ring = None;
            cleared = true;
        }
        let logo_gone = self.logo.as_ref().is_some_and(|s| s.priority == prio);
        if logo_gone {
            self.logo = None;
            cleared = true;
        }
        let clock_gone = self.clock.as_ref().is_some_and(|s| s.priority == prio);
        if clock_gone {
            self.clock = None;
            cleared = true;
        }
        cleared
    }

    /// Advance TTL bookkeeping. Clears every expired slot (ring, logo, clock)
    /// and returns `true` when at least one slot was cleared — the signal for
    /// the hardware layer to restore the default LED triggers
    /// (`ledfb-ring` / `ledfb-logo`) and blank the clock.
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut cleared = false;
        if self.ring.as_ref().is_some_and(|s| s.is_expired(now)) {
            self.ring = None;
            cleared = true;
        }
        if self.logo.as_ref().is_some_and(|s| s.is_expired(now)) {
            self.logo = None;
            cleared = true;
        }
        if self.clock.as_ref().is_some_and(|s| s.is_expired(now)) {
            self.clock = None;
            cleared = true;
        }
        cleared
    }

    /// The caller holds the lock and has checked the ramp generation.
    /// Drop only the ring, without clearing an alarm on another display.
    pub fn end_sunrise(&mut self) {
        if self
            .active_ring()
            .is_some_and(|r| r.priority == Priority::Alarm)
        {
            self.ring = None;
        }
    }

    pub fn active_ring(&self) -> Option<&LedRequest> {
        self.ring.as_ref().map(|s| &s.req)
    }

    pub fn active_logo(&self) -> Option<&LedRequest> {
        self.logo.as_ref().map(|s| &s.req)
    }

    pub fn active_clock(&self) -> Option<&ClockRequest> {
        self.clock.as_ref().map(|s| &s.req)
    }

    /// Numeric priority of the highest-priority active slot, or `0` when all
    /// slots are free. Used by `/status.json` (`active_priority`).
    #[cfg(test)]
    pub fn active_priority(&self) -> u16 {
        let r = self.ring.as_ref().map(|s| s.priority.as_u16()).unwrap_or(0);
        let l = self.logo.as_ref().map(|s| s.priority.as_u16()).unwrap_or(0);
        let c = self
            .clock
            .as_ref()
            .map(|s| s.priority.as_u16())
            .unwrap_or(0);
        r.max(l).max(c)
    }
}

// ---------------------------------------------------------------------------
// 4-digit seven-segment temperature encoder
// ---------------------------------------------------------------------------

/// Segment layout of one digit, indices `[a, b, c, d, e, f, g]`:
///
/// ```text
///     aaa
///   f   b
///   f   b
///     ggg
///   e   c
///   e   c
///     ddd
/// ```
///
/// Each entry of the result is the on/off state of `[a, b, c, d, e, f, g]`
/// for one of the four digits.
fn digit_segments(c: char) -> [bool; 7] {
    match c {
        '0' => [true, true, true, true, true, true, false],
        '1' => [false, true, true, false, false, false, false],
        '2' => [true, true, false, true, true, false, true],
        '3' => [true, true, true, true, false, false, true],
        '4' => [false, true, true, false, false, true, true],
        '5' => [true, false, true, true, false, true, true],
        '6' => [true, false, true, true, true, true, true],
        '7' => [true, true, true, false, false, false, false],
        '8' => [true, true, true, true, true, true, true],
        '9' => [true, true, true, true, false, true, true],
        'A' | 'a' => [true, true, true, false, true, true, true],
        '-' | '_' => [false, false, false, false, false, false, true],
        // space, degree sign, anything unknown: blank
        _ => [false; 7],
    }
}

/// Encode up to 4 characters (`'0'..='9'`, `'-'`, `' '`) as seven-segment
/// patterns for the 4-digit clock.
///
/// Fix #13 (HIGH): `:` and `°` are **stripped before alignment**, so a time
/// like `12:34` renders as the digits `1234` and a temperature like `21°`
/// renders right-aligned as `  21` instead of wasting a digit on the degree
/// sign. The remaining text is **right-aligned**: shorter input is
/// space-padded on the left, longer input is truncated from the left. Every
/// returned digit is a `[a, b, c, d, e, f, g]` on/off array.
pub fn encode_4digit_temp(text: &str) -> [[bool; 7]; 4] {
    let chars: Vec<char> = text.chars().filter(|c| *c != ':' && *c != '°').collect();
    let start = chars.len().saturating_sub(4);
    let slice = &chars[start..];
    let offset = 4 - slice.len();
    let mut out = [[false; 7]; 4];
    for (pos, &ch) in slice.iter().enumerate() {
        out[offset + pos] = digit_segments(ch);
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use station_protocol::{LedTarget, Rgb};

    fn led(priority: Priority, ttl_secs: u64) -> LedRequest {
        LedRequest {
            target: LedTarget::Ring,
            color: Rgb::new(255, 0, 0),
            priority,
            ttl_secs,
            pulse: false,
        }
    }

    fn logo_led(priority: Priority, ttl_secs: u64) -> LedRequest {
        LedRequest {
            target: LedTarget::Logo,
            color: Rgb::new(0, 0, 255),
            priority,
            ttl_secs,
            pulse: false,
        }
    }

    fn clock(prio: Priority, ttl_secs: u64) -> ClockRequest {
        ClockRequest {
            text: "12:34".into(),
            show_degree: false,
            priority: prio,
            ttl_secs,
        }
    }

    #[test]
    fn arbiter_free_slots_always_acquirable() {
        let mut a = ResourceArbiter::new();
        let now = Instant::now();
        assert!(a.active_ring().is_none());
        assert!(a.active_logo().is_none());
        assert!(a.active_clock().is_none());
        assert!(a.acquire_ring(led(Priority::Pager, 0), now));
        assert!(a.active_ring().is_some());
        assert!(a.acquire_logo(logo_led(Priority::Pager, 0), now));
        assert!(a.active_logo().is_some());
        assert!(a.acquire_clock(clock(Priority::Clock, 0), now));
        assert!(a.active_clock().is_some());
    }

    #[test]
    fn arbiter_preemption_rules() {
        let mut a = ResourceArbiter::new();
        let now = Instant::now();
        assert!(a.acquire_ring(led(Priority::Alarm, 0), now));
        // live slot: lower priority is blocked
        assert!(!a.acquire_ring(led(Priority::Pager, 0), now));
        // equal priority preempts
        assert!(a.acquire_ring(led(Priority::Alarm, 0), now));
        // higher priority preempts
        assert!(a.acquire_ring(led(Priority::Emergency, 0), now));
        assert_eq!(a.active_priority(), Priority::Emergency.as_u16());
    }

    #[test]
    fn failed_write_preserves_previous_deadline_and_preemption() {
        let mut a = ResourceArbiter::new();
        let now = Instant::now();
        assert!(!a.apply_ring(led(Priority::Nightlight, 10), now, || false));
        assert!(a.active_ring().is_none());
        assert!(a.apply_ring(led(Priority::Nightlight, 2), now, || true));
        assert!(!a.apply_ring(led(Priority::Clock, 10), now, || panic!("preempted")));
        assert!(!a.apply_ring(led(Priority::Alarm, 10), now, || false));
        assert_eq!(a.active_ring().unwrap().priority, Priority::Nightlight);
        assert!(a.tick(now + Duration::from_secs(2)));
        assert!(a.active_ring().is_none());
    }

    #[test]
    fn logo_slot_never_preempts_ring() {
        // Fix #7: a high-priority logo effect must not touch the ring slot.
        let mut a = ResourceArbiter::new();
        let now = Instant::now();
        assert!(a.acquire_ring(led(Priority::Alarm, 0), now));
        assert!(a.acquire_logo(logo_led(Priority::Emergency, 0), now));
        // ring still owned by the Alarm effect
        assert_eq!(
            a.active_ring().map(|r| r.priority.as_u16()),
            Some(Priority::Alarm.as_u16())
        );
        // and a lower-priority ring request is still blocked by the live slot
        assert!(!a.acquire_ring(led(Priority::Pager, 0), now));
    }

    #[test]
    fn arbiter_expired_slot_takeover() {
        let mut a = ResourceArbiter::new();
        let now = Instant::now();
        assert!(a.acquire_ring(led(Priority::Emergency, 1), now));
        // after the TTL elapsed, even the lowest priority may take the slot
        assert!(a.acquire_ring(led(Priority::Clock, 0), now + Duration::from_secs(2)));
    }

    #[test]
    fn arbiter_ttl_clamped_and_never_overflows() {
        // Fix #1: u64::MAX TTL is clamped to MAX_TTL_SECS; no overflow/panic.
        let mut a = ResourceArbiter::new();
        let now = Instant::now();
        assert!(a.acquire_ring(led(Priority::Alarm, u64::MAX), now));
        assert!(a.acquire_clock(clock(Priority::Alarm, u64::MAX), now));
        assert!(a.acquire_logo(logo_led(Priority::Alarm, u64::MAX), now));
        // still live well past the clamp boundary minus a second
        let just_inside = now
            .checked_add(Duration::from_secs(MAX_TTL_SECS - 1))
            .expect("instant add");
        assert!(!a.tick(just_inside));
        // and expired right after the clamp boundary
        let just_past = now
            .checked_add(Duration::from_secs(MAX_TTL_SECS + 1))
            .expect("instant add");
        assert!(a.tick(just_past));
        assert!(a.active_ring().is_none());
        assert!(a.active_logo().is_none());
        assert!(a.active_clock().is_none());
    }

    #[test]
    fn arbiter_ttl_expiry_and_tick() {
        let mut a = ResourceArbiter::new();
        let now = Instant::now();
        assert!(a.acquire_clock(clock(Priority::Reminder, 10), now));
        // still live: lower priority is blocked
        assert!(!a.acquire_clock(clock(Priority::Clock, 0), now + Duration::from_secs(5)));
        // nothing to clear before expiry
        assert!(!a.tick(now + Duration::from_secs(9)));
        // expiry tick clears it
        assert!(a.tick(now + Duration::from_secs(11)));
        assert!(a.active_clock().is_none());
        // slot is free again
        assert!(a.acquire_clock(clock(Priority::Clock, 0), now + Duration::from_secs(12)));
    }

    #[test]
    fn arbiter_clear_priority() {
        let mut a = ResourceArbiter::new();
        let now = Instant::now();
        assert!(a.acquire_ring(led(Priority::Alarm, 0), now));
        assert!(a.acquire_logo(logo_led(Priority::Alarm, 0), now));
        assert!(a.clear_priority(Priority::Alarm));
        assert!(!a.clear_priority(Priority::Alarm));
        assert!(a.active_ring().is_none());
        assert!(a.active_logo().is_none());
        assert_eq!(a.active_priority(), 0);
    }

    #[test]
    fn arbiter_active_priority_reports_max() {
        let mut a = ResourceArbiter::new();
        let now = Instant::now();
        a.acquire_ring(led(Priority::Weather, 0), now);
        a.acquire_logo(logo_led(Priority::Clock, 0), now);
        a.acquire_clock(clock(Priority::Reminder, 0), now);
        assert_eq!(a.active_priority(), Priority::Reminder.as_u16());
    }

    #[test]
    fn encode_4digit_temp_right_aligned() {
        let blank = [false; 7];
        // "1" is right-aligned into the last position
        assert_eq!(
            encode_4digit_temp("1"),
            [
                blank,
                blank,
                blank,
                [false, true, true, false, false, false, false]
            ]
        );
    }

    #[test]
    fn encode_4digit_temp_strips_colon_and_degree() {
        // Fix #13: "12:34" -> "1234", fully positional
        assert_eq!(encode_4digit_temp("12:34"), encode_4digit_temp("1234"));
        // "21°" -> "21", right-aligned as "  21"
        let blank = [false; 7];
        let deg = encode_4digit_temp("21°");
        assert_eq!(deg[0], blank);
        assert_eq!(deg[1], blank);
        assert_eq!(deg[2], encode_4digit_temp("2")[3]);
        assert_eq!(deg[3], encode_4digit_temp("1")[3]);
        // a lone degree sign blanks everything
        assert_eq!(encode_4digit_temp("°"), [[false; 7]; 4]);
    }

    #[test]
    fn encode_4digit_temp_digit_patterns() {
        assert_eq!(
            encode_4digit_temp("0")[3],
            [true, true, true, true, true, true, false]
        );
        assert_eq!(
            encode_4digit_temp("1")[3],
            [false, true, true, false, false, false, false]
        );
        assert_eq!(
            encode_4digit_temp("2")[3],
            [true, true, false, true, true, false, true]
        );
        assert_eq!(
            encode_4digit_temp("3")[3],
            [true, true, true, true, false, false, true]
        );
        assert_eq!(
            encode_4digit_temp("4")[3],
            [false, true, true, false, false, true, true]
        );
        assert_eq!(
            encode_4digit_temp("5")[3],
            [true, false, true, true, false, true, true]
        );
        assert_eq!(
            encode_4digit_temp("6")[3],
            [true, false, true, true, true, true, true]
        );
        assert_eq!(
            encode_4digit_temp("7")[3],
            [true, true, true, false, false, false, false]
        );
        assert_eq!(encode_4digit_temp("8")[3], [true; 7]);
        assert_eq!(
            encode_4digit_temp("9")[3],
            [true, true, true, true, false, true, true]
        );
    }

    #[test]
    fn encode_4digit_temp_symbols() {
        // minus sign: segment g only
        assert_eq!(
            encode_4digit_temp("-")[3],
            [false, false, false, false, false, false, true]
        );
        // space and empty text: fully blank
        assert_eq!(encode_4digit_temp(" ")[3], [false; 7]);
        assert_eq!(encode_4digit_temp(""), [[false; 7]; 4]);
    }

    #[test]
    fn encode_4digit_temp_truncates_from_the_left() {
        let five = encode_4digit_temp("12345");
        let four = encode_4digit_temp("2345");
        assert_eq!(five, four);
        // full 4-digit text maps positionally
        let segs = encode_4digit_temp("1234");
        assert_eq!(segs[0], [false, true, true, false, false, false, false]); // 1
        assert_eq!(segs[1], [true, true, false, true, true, false, true]); // 2
        assert_eq!(segs[2], [true, true, true, true, false, false, true]); // 3
        assert_eq!(segs[3], [false, true, true, false, false, true, true]); // 4
    }
}
