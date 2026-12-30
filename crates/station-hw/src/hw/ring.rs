//! The station shares the ring framebuffer with the stock assistant. Never
//! replay a light over a colored animation or clear a frame we don't own.
mod guard;
use super::{fb_bpp, restore_ring_default, write_ring_rgb, TRIGGER_RING};
use station_protocol::{DeviceProfile, Rgb};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy)]
enum Output {
    Framebuffer,
    Channels,
}

#[derive(Default)]
pub(crate) struct Ring {
    owned: Option<(Rgb, Output)>,
    idle_seen: bool,
    guard: Option<guard::Guard>,
    recovering: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Paint {
    Applied,
    Pending,
    Failed,
}

const BLACK: Rgb = Rgb::new(0, 0, 0);
const LEDS: &str = "/sys/class/leds";

/// Calibrated white balance of the plum `led_ring_fb` driver, in millionths:
/// `[min, max]` for red, green and blue.
const PLUM_WHITE_BALANCE: [[u64; 2]; 3] = [
    [1_505_747, 1_505_952],
    [986_842, 987_124],
    [788_732, 789_029],
];

/// RGB brightness the driver reports for `c` at one white balance.
fn plum_rgb(c: Rgb, [wr, wg, wb]: [u64; 3]) -> [u8; 3] {
    const UNIT: u64 = 1_000_000;
    let scaled = [
        u64::from(c.r) * wr,
        u64::from(c.g) * wg,
        u64::from(c.b) * wb,
    ];
    let mx = scaled[0].max(scaled[1]).max(scaled[2]);
    if mx > 255 * UNIT {
        // Overflowing colors are normalized through whole percentages.
        scaled.map(|v| (v * 100 / mx * 255 / 100) as u8)
    } else {
        scaled.map(|v| (v / UNIT) as u8)
    }
}

/// Inclusive per-channel range over the eight corners of the calibrated box.
fn plum_bounds(c: Rgb) -> [[u8; 2]; 3] {
    let mut bounds = [[u8::MAX, 0]; 3];
    for corner in 0..8usize {
        let balance = std::array::from_fn(|i| PLUM_WHITE_BALANCE[i][(corner >> i) & 1]);
        for (range, v) in bounds.iter_mut().zip(plum_rgb(c, balance)) {
            *range = [range[0].min(v), range[1].max(v)];
        }
    }
    bounds
}

struct Midi<'a> {
    profile: &'a DeviceProfile,
    root: &'a Path,
}

pub(crate) fn verified_ring(p: &DeviceProfile) -> bool {
    p.model == "cucumber"
        || (p.model == "plum"
            && p.ring_leds == 3
            && p.ring_led_prefix == "plum:red:ring"
            && p.capabilities.has_ring_fb
            && p.ring_fb.is_some())
}

impl<'a> Midi<'a> {
    fn new(profile: &'a DeviceProfile) -> Self {
        Self {
            profile,
            root: Path::new(LEDS),
        }
    }

    fn framebuffer(&self) -> Option<&str> {
        self.profile
            .ring_fb
            .as_deref()
            .filter(|_| self.profile.capabilities.has_ring_fb)
    }

    fn frame(&self, fb: &str, c: Rgb) -> Vec<u8> {
        // The 24 bpp driver also consumes blue first.
        let n = self.profile.ring_leds as usize;
        if fb_bpp(fb) == 32 {
            [c.b, c.g, c.r, 255].repeat(n)
        } else {
            [c.b, c.g, c.r].repeat(n)
        }
    }

    fn read_frame(&self, fb: &str) -> io::Result<Vec<u8>> {
        let mut bytes = self.frame(fb, BLACK);
        fs::File::open(fb)?.read_exact(&mut bytes)?;
        Ok(bytes)
    }

    fn channels(&self, c: Rgb) -> impl Iterator<Item = (PathBuf, u8)> + '_ {
        let prefix = self
            .profile
            .ring_led_prefix
            .strip_suffix(":red:ring")
            .unwrap_or("cucumber");
        let first = u32::from(self.profile.model == "plum");
        (0..self.profile.ring_leds).flat_map(move |i| {
            let idx = i + first;
            [("red", c.r), ("green", c.g), ("blue", c.b)]
                .into_iter()
                .map(move |(channel, value)| {
                    (
                        self.root.join(format!("{prefix}:{channel}:ring{idx}")),
                        value,
                    )
                })
        })
    }

    fn brightness(dir: &Path) -> io::Result<u8> {
        fs::read_to_string(dir.join("brightness"))?
            .trim()
            .parse()
            .map_err(|_| io::Error::other("invalid LED brightness"))
    }

    fn channel_state(&self, c: Rgb) -> io::Result<(bool, bool)> {
        // Plum keeps the requested BGR frame but reports white-balanced RGB
        // brightness. Require one calibrated triple across the entire ring.
        // Neighbouring colors can share a triple; the frame tells them apart.
        let plum = self.profile.model == "plum" && verified_ring(self.profile);
        let bounds = (plum && c != BLACK).then(|| plum_bounds(c));
        let mut first = [0; 3];
        let mut exact = true;
        let mut uniform = true;
        let mut off = true;
        for (i, (dir, want)) in self.channels(c).enumerate() {
            let v = Self::brightness(&dir)?;
            if i < 3 {
                first[i] = v;
            }
            exact &= v == want;
            uniform &= v == first[i % 3];
            off &= v == 0;
        }
        let corrected = uniform
            && bounds.is_some_and(|b| {
                first
                    .iter()
                    .zip(b)
                    .all(|(v, [lo, hi])| (lo..=hi).contains(v))
            });
        Ok((self.profile.ring_leds != 0 && (exact || corrected), off))
    }

    fn matches(&self, c: Rgb) -> io::Result<bool> {
        Ok(self.channel_state(c)?.0)
    }

    // Intent, framebuffer and physical channel readback can all differ.
    // Read every channel, including the last pixel, before publishing a state.
    fn observed(&self, warm: Rgb) -> io::Result<&'static str> {
        if self.profile.ring_leds == 0 {
            return Err(io::Error::other("no LEDs"));
        }
        let (mut on, mut off) = self.channel_state(warm)?;
        if let Some(fb) = self.framebuffer() {
            let frame = self.read_frame(fb)?;
            on &= frame == self.frame(fb, warm);
            off &= self.blank(fb, &frame);
        }
        Ok(if on {
            "on"
        } else if off {
            "off"
        } else {
            "other"
        })
    }

    fn write_channels(&self, c: Rgb, defer: bool, old: Option<Rgb>) -> io::Result<Paint> {
        // Snapshot every channel before the first write. Writing brightness
        // zero can remove the LED trigger, so restore that on rollback too.
        let mut prev = Vec::new();
        for (dir, value) in self.channels(c) {
            let trigger = fs::read_to_string(dir.join("trigger"))?;
            let active = trigger
                .split_whitespace()
                .find_map(|s| s.strip_prefix('[')?.strip_suffix(']'))
                .ok_or_else(|| io::Error::other("missing active trigger"))?;
            prev.push((Self::brightness(&dir)?, active.to_owned(), dir, value));
        }
        if defer && !self.available(old)? {
            return Ok(Paint::Pending);
        }
        let write = || -> io::Result<()> {
            for (_, _, dir, value) in &prev {
                fs::write(dir.join("brightness"), value.to_string())?;
                // Zero brightness can detach the ring from the stock animation.
                if *value == 0 {
                    fs::write(dir.join("trigger"), TRIGGER_RING)?;
                }
            }
            if !self.matches(c)? {
                return Err(io::Error::other("ring channel mismatch"));
            }
            Ok(())
        };
        write()
            .inspect_err(|_| {
                for (v, trigger, dir, _) in prev.iter().rev() {
                    let _ = fs::write(dir.join("brightness"), v.to_string());
                    let _ = fs::write(dir.join("trigger"), trigger);
                }
            })
            .map(|_| Paint::Applied)
    }

    fn blank(&self, fb: &str, frame: &[u8]) -> bool {
        frame.iter().all(|b| *b == 0) || frame == self.frame(fb, BLACK)
    }

    fn available(&self, old: Option<Rgb>) -> io::Result<bool> {
        if let Some(fb) = self.framebuffer().filter(|fb| Path::new(fb).exists()) {
            let frame = self.read_frame(fb)?;
            if !self.blank(fb, &frame) && !old.is_some_and(|c| frame == self.frame(fb, c)) {
                return Ok(false);
            }
        }
        if self.matches(BLACK)? {
            return Ok(true);
        }
        match old {
            Some(c) => self.matches(c),
            None => Ok(false),
        }
    }

    fn paint(&self, c: Rgb, defer: bool, owned: &mut Option<(Rgb, Output)>) -> io::Result<Paint> {
        if self.profile.ring_leds == 0 {
            return Err(io::Error::other("empty ring"));
        }
        let defer = defer || self.profile.model == "plum";
        let old = owned.map(|(color, _)| color);
        if defer && !self.available(old)? {
            return Ok(Paint::Pending);
        }
        if let Some(fb) = self.framebuffer() {
            if let Ok(mut file) = fs::OpenOptions::new().read(true).write(true).open(fb) {
                let bytes = self.frame(fb, c);
                let before = self.read_frame(fb)?;
                if defer
                    && !self.blank(fb, &before)
                    && !old.is_some_and(|color| before == self.frame(fb, color))
                {
                    return Ok(Paint::Pending);
                }
                // Retain a cleanup obligation even if readback fails after the write.
                let previous = owned.replace((c, Output::Framebuffer));
                if let Err(e) = file.write_all(&bytes) {
                    if self.read_frame(fb)? == before {
                        *owned = previous;
                        return self.fallback(c, defer, owned);
                    }
                    return Err(e);
                }
                let actual = self.read_frame(fb)?;
                if actual != bytes {
                    if self.blank(fb, &actual) || actual == before {
                        *owned = previous;
                        return Err(io::Error::other("ring did not latch frame"));
                    }
                    return if defer {
                        Ok(Paint::Pending)
                    } else {
                        Err(io::Error::other("frame replaced"))
                    };
                }
                if !matches!(self.matches(c), Ok(true)) {
                    let latest = self.read_frame(fb)?;
                    if latest == bytes {
                        fs::OpenOptions::new()
                            .write(true)
                            .open(fb)?
                            .write_all(&before)?;
                        *owned = previous;
                    } else if defer && !self.blank(fb, &latest) {
                        return Ok(Paint::Pending);
                    }
                    return Err(io::Error::other("ring channel mismatch"));
                }
                return Ok(Paint::Applied);
            }
        }
        self.fallback(c, defer, owned)
    }

    fn fallback(
        &self,
        c: Rgb,
        defer: bool,
        owned: &mut Option<(Rgb, Output)>,
    ) -> io::Result<Paint> {
        // Plum uses led_ring_fb, never detach its hardware trigger.
        if self.profile.model == "plum" {
            return Err(io::Error::other("ring framebuffer unavailable"));
        }
        let result = self.write_channels(c, defer, owned.map(|(color, _)| color))?;
        if result == Paint::Applied {
            *owned = Some((c, Output::Channels));
        }
        Ok(result)
    }

    fn clear(&self, color: Rgb, output: Output) -> io::Result<()> {
        match output {
            Output::Framebuffer => {
                let fb = self
                    .framebuffer()
                    .ok_or_else(|| io::Error::other("missing ring framebuffer"))?;
                let before = self.read_frame(fb)?;
                // Never blank another owner's animation. A dark framebuffer
                // alone does not prove that the LEDs have turned off.
                if before != self.frame(fb, color) && !self.blank(fb, &before) {
                    return Ok(());
                }
                if self.blank(fb, &before) {
                    if self.matches(BLACK)? {
                        return Ok(());
                    }
                    if !self.matches(color)? {
                        return Err(io::Error::other("ring channels still changing"));
                    }
                }
                fs::OpenOptions::new()
                    .write(true)
                    .open(fb)?
                    .write_all(&self.frame(fb, BLACK))?;
                let after = self.read_frame(fb)?;
                if self.blank(fb, &after) {
                    if !self.matches(BLACK)? {
                        return Err(io::Error::other("ring channels still on"));
                    }
                } else if after == self.frame(fb, color) {
                    return Err(io::Error::other("nightlight still on"));
                }
            }
            Output::Channels => {
                if self.matches(color)? {
                    self.write_channels(BLACK, false, None)?;
                }
            }
        }
        Ok(())
    }
}

fn stable(mut sample: impl FnMut() -> &'static str, want: &str) -> bool {
    if sample() != want {
        return false;
    }
    std::thread::sleep(std::time::Duration::from_millis(65));
    sample() == want
}

pub(crate) fn nightlight_state(p: &DeviceProfile, warm: Rgb) -> &'static str {
    Midi::new(p).observed(warm).unwrap_or("unknown")
}

pub(crate) fn verified_off(p: &DeviceProfile, warm: Rgb) -> bool {
    if !verified_ring(p) {
        return p.model != "plum";
    }
    stable(|| nightlight_state(p, warm), "off")
}

impl Ring {
    pub(crate) fn guarded(&self) -> bool {
        self.guard.is_some() && !self.recovering
    }

    fn remember(&self, next: Option<Rgb>) -> io::Result<()> {
        match &self.guard {
            Some(g) => g.record(self.owned.map(|(rgb, _)| rgb), next),
            None => Ok(()),
        }
    }

    /// Reclaim only a matching frame after winning the listener.
    pub(crate) fn recover(&mut self, p: &DeviceProfile, warm: Rgb) {
        if !verified_ring(p) {
            return;
        }
        self.recovering = true;
        self.retry_recovery(p, warm);
    }

    pub(crate) fn retry_recovery(&mut self, p: &DeviceProfile, warm: Rgb) {
        if !self.recovering {
            return;
        }
        // A temporary failure opening /run must not be interpreted as
        // absence of an ownership record. Retry before touching the ring.
        if self.guard.is_none() {
            let Ok(guard) = guard::Guard::open() else {
                return;
            };
            self.guard = Some(guard);
        }
        let m = Midi::new(p);
        let Ok(found) = self.probe(&m, warm) else {
            return;
        };
        self.recovering = false;
        self.owned = found;
        if found.is_some() {
            self.release(p);
        } else {
            let _ = self.remember(None);
        }
    }

    // An I/O error is not proof of a foreign frame. Keep the marker and
    // retry on an idle ticker pass, without touching the display.
    fn probe(&self, m: &Midi<'_>, warm: Rgb) -> io::Result<Option<(Rgb, Output)>> {
        let candidates = self
            .guard
            .as_ref()
            .map(guard::Guard::colors)
            .transpose()?
            .unwrap_or_default();
        for color in candidates.into_iter().chain([warm]) {
            if let Some(output) = Self::matching_frame(m, color)? {
                return Ok(Some((color, output)));
            }
        }
        Ok(None)
    }

    fn matching_frame(m: &Midi<'_>, color: Rgb) -> io::Result<Option<Output>> {
        if color == BLACK || !m.matches(color)? {
            return Ok(None);
        }
        if let Some(fb) = m.framebuffer() {
            if Path::new(fb).try_exists()? || m.profile.model == "plum" {
                let bytes = m.read_frame(fb)?;
                if bytes == m.frame(fb, color) {
                    return Ok(Some(Output::Framebuffer));
                }
                if m.profile.model == "plum" || !m.blank(fb, &bytes) {
                    return Ok(None);
                }
            }
        }
        Ok((m.profile.model != "plum").then_some(Output::Channels))
    }

    pub(crate) fn paint(&mut self, p: &DeviceProfile, color: Rgb, defer: bool) -> Paint {
        if self.recovering {
            return Paint::Failed;
        }
        self.idle_seen = false;
        if !verified_ring(p) {
            if p.model == "plum" {
                return Paint::Failed;
            }
            return if write_ring_rgb(p, color) {
                Paint::Applied
            } else {
                Paint::Failed
            };
        }
        let m = Midi::new(p);
        if defer {
            match m.available(self.owned.map(|(color, _)| color)) {
                Ok(true) => std::thread::sleep(std::time::Duration::from_millis(80)),
                Ok(false) => return Paint::Pending,
                Err(_) => return Paint::Failed,
            }
        }
        if self.remember(Some(color)).is_err() && color != crate::NIGHTLIGHT_COLOR {
            return Paint::Failed;
        }
        let painted = m.paint(color, defer, &mut self.owned).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "ring write not confirmed");
            Paint::Failed
        });
        let _ = self.remember(None);
        if defer && painted == Paint::Applied && !stable(|| nightlight_state(p, color), "on") {
            // Keep the request for resume after stock LED activity subsides.
            return Paint::Pending;
        }
        painted
    }

    pub(crate) fn resume(&mut self, p: &DeviceProfile, color: Rgb) {
        if !verified_ring(p) {
            return;
        }
        let idle = Midi::new(p).available(None).unwrap_or(false);
        let ready = idle && self.idle_seen;
        self.idle_seen = idle;
        if ready && self.paint(p, color, true) == Paint::Applied {
            tracing::info!("nightlight restored after idle");
        }
    }

    pub(crate) fn release(&mut self, p: &DeviceProfile) -> bool {
        self.idle_seen = false;
        if let Some((color, out)) = self.owned {
            if let Err(e) = Midi::new(p).clear(color, out) {
                tracing::warn!(error = %e, "ring release not confirmed");
                return false;
            }
            self.owned = None;
            let _ = self.remember(None);
        } else if !verified_ring(p) && p.model != "plum" {
            restore_ring_default(p);
        }
        true
    }

    pub(crate) fn pending_release(&self) -> bool {
        self.owned.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const WARM: Rgb = Rgb::new(255, 147, 41);

    #[test]
    fn require_stable_physical_state() {
        for (a, b, want, ok) in [
            ("on", "other", "on", false),
            ("on", "unknown", "on", false),
            ("off", "on", "off", false),
            ("on", "on", "on", true),
            ("off", "off", "off", true),
        ] {
            let mut readings = [a, b].into_iter();
            assert_eq!(stable(|| readings.next().unwrap(), want), ok)
        }
    }

    #[test]
    fn plum_checks_three_one_based_pixels_and_leaves_foreign_frames_alone() {
        let mut p: DeviceProfile =
            toml::from_str(include_str!("../../../../profiles/plum.toml")).unwrap();
        assert!(verified_ring(&p));
        p.ring_leds = 12;
        assert!(!verified_off(&p, WARM));
        p.ring_leds = 3;
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let root = std::env::temp_dir().join(format!(
            "plum-ring-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let fb = root.join("frame");
        p.ring_fb = Some(fb.to_str().unwrap().to_owned());
        let m = Midi {
            profile: &p,
            root: &root,
        };
        let mut owned = None;
        let warm = [41, 147, 255].repeat(3);
        assert_eq!(m.frame(m.framebuffer().unwrap(), WARM), warm);
        for (dir, _) in m.channels(BLACK) {
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("brightness"), "0").unwrap();
            fs::write(dir.join("trigger"), "[led_ring_fb]").unwrap();
        }
        assert!(root.join("plum:red:ring1").exists());
        assert!(!root.join("plum:red:ring0").exists());
        assert!(m.paint(WARM, true, &mut owned).is_err());
        assert!(m.matches(BLACK).unwrap());
        fs::write(&fb, [0; 9]).unwrap();
        assert_eq!(m.observed(WARM).unwrap(), "off");
        assert!(m.paint(WARM, true, &mut owned).is_err());
        assert_eq!(fs::read(&fb).unwrap(), [0; 9]);
        fs::write(&fb, [6; 9]).unwrap();
        assert!(Ring::matching_frame(&m, WARM).unwrap().is_none());
        assert_eq!(m.paint(WARM, false, &mut owned).unwrap(), Paint::Pending);
        m.clear(WARM, Output::Framebuffer).unwrap();
        assert_eq!(fs::read(&fb).unwrap(), [6; 9]);
        fs::write(&fb, warm).unwrap();
        for (dir, value) in m.channels(WARM) {
            fs::write(dir.join("brightness"), value.to_string()).unwrap();
        }
        assert_eq!(m.observed(WARM).unwrap(), "on");
        assert!(Ring::matching_frame(&m, WARM).unwrap().is_some());
        for (dir, value) in m.channels(Rgb::new(255, 94, 20)) {
            fs::write(dir.join("brightness"), value.to_string()).unwrap();
        }
        assert!(m.matches(WARM).unwrap());
        // Adjacent inputs can quantize alike, so reject a distant one.
        assert!(!m.matches(Rgb::new(255, 147, 80)).unwrap());
        assert_eq!(m.observed(WARM).unwrap(), "on");
        assert!(Ring::matching_frame(&m, WARM).unwrap().is_some());
        fs::write(&fb, [6; 9]).unwrap();
        assert!(Ring::matching_frame(&m, WARM).unwrap().is_none());
        assert_eq!(m.observed(WARM).unwrap(), "other");
        m.clear(WARM, Output::Framebuffer).unwrap();
        assert_eq!(fs::read(&fb).unwrap(), [6; 9]);
        fs::write(&fb, [41, 147, 255].repeat(3)).unwrap();
        // An unavailable frame must not discard the marker during startup.
        let saved = fs::read(&fb).unwrap();
        fs::write(&fb, []).unwrap();
        let ring = Ring::default();
        assert!(ring.probe(&m, WARM).is_err());
        fs::write(&fb, saved).unwrap();
        assert!(ring.probe(&m, WARM).unwrap().is_some());
        let blue = root.join("plum:blue:ring3/brightness");
        fs::write(&blue, "41").unwrap();
        assert!(!m.matches(WARM).unwrap());
        assert_eq!(m.observed(WARM).unwrap(), "other");
        fs::write(root.join("plum:green:ring3/brightness"), "147").unwrap();
        assert_eq!(m.observed(WARM).unwrap(), "other");
        fs::remove_file(&blue).unwrap();
        assert!(m.observed(WARM).is_err());
        assert!(Ring::matching_frame(&m, WARM).is_err());
        fs::write(&blue, "0").unwrap();
        assert_eq!(m.observed(WARM).unwrap(), "other");
        fs::remove_dir_all(&root).unwrap();
    }
    #[test]
    fn midi_preserves_stock_animation_and_checks_all_channels() {
        let mut p: DeviceProfile =
            toml::from_str(include_str!("../../../../profiles/cucumber.toml")).unwrap();
        // nosemgrep: rust.lang.security.temp-dir.temp-dir
        let root = std::env::temp_dir().join(format!(
            "ring-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        let fb = root.join("frame");
        p.ring_fb = Some(fb.to_str().unwrap().to_owned());
        let m = Midi {
            profile: &p,
            root: &root,
        };
        let path = p.ring_fb.as_deref().unwrap();
        let mut owned = None;
        let warm = [41, 147, 255].repeat(24);
        let blank = vec![0u8; 72];
        assert_eq!(m.frame(path, WARM), warm);
        assert!(m.paint(WARM, true, &mut owned).is_err());
        for (dir, _) in m.channels(BLACK) {
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join("brightness"), "0").unwrap();
            fs::write(dir.join("trigger"), "none [ledfb-ring]").unwrap();
        }
        let missing = root.join("cucumber:blue:ring23/brightness");
        fs::remove_file(&missing).unwrap();
        assert!(m.observed(WARM).is_err());
        assert!(Ring::matching_frame(&m, WARM).is_err());
        assert!(m.paint(WARM, true, &mut owned).is_err());
        assert_eq!(
            fs::read_to_string(root.join("cucumber:red:ring0/brightness")).unwrap(),
            "0"
        );
        fs::write(&missing, "0").unwrap();
        assert!(matches!(
            m.paint(WARM, true, &mut owned),
            Ok(Paint::Applied)
        ));
        assert!(m.matches(WARM).unwrap());
        m.clear(WARM, Output::Channels).unwrap();
        assert!(m.matches(BLACK).unwrap());
        fs::write(&fb, &blank).unwrap();
        assert_eq!(m.observed(WARM).unwrap(), "off");
        assert!(m.available(None).unwrap());
        // A regular file does not drive real LEDs. A missing hardware ack
        // must restore the previous frame rather than leave the lamp on.
        assert!(m.paint(WARM, true, &mut owned).is_err());
        assert_eq!(fs::read(&fb).unwrap(), blank);
        let stock = [12, 34, 56].repeat(24);
        fs::write(&fb, &stock).unwrap();
        assert_eq!(m.observed(WARM).unwrap(), "other");
        assert!(!m.available(None).unwrap());
        owned = None;
        assert_eq!(m.paint(WARM, true, &mut owned).unwrap(), Paint::Pending);
        assert!(owned.is_none());
        m.clear(WARM, Output::Framebuffer).unwrap();
        assert_eq!(fs::read(&fb).unwrap(), stock);
        fs::write(&fb, &warm).unwrap();
        m.clear(WARM, Output::Framebuffer).unwrap();
        assert_eq!(fs::read(&fb).unwrap(), blank);
        for (dir, value) in m.channels(WARM) {
            fs::write(dir.join("brightness"), value.to_string()).unwrap();
        }
        assert_eq!(m.observed(WARM).unwrap(), "other");
        fs::write(&fb, &warm).unwrap();
        assert_eq!(m.observed(WARM).unwrap(), "on");
        assert!(Ring::matching_frame(&m, WARM).unwrap().is_some());
        fs::write(&missing, "0").unwrap();
        assert_eq!(m.observed(WARM).unwrap(), "other");
        fs::write(&missing, "41").unwrap();
        assert!(m.clear(WARM, Output::Framebuffer).is_err());
        fs::write(&fb, &warm).unwrap();
        for (dir, value) in m.channels(Rgb::new(255, 94, 20)) {
            fs::write(dir.join("brightness"), value.to_string()).unwrap();
        }
        assert!(!m.matches(WARM).unwrap());
        assert_eq!(m.observed(WARM).unwrap(), "other");
        fs::remove_dir_all(&root).unwrap();
    }

    struct Rig {
        profile: DeviceProfile,
        root: PathBuf,
    }

    impl Rig {
        fn new(source: &str, tag: &str) -> Self {
            let mut profile: DeviceProfile = toml::from_str(source).unwrap();
            // nosemgrep: rust.lang.security.temp-dir.temp-dir
            let root = std::env::temp_dir().join(format!(
                "ring-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&root).unwrap();
            profile.ring_fb = Some(root.join("frame").to_str().unwrap().to_owned());
            let rig = Self { profile, root };
            for (dir, _) in rig.midi().channels(BLACK) {
                fs::create_dir(&dir).unwrap();
                fs::write(dir.join("brightness"), "0").unwrap();
            }
            rig
        }

        fn plum(tag: &str) -> Self {
            Self::new(include_str!("../../../../profiles/plum.toml"), tag)
        }

        fn midi(&self) -> Midi<'_> {
            Midi {
                profile: &self.profile,
                root: &self.root,
            }
        }

        fn fb(&self) -> &str {
            self.profile.ring_fb.as_deref().unwrap()
        }

        fn write_fb(&self, bytes: &[u8]) {
            fs::write(self.fb(), bytes).unwrap();
        }

        fn latch(&self, c: Rgb) {
            self.write_fb(&self.midi().frame(self.fb(), c));
        }

        fn set(&self, [r, g, b]: [u8; 3]) {
            for (dir, value) in self.midi().channels(Rgb::new(r, g, b)) {
                fs::write(dir.join("brightness"), value.to_string()).unwrap();
            }
        }

        fn poke(&self, channel: &str, pixel: u8, value: u8) {
            let file = self
                .root
                .join(format!("plum:{channel}:ring{pixel}/brightness"));
            fs::write(file, value.to_string()).unwrap();
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn plum_accepts_measured_palette_and_dawn_steps() {
        let rig = Rig::plum("palette");
        let m = rig.midi();
        for ([r, g, b], mapped) in [
            // Dawn gradient.
            ([25, 14, 4], [37, 13, 3]),
            ([64, 37, 10], [96, 36, 7]),
            ([128, 74, 21], [192, 73, 16]),
            ([192, 111, 31], [255, 94, 20]),
            ([255, 147, 41], [255, 94, 20]),
            // Panel palette and calibration samples.
            ([255, 255, 255], [255, 165, 132]),
            ([169, 169, 169], [254, 166, 133]),
            ([170, 170, 170], [255, 165, 132]),
            ([190, 255, 255], [255, 221, 178]),
            ([192, 255, 255], [255, 221, 175]),
            ([87, 233, 191], [131, 229, 150]),
            ([167, 255, 213], [251, 251, 168]),
            ([64, 224, 208], [96, 221, 164]),
            ([100, 149, 237], [150, 147, 186]),
            ([255, 215, 0], [255, 140, 0]),
            ([148, 0, 211], [222, 0, 166]),
            ([255, 105, 180], [255, 66, 91]),
            ([153, 88, 24], [230, 86, 18]),
            ([178, 102, 28], [255, 94, 20]),
            ([204, 117, 32], [255, 94, 20]),
        ] {
            let c = Rgb::new(r, g, b);
            rig.latch(c);
            for levels in [mapped, [r, g, b]] {
                rig.set(levels);
                assert!(m.matches(c).unwrap(), "{r},{g},{b} -> {levels:?}");
                assert_eq!(m.observed(c).unwrap(), "on");
                assert!(Ring::matching_frame(&m, c).unwrap().is_some());
            }
            rig.write_fb(&[6; 9]);
            assert_eq!(m.observed(c).unwrap(), "other");
            assert!(Ring::matching_frame(&m, c).unwrap().is_none());
        }
        // The white-balance box straddles one red step for this color.
        let edge = Rgb::new(87, 233, 191);
        rig.set([130, 229, 150]);
        assert!(m.matches(edge).unwrap());
        rig.set([132, 229, 150]);
        assert!(!m.matches(edge).unwrap());
    }

    #[test]
    fn plum_rejects_partial_overwrites_and_wrong_levels() {
        let rig = Rig::plum("mismatch");
        let m = rig.midi();
        let c = Rgb::new(64, 224, 208);
        let good = [96, 221, 164];
        rig.latch(c);
        for pixel in 1..=3 {
            for (channel, level) in ["red", "green", "blue"].into_iter().zip(good) {
                rig.set(good);
                rig.poke(channel, pixel, level + 1);
                assert!(!m.matches(c).unwrap());
                assert_eq!(m.observed(c).unwrap(), "other");
                assert!(Ring::matching_frame(&m, c).unwrap().is_none());
            }
        }
        for levels in [
            [98, 221, 164],
            [94, 221, 164],
            [96, 223, 164],
            [96, 219, 164],
            [96, 221, 166],
            [96, 221, 162],
            [255, 94, 20],
        ] {
            rig.set(levels);
            assert!(!m.matches(c).unwrap(), "{levels:?}");
            assert_eq!(m.observed(c).unwrap(), "other");
        }
    }

    #[test]
    fn plum_black_requires_every_channel_dark() {
        let rig = Rig::plum("black");
        let m = rig.midi();
        rig.latch(BLACK);
        assert!(m.matches(BLACK).unwrap());
        assert_eq!(m.observed(WARM).unwrap(), "off");
        for pixel in 1..=3 {
            for channel in ["red", "green", "blue"] {
                rig.set([0; 3]);
                rig.poke(channel, pixel, 1);
                assert!(!m.matches(BLACK).unwrap());
                assert_eq!(m.observed(WARM).unwrap(), "other");
            }
        }
        rig.set([1; 3]);
        assert!(!m.matches(BLACK).unwrap());
    }

    #[test]
    fn plum_recovery_clears_only_its_own_panel_frame() {
        // The guard record needs root-only /run (its round trip is tested in
        // guard.rs), so hand the remembered color to a fresh Ring's probe.
        let rig = Rig::plum("recovery");
        let m = rig.midi();
        let panel = Rgb::new(148, 0, 211);
        let ring = Ring::default();
        rig.set([222, 0, 166]);
        rig.write_fb(&[6; 9]);
        assert!(ring.probe(&m, panel).unwrap().is_none());
        m.clear(panel, Output::Framebuffer).unwrap();
        assert_eq!(fs::read(rig.fb()).unwrap(), [6; 9]);
        rig.latch(panel);
        rig.poke("blue", 2, 0);
        assert!(ring.probe(&m, panel).unwrap().is_none());
        rig.set([222, 0, 166]);
        let (color, output) = ring.probe(&m, panel).unwrap().unwrap();
        assert_eq!(color, panel);
        // A regular file cannot darken the channels: first no ack, then one.
        assert!(m.clear(color, output).is_err());
        assert_eq!(fs::read(rig.fb()).unwrap(), [0; 9]);
        rig.set([0; 3]);
        m.clear(color, output).unwrap();
    }

    #[test]
    fn midi_rejects_plum_white_balance() {
        let rig = Rig::new(include_str!("../../../../profiles/cucumber.toml"), "exact");
        let m = rig.midi();
        let c = Rgb::new(64, 224, 208);
        rig.latch(c);
        rig.set([96, 221, 164]);
        assert!(!m.matches(c).unwrap());
        assert_eq!(m.observed(c).unwrap(), "other");
        assert!(Ring::matching_frame(&m, c).unwrap().is_none());
        rig.set([64, 224, 208]);
        assert!(m.matches(c).unwrap());
        assert_eq!(m.observed(c).unwrap(), "on");
    }
}
