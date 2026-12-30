//! The native clock is also used for timers. A saved frame is not proof of
//! ownership. Compare immediately before changing the display and check the
//! result against the frame we intended to draw, never an arbitrary readback.
use super::{
    clock_led_names, encode_4digit_temp, lock_clock_io, snapshot_clock, sync_led_paths,
    ClockSnapshot, DeviceProfile,
};
use std::time::{SystemTime, UNIX_EPOCH};

fn complete(s: &ClockSnapshot) -> bool {
    s.leds.len() == 31
        && s.max_brightness > 0
        && s.leds.iter().all(|(_, v)| v.parse::<u8>().is_ok())
}

fn clock_matches(s: &ClockSnapshot, minute: Option<u64>) -> bool {
    if !complete(s) || s.leds[30].1 != "0" || s.leds[28].1 == "0" || s.leds[28].1 != s.leds[29].1 {
        return false;
    }
    let Some(m) = minute else { return true };
    let text = format!("{:02}{:02}", m / 60, m % 60);
    encode_4digit_temp(&text)
        .iter()
        .flatten()
        .zip(&s.leds)
        .all(|(&on, (_, v))| on == (v != "0"))
}

fn local_minute() -> Result<Option<u64>, ()> {
    let value = std::env::var_os("STATION_CLOCK_UTC_OFFSET_MINUTES");
    let offset = match value.as_deref() {
        Some(raw) => raw.to_str().ok_or(())?,
        None => match option_env!("STATION_CLOCK_UTC_OFFSET_MINUTES") {
            Some(raw) => raw,
            None => return Ok(None),
        },
    };
    let offset = offset.parse::<i32>().map_err(|_| ())?;
    if !(-720..=840).contains(&offset) {
        return Err(());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ())?;
    Ok(Some((now.as_secs() / 60 + (1440 + offset) as u64) % 1440))
}

pub fn idle(s: &ClockSnapshot) -> bool {
    local_minute().is_ok_and(|minute| idle_at(s, minute))
}

// A missing local minute fails closed instead of trusting the saved frame.
fn idle_at(s: &ClockSnapshot, minute: Option<u64>) -> bool {
    minute.is_some_and(|m| clock_matches(s, Some(m)))
}

fn desired(from: &ClockSnapshot, text: Option<&str>, degree: bool) -> Option<ClockSnapshot> {
    if !complete(from) {
        return None;
    }
    let mut next = from.clone();
    let on = from.max_brightness.to_string();
    if let Some(text) = text {
        for ((_, v), lit) in next
            .leds
            .iter_mut()
            .zip(encode_4digit_temp(text).into_iter().flatten())
        {
            *v = if lit { on.clone() } else { "0".into() };
        }
        next.leds[28].1 = "0".into();
        next.leds[29].1 = "0".into();
    }
    next.leds[30].1 = if degree { on } else { "0".into() };
    Some(next)
}

fn guarded(
    expected: &ClockSnapshot,
    next: &ClockSnapshot,
    mut read: impl FnMut() -> Option<ClockSnapshot>,
    write: impl FnOnce() -> bool,
) -> bool {
    complete(expected)
        && complete(next)
        && read().as_ref() == Some(expected)
        && write()
        && read().as_ref() == Some(next)
}

fn swap(p: &DeviceProfile, expected: &ClockSnapshot, next: &ClockSnapshot) -> bool {
    let names = clock_led_names(p);
    let _guard = lock_clock_io();
    let (a, b) = sync_led_paths(p);
    let paths = [a, b].map(|n| format!("/sys/class/leds/{n}/brightness"));
    let latch =
        |path: &str, val: &str| std::fs::read_to_string(path).is_ok_and(|s| s.trim() == val);
    let held = || !names.has_sync_latch || paths.iter().all(|path| latch(path, "1"));
    if names.has_sync_latch {
        // The native renderer uses these same chips. Never take over an open batch.
        for (i, path) in paths.iter().enumerate() {
            if !latch(path, "0") || std::fs::write(path, "1").is_err() {
                for prior in &paths[..i] {
                    let _ = std::fs::write(prior, "0");
                }
                return false;
            }
        }
    }
    let ok = guarded(
        expected,
        next,
        || snapshot_clock(p),
        || {
            for ((name, old), (target, val)) in expected.leds.iter().zip(&next.leds) {
                if target != name {
                    return false;
                }
                if old == val {
                    continue;
                }
                let path = format!("/sys/class/leds/{name}/brightness");
                if !held() || !latch(&path, old) || std::fs::write(&path, val).is_err() {
                    return false;
                }
            }
            held()
        },
    );
    let mut released = true;
    if names.has_sync_latch {
        for path in &paths {
            released &= latch(path, "1") && std::fs::write(path, "0").is_ok();
        }
    }
    ok && released
}

pub fn draw(
    p: &DeviceProfile,
    expected: &ClockSnapshot,
    text: Option<&str>,
    degree: bool,
) -> Option<ClockSnapshot> {
    let next = desired(expected, text, degree)?;
    swap(p, expected, &next).then_some(next)
}

fn updated_clock(saved: &ClockSnapshot, minute: Option<u64>) -> Option<ClockSnapshot> {
    if !clock_matches(saved, None) {
        return None;
    }
    if clock_matches(saved, minute) {
        return Some(saved.clone());
    }
    let m = minute?;
    let text = format!("{:02}{:02}", m / 60, m % 60);
    let mut current = desired(saved, Some(&text), false)?;
    current.leds[28..30].clone_from_slice(&saved.leds[28..30]);
    Some(current)
}

pub fn restore(p: &DeviceProfile, expected: &ClockSnapshot, saved: &ClockSnapshot) {
    if let Ok(minute) = local_minute() {
        if let Some(current) = updated_clock(saved, minute) {
            swap(p, expected, &current);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    fn frame(text: &str) -> ClockSnapshot {
        let blank = ClockSnapshot {
            leds: (0..31).map(|i| (i.to_string(), "0".into())).collect(),
            max_brightness: 120,
        };
        let mut snap = desired(&blank, Some(text), false).unwrap();
        snap.leds[28].1 = "120".into();
        snap.leds[29].1 = "120".into();
        snap
    }
    #[test]
    fn native_timer_always_wins_at_transitions() {
        let clock = frame("1234");
        let temp = desired(&clock, Some("18"), true).unwrap();
        let feels = desired(&temp, Some("15"), true).unwrap();
        let blink = desired(&feels, None, false).unwrap();
        let aqi = desired(&blink, Some("A8"), false).unwrap();
        for (expected, next) in [
            (&clock, &temp),
            (&temp, &feels),
            (&feels, &blink),
            (&blink, &aqi),
            (&aqi, &clock),
        ] {
            for actual in [Some(frame("0015")), Some(frame("0007")), None] {
                assert!(!guarded(
                    expected,
                    next,
                    || actual.clone(),
                    || panic!("overwrote a timer")
                ));
            }
            let live = RefCell::new(expected.clone());
            assert!(guarded(
                expected,
                next,
                || Some(live.borrow().clone()),
                || {
                    live.replace(next.clone());
                    true
                }
            ));
            let mut reads = [Some(expected.clone()), Some(frame("0042"))].into_iter();
            assert!(!guarded(expected, next, || reads.next().unwrap(), || true));
        }
    }
    #[test]
    fn idle_needs_a_known_local_minute() {
        assert!(!idle_at(&frame("1234"), None));
        assert!(idle_at(&frame("1234"), Some(12 * 60 + 34)));
    }

    #[test]
    fn long_countdown_cancel_and_second_timer() {
        let now = Some(12 * 60 + 34);
        for sec in (0..55).rev() {
            assert!(!clock_matches(&frame(&format!("00{sec:02}")), now));
        }
        assert!(clock_matches(&frame("1234"), now));
        assert!(!clock_matches(&frame("0015"), now));
        assert!(clock_matches(&frame("1235"), Some(12 * 60 + 35)));
        assert_eq!(updated_clock(&frame("2359"), Some(0)), Some(frame("0000")));
        let mut incomplete = frame("1234");
        incomplete.leds.pop();
        assert!(!clock_matches(&incomplete, now));
        assert!(!clock_matches(&frame("1234"), Some(12 * 60 + 35)));
    }
}
