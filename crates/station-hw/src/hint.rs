use crate::{hw, lk, AppState, LedRequest, LedTarget, Paint, Priority, Rgb};
use std::io;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt};
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::time::{Instant, SystemTime, UNIX_EPOCH};
const DIR: &str = "/run/station-hints";
const COLOR: Rgb = Rgb::new(1, 6, 5);

pub(super) struct Hint {
    sock: UnixDatagram,
    pending: bool,
}
pub(super) fn bind() -> io::Result<Hint> {
    let dir = Path::new(DIR);
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    let meta = dir.symlink_metadata()?;
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o077 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let path = dir.join("unread.sock");
    if let Ok(meta) = path.symlink_metadata() {
        if !meta.file_type().is_socket() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        std::fs::remove_file(&path)?;
    }
    let sock = UnixDatagram::bind(path)?;
    sock.set_nonblocking(true)?;
    Ok(Hint {
        sock,
        pending: false,
    })
}
fn take(sock: &UnixDatagram) -> Option<bool> {
    let mut got = None;
    let mut buf = [0u8; 16];
    for _ in 0..32 {
        match sock.recv(&mut buf) {
            Ok(n) => match &buf[..n] {
                b"unread" => got = Some(true),
                b"clear" => got = Some(false),
                _ => (),
            },
            Err(_) => break,
        }
    }
    got
}
fn parse_offset(value: &str) -> Option<i32> {
    value.parse().ok().filter(|v| (-720..=840).contains(v))
}
fn utc_offset_minutes() -> Option<i32> {
    match std::env::var_os("STATION_CLOCK_UTC_OFFSET_MINUTES") {
        Some(value) => value.to_str().and_then(parse_offset),
        None => option_env!("STATION_CLOCK_UTC_OFFSET_MINUTES").and_then(parse_offset),
    }
}
fn daytime_with_offset(seconds: u64, offset: Option<i32>) -> bool {
    offset.is_some_and(|offset| {
        (480..1320).contains(&(((seconds / 60) % 1440) as i32 + offset).rem_euclid(1440))
    })
}
fn daytime(seconds: u64) -> bool {
    daytime_with_offset(seconds, utc_offset_minutes())
}
pub(super) fn poll(hint: &mut Hint, state: &AppState) {
    if let Some(new) = take(&hint.sock) {
        hint.pending = new;
    }
    if !hint.pending {
        return;
    }
    let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return;
    };
    if !daytime(now.as_secs()) || hw::is_audio_playing() {
        return;
    }
    let mut arb = lk(&state.arbiter);
    if arb.active_ring().is_some()
        || arb.active_clock().is_some()
        || arb.active_logo().is_some()
        || hw::ring::nightlight_state(&state.profile, COLOR) != "off"
    {
        return;
    }
    let req = LedRequest {
        target: LedTarget::Ring,
        color: COLOR,
        priority: Priority::Clock,
        ttl_secs: 2,
        pulse: false,
    };
    if arb.apply_ring(req, Instant::now(), || {
        lk(&state.ring).paint(&state.profile, COLOR, true) == Paint::Applied
    }) {
        hint.pending = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notification_contains_no_text_and_is_consumed_once() {
        let (tx, rx) = UnixDatagram::pair().unwrap();
        rx.set_nonblocking(true).unwrap();
        tx.send(b"unread extra").unwrap();
        assert_eq!(take(&rx), None);
        tx.send(b"unread").unwrap();
        tx.send(b"unread").unwrap();
        assert_eq!(take(&rx), Some(true));
        tx.send(b"unread").unwrap();
        tx.send(b"clear").unwrap();
        assert_eq!(take(&rx), Some(false));
        assert_eq!(take(&rx), None);
    }
    #[test]
    fn quiet_hours() {
        // (offset, UTC second of 08:00 local, UTC second of 22:00 local)
        for (offset, open, close) in [
            (300, 3 * 3600, 17 * 3600),
            (180, 5 * 3600, 19 * 3600),
            (0, 8 * 3600, 22 * 3600),
        ] {
            assert!(!daytime_with_offset(open - 1, Some(offset)));
            assert!(daytime_with_offset(open, Some(offset)));
            assert!(daytime_with_offset(close - 1, Some(offset)));
            assert!(!daytime_with_offset(close, Some(offset)));
        }
        assert!(!daytime_with_offset(12 * 3600, None));
        assert_eq!(parse_offset("-720"), Some(-720));
        assert_eq!(parse_offset("840"), Some(840));
        assert_eq!(parse_offset("-721"), None);
        assert_eq!(parse_offset("841"), None);
        assert_eq!(parse_offset("UTC+5"), None);
    }
}
