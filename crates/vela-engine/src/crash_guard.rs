use std::fs::{self, File};
use std::io::{ErrorKind, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use vela_core::probe::fallback_backends_after;

pub const CRASH_WINDOW_SECS: u64 = 10;
pub const CRASH_THRESHOLD: usize = 2;

#[derive(Debug, Error)]
pub enum CrashGuardError {
    #[error("I/O error at {path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse crash guard state: {0}")]
    Parse(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CrashGuardState {
    pub crash_timestamps_secs: Vec<u64>,
    pub active_backend: String,
    pub attempted_backends: Vec<String>,
    pub safe_mode: bool,
}

impl CrashGuardState {
    pub fn new(initial_backend: &str) -> Self {
        Self {
            crash_timestamps_secs: Vec::new(),
            active_backend: initial_backend.to_string(),
            attempted_backends: vec![initial_backend.to_string()],
            safe_mode: false,
        }
    }

    /// Resets crash counters, attempted fallbacks, and safe-mode after an intentional clean exit.
    pub fn reset(&mut self, initial_backend: &str) {
        *self = Self::new(initial_backend);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CrashOutcome {
    StayOnCurrent { backend: String },
    DowngradeBackend { from: String, to: String },
    EnterSafeMode { restore_default_wallpaper: bool },
}

/// Records a crash timestamp and applies the `>= 2 crashes within 10s` recovery rule.
pub fn record_crash(state: &mut CrashGuardState, now_secs: u64) -> CrashOutcome {
    if state.safe_mode {
        return CrashOutcome::EnterSafeMode {
            restore_default_wallpaper: true,
        };
    }

    state
        .crash_timestamps_secs
        .retain(|&ts| ts <= now_secs && now_secs - ts <= CRASH_WINDOW_SECS);
    state.crash_timestamps_secs.push(now_secs);

    if state.crash_timestamps_secs.len() < CRASH_THRESHOLD {
        return CrashOutcome::StayOnCurrent {
            backend: state.active_backend.clone(),
        };
    }

    let previous = state.active_backend.clone();
    state.crash_timestamps_secs.clear();

    let next_backend = fallback_backends_after(&previous)
        .into_iter()
        .find(|candidate| !state.attempted_backends.iter().any(|b| b == candidate));

    match next_backend {
        Some(next) => {
            state.active_backend = next.to_string();
            state.attempted_backends.push(next.to_string());
            CrashOutcome::DowngradeBackend {
                from: previous,
                to: next.to_string(),
            }
        }
        None => {
            state.safe_mode = true;
            CrashOutcome::EnterSafeMode {
                restore_default_wallpaper: true,
            }
        }
    }
}

pub fn load_crash_state(
    path: &Path,
    default_backend: &str,
) -> Result<CrashGuardState, CrashGuardError> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return Ok(CrashGuardState::new(default_backend));
        }
        Err(source) => {
            return Err(CrashGuardError::Io {
                path: path.display().to_string(),
                source,
            });
        }
    };
    let mut state: CrashGuardState = serde_json::from_str(vela_core::config::strip_utf8_bom(&raw))?;
    if state.active_backend.trim().is_empty() {
        state.active_backend = default_backend.to_string();
    }
    if state.attempted_backends.is_empty() {
        state.attempted_backends.push(state.active_backend.clone());
    }
    Ok(state)
}

pub fn save_crash_state(path: &Path, state: &CrashGuardState) -> Result<(), CrashGuardError> {
    let encoded = serde_json::to_vec_pretty(state)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| CrashGuardError::Io {
                path: parent.display().to_string(),
                source,
            })?;
        }
    }
    let tmp = vela_core::config::atomic_temp_path(path);
    let write_res = (|| -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(&encoded)?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(source) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(CrashGuardError::Io {
            path: tmp.display().to_string(),
            source,
        });
    }
    fs::rename(&tmp, path).map_err(|source| {
        let _ = fs::remove_file(&tmp);
        CrashGuardError::Io {
            path: path.display().to_string(),
            source,
        }
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn downgrades_only_after_two_crashes_within_ten_seconds() {
        let mut state = CrashGuardState::new("dx12");

        assert_eq!(
            record_crash(&mut state, 100),
            CrashOutcome::StayOnCurrent {
                backend: "dx12".to_string()
            }
        );

        // Second crash 25s later does NOT trigger downgrade.
        assert_eq!(
            record_crash(&mut state, 125),
            CrashOutcome::StayOnCurrent {
                backend: "dx12".to_string()
            }
        );

        // Crash 5s after the previous one DOES trigger downgrade.
        assert_eq!(
            record_crash(&mut state, 130),
            CrashOutcome::DowngradeBackend {
                from: "dx12".to_string(),
                to: "vulkan".to_string()
            }
        );
    }

    #[test]
    fn enters_safe_mode_after_exhausting_fallback_backends() {
        let mut state = CrashGuardState::new("dx12");
        let mut t = 10u64;
        let expected = ["vulkan", "gl", "dx12_warp"];

        for next in expected {
            let _ = record_crash(&mut state, t);
            t += 2;
            assert_eq!(
                record_crash(&mut state, t),
                CrashOutcome::DowngradeBackend {
                    from: state.attempted_backends[state.attempted_backends.len() - 2].clone(),
                    to: next.to_string(),
                }
            );
            t += 20;
        }

        let _ = record_crash(&mut state, t);
        t += 1;
        assert_eq!(
            record_crash(&mut state, t),
            CrashOutcome::EnterSafeMode {
                restore_default_wallpaper: true
            }
        );
        assert!(state.safe_mode);
    }

    #[test]
    fn round_trips_crash_state_file() {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vela_crash_guard_{}_{seq}", std::process::id()));
        let path: PathBuf = dir.join("crash_guard.json");

        let mut state = CrashGuardState::new("dx12");
        let _ = record_crash(&mut state, 50);
        save_crash_state(&path, &state).unwrap();
        let loaded = load_crash_state(&path, "dx12").unwrap();
        assert_eq!(loaded, state);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qa_r10_crash_state_corrupt_empty_binary_truncated_returns_err() {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("vela_qa_r10_crash_{}_{seq}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("crash_state.json");

        for (name, bytes) in [
            ("empty", b"".as_slice()),
            ("binary", &[0x00u8, 0xFF, 0xFE, 0x80]),
            ("truncated", br#"{"crash_timestamps_secs":[10"#),
        ] {
            fs::write(&path, bytes).unwrap();
            assert!(
                load_crash_state(&path, "dx12").is_err(),
                "crash_state {name} must error"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sl_r01_crash_state_bom_missing_fields_and_concurrent_saves() {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("sl_r01_crash_{}_{seq}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("crash_state.json");

        // UTF-8 BOM + missing fields fall back safely to default_backend.
        fs::write(&path, "\u{FEFF}{\"crash_timestamps_secs\":[12]}").unwrap();
        let st = load_crash_state(&path, "dx12").unwrap();
        assert_eq!(st.active_backend, "dx12");
        assert_eq!(st.attempted_backends, vec!["dx12"]);
        assert_eq!(st.crash_timestamps_secs, vec![12]);
        assert!(!st.safe_mode);

        // Concurrent saves across 4 threads must not collide on temp file or leave .tmp rác.
        let shared = std::sync::Arc::new(path.clone());
        let mut handles = Vec::new();
        for t in 0..4 {
            let p = std::sync::Arc::clone(&shared);
            handles.push(std::thread::spawn(move || {
                for i in 0..20 {
                    let mut s = CrashGuardState::new("dx12");
                    s.crash_timestamps_secs.push(t * 100 + i);
                    let _ = save_crash_state(&p, &s);
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(load_crash_state(&path, "dx12").is_ok());
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files: {leftovers:?}");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sl_r05_crash_state_reset_and_u64_max_future_clock_edges() {
        // u64::MAX -> clock rewind to 10 -> 15 must not underflow/overflow or trigger falsely.
        let mut st = CrashGuardState::new("dx12");
        assert!(matches!(
            record_crash(&mut st, u64::MAX),
            CrashOutcome::StayOnCurrent { .. }
        ));
        assert!(matches!(
            record_crash(&mut st, 10),
            CrashOutcome::StayOnCurrent { .. }
        ));
        assert_eq!(st.crash_timestamps_secs, vec![10]);
        assert!(matches!(
            record_crash(&mut st, 0),
            CrashOutcome::StayOnCurrent { .. }
        ));
        assert_eq!(st.crash_timestamps_secs, vec![0]);

        // 100 stale timestamps collapse to only the current timestamp.
        st.crash_timestamps_secs = (1..=100).collect();
        assert!(matches!(
            record_crash(&mut st, 10_000),
            CrashOutcome::StayOnCurrent { .. }
        ));
        assert_eq!(st.crash_timestamps_secs, vec![10_000]);

        // Safe-mode stays sticky across record_crash until intentional reset.
        st.safe_mode = true;
        assert_eq!(
            record_crash(&mut st, 20_000),
            CrashOutcome::EnterSafeMode {
                restore_default_wallpaper: true
            }
        );
        st.reset("dx12");
        assert!(!st.safe_mode);
        assert!(st.crash_timestamps_secs.is_empty());
        assert_eq!(st.active_backend, "dx12");
        assert_eq!(st.attempted_backends, vec!["dx12"]);
    }
}
