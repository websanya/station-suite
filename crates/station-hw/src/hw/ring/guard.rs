//! Volatile ownership record. A process restart cancels timed light effects.
//! The caller verifies the exact frame and channels before releasing a color.
use super::{fs, io, Path, PathBuf, Rgb, Write};

pub(super) struct Guard(PathBuf);

impl Guard {
    #[cfg(unix)]
    pub(super) fn open() -> io::Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        let path = Path::new("/run/station-ring");
        match fs::DirBuilder::new().mode(0o700).create(path) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
        let m = path.symlink_metadata()?;
        if !m.is_dir() || m.uid() != 0 || m.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self(path.to_owned()))
    }
    #[cfg(not(unix))]
    pub(super) fn open() -> io::Result<Self> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn colors(&self) -> io::Result<Vec<Rgb>> {
        let path = self.0.join("color");
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e),
            Ok(m) if !m.is_file() || !matches!(m.len(), 3 | 6) => {
                return Err(io::ErrorKind::InvalidData.into())
            }
            Ok(_) => {}
        }
        let data = fs::read(path)?;
        Ok(data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|c| Rgb::new(c[0], c[1], c[2]))
            .collect())
    }

    // Before changing hardware, keep both possible frames. After painting,
    // reduce the record to the one actually owned. No flash writes per step.
    pub(super) fn record(&self, current: Option<Rgb>, next: Option<Rgb>) -> io::Result<()> {
        let path = self.0.join("color");
        if current.is_none() && next.is_none() {
            return match fs::remove_file(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                result => result,
            };
        }
        let tmp = self.0.join("color.tmp");
        if tmp.try_exists()? {
            fs::remove_file(&tmp)?;
        }
        let mut options = fs::OpenOptions::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut f = options.write(true).create_new(true).open(&tmp)?;
        for c in [current, next].into_iter().flatten() {
            f.write_all(&[c.r, c.g, c.b])?;
        }
        drop(f);
        fs::rename(tmp, path)
    }
}

#[test]
fn crash_between_frames_preserves_both_candidates() {
    // Test-only directory created with fs::create_dir (fails if it already exists).
    // nosemgrep: rust.lang.security.temp-dir.temp-dir
    let path = std::env::temp_dir().join(format!("ring-record-{}", std::process::id()));
    fs::create_dir(&path).unwrap();
    let g = Guard(path.clone());
    let a = Rgb::new(1, 2, 3);
    let b = Rgb::new(4, 5, 6);
    g.record(Some(a), None).unwrap();
    g.record(Some(a), Some(b)).unwrap();
    assert_eq!(g.colors().unwrap(), vec![a, b]);
    g.record(Some(b), None).unwrap();
    assert_eq!(g.colors().unwrap(), vec![b]);
    g.record(None, None).unwrap();
    assert!(g.colors().unwrap().is_empty());
    fs::remove_dir(path).unwrap();
}
