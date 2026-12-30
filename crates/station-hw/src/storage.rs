//! Fresh, read-only filesystem information. Never export mount names or paths.
use serde::Serialize;
use std::path::Path;

#[derive(Clone, Copy, Serialize, Debug)]
pub struct Space {
    available_bytes: u64,
    total_bytes: u64,
    available_inodes: Option<u64>,
    read_only: bool,
    #[serde(skip)]
    device: u64,
}

// Flash filesystems such as UBIFS do not provide a fixed inode budget.
#[cfg(any(test, target_os = "linux"))]
fn available_inodes(files: u64, free: u64) -> Option<u64> {
    (files > 0 && files != u64::MAX && free <= files).then_some(free)
}

#[cfg(target_os = "linux")]
fn sample(path: &Path) -> Option<Space> {
    use rustix::fs::{statvfs, StatVfsMountFlags};
    use std::os::unix::fs::MetadataExt;
    let device = path.metadata().ok()?.dev();
    let f = statvfs(path).ok()?;
    if f.f_blocks == 0 || f.f_frsize == 0 || f.f_bavail > f.f_blocks {
        return None;
    }
    Some(Space {
        available_bytes: f.f_bavail.checked_mul(f.f_frsize)?,
        total_bytes: f.f_blocks.checked_mul(f.f_frsize)?,
        available_inodes: available_inodes(f.f_files, f.f_favail),
        read_only: f.f_flag.contains(StatVfsMountFlags::RDONLY),
        device,
    })
}
#[cfg(not(target_os = "linux"))]
fn sample(_: &Path) -> Option<Space> {
    None
}

pub struct Storage {
    executable: Option<Space>,
    staging: Option<Space>,
}
impl Storage {
    pub fn read() -> Self {
        // Read-only statvfs/dev() query for telemetry; path is never executed or exposed.
        // nosemgrep: rust.lang.security.current-exe.current-exe
        let path = std::env::current_exe().ok();
        let executable = path.as_deref().and_then(sample);
        let staging = std::env::var_os("STATION_HW_STAGING_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| "/data/opt/.rollout".into());
        let target = if staging == Path::new("/data/opt/.rollout")
            && matches!(staging.try_exists(), Ok(false))
        {
            Path::new("/data/opt")
        } else {
            staging.as_path()
        };
        Self {
            executable,
            staging: sample(target),
        }
    }
    pub fn json(&self) -> serde_json::Value {
        let role = |s: Option<Space>| serde_json::json!({"ok":s.is_some(),"space":s});
        serde_json::json!({"executable":role(self.executable),"staging":role(self.staging),
            "same_filesystem":self.executable.zip(self.staging).map(|(a,b)|a.device==b.device)})
    }
    pub fn metrics(&self) -> String {
        use std::fmt::Write;
        let mut out = String::new();
        // One TYPE header per metric family, then a sample for each role.
        for key in [
            "ok",
            "available_bytes",
            "total_bytes",
            "available_inodes",
            "read_only",
        ] {
            let _ = writeln!(out, "# TYPE station_hw_storage_{key} gauge");
            for (role, row) in [("executable", self.executable), ("staging", self.staging)] {
                let n = match key {
                    "ok" => Some(u64::from(row.is_some())),
                    "available_bytes" => row.map(|s| s.available_bytes),
                    "total_bytes" => row.map(|s| s.total_bytes),
                    "available_inodes" => row.and_then(|s| s.available_inodes),
                    "read_only" => row.map(|s| u64::from(s.read_only)),
                    _ => None,
                };
                let v = n.map_or_else(|| "NaN".to_owned(), |n| n.to_string());
                let _ = writeln!(out, "station_hw_storage_{key}{{role=\"{role}\"}} {v}");
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flash_inode_limit_is_optional() {
        assert_eq!(available_inodes(0, 0), None);
        assert_eq!(available_inodes(u64::MAX, u64::MAX), None);
        assert_eq!(available_inodes(2, 3), None);
        assert_eq!(available_inodes(10, 0), Some(0));
        assert_eq!(available_inodes(10, 8), Some(8));
    }
    #[test]
    fn unavailable_is_not_zero() {
        let s = Storage {
            executable: None,
            staging: None,
        };
        assert_eq!(s.json()["staging"]["ok"], false);
        assert!(s.json()["same_filesystem"].is_null());
        assert!(s
            .metrics()
            .contains("available_bytes{role=\"staging\"} NaN"));
    }
    #[test]
    fn metric_families_emit_one_type_header_each() {
        let s = Storage {
            executable: None,
            staging: None,
        };
        let text = s.metrics();
        for key in [
            "ok",
            "available_bytes",
            "total_bytes",
            "available_inodes",
            "read_only",
        ] {
            let header = format!("# TYPE station_hw_storage_{key} gauge\n");
            assert_eq!(text.matches(header.as_str()).count(), 1);
            let sample = format!("station_hw_storage_{key}{{role=");
            assert_eq!(text.matches(sample.as_str()).count(), 2);
        }
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn roles_and_device_identity() {
        let a = Space {
            available_bytes: 15,
            total_bytes: 20,
            available_inodes: Some(0),
            read_only: true,
            device: 456,
        };
        let mut s = Storage {
            executable: Some(a),
            staging: Some(a),
        };
        assert_eq!(s.json()["same_filesystem"], true);
        s.staging = Some(Space { device: 457, ..a });
        assert_eq!(s.json()["same_filesystem"], false);
        assert!(!s.json().to_string().contains("456"));
    }
}
