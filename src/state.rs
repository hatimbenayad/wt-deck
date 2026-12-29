use crate::git::{self, GitWorktree};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    #[serde(default)]
    pub worktrees: BTreeMap<String, WorktreeRecord>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: STATE_VERSION,
            worktrees: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeRecord {
    pub branch: String,
    pub path: PathBuf,
    pub slot: u16,
    pub port_offset: u16,
    #[serde(default)]
    pub base_ports: BTreeMap<String, u16>,
    #[serde(default)]
    pub ports: BTreeMap<String, u16>,
    pub created_at: String,
}

pub fn state_file_path(git_common_dir: &Path) -> PathBuf {
    git_common_dir.join("wt-deck").join("state.json")
}

impl State {
    /// Load state from `<git-common-dir>/wt-deck/state.json`, or default if absent.
    pub fn load(git_common_dir: &Path) -> Result<Self> {
        let path = state_file_path(git_common_dir);
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read state file {}", path.display()))?;
        let state: State = serde_json::from_str(&raw)
            .with_context(|| format!("failed to parse state file {}", path.display()))?;
        Ok(state)
    }

    /// Atomically persist state to `<git-common-dir>/wt-deck/state.json`.
    pub fn save(&self, git_common_dir: &Path) -> Result<()> {
        let path = state_file_path(git_common_dir);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create state dir {}", parent.display()))?;
        }

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let tmp_name = format!("state.json.tmp.{}.{nanos}", std::process::id());
        let tmp_path = path.parent().unwrap_or(git_common_dir).join(tmp_name);

        let serialized =
            serde_json::to_string_pretty(self).context("failed to serialize state.json")?;

        {
            let mut file = File::create(&tmp_path)
                .with_context(|| format!("failed to create temp state {}", tmp_path.display()))?;
            file.write_all(serialized.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()?;
        }

        if let Err(err) = fs::rename(&tmp_path, &path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err).with_context(|| {
                format!("failed to atomically replace state file {}", path.display())
            });
        }

        Ok(())
    }

    /// Remove stale records whose worktree path is no longer registered in git.
    pub fn reconcile(&mut self, active_worktrees: &[GitWorktree]) -> Vec<String> {
        let active_paths: HashSet<String> = active_worktrees
            .iter()
            .map(|wt| git::normalize_path_key(&wt.path))
            .collect();

        let stale_keys: Vec<String> = self
            .worktrees
            .iter()
            .filter(|(_, rec)| !active_paths.contains(&git::normalize_path_key(&rec.path)))
            .map(|(k, _)| k.clone())
            .collect();

        for key in &stale_keys {
            self.worktrees.remove(key);
        }

        stale_keys
    }

    pub fn find_by_path(&self, path: &Path) -> Option<&WorktreeRecord> {
        let needle = git::normalize_path_key(path);
        self.worktrees
            .values()
            .find(|rec| git::normalize_path_key(&rec.path) == needle)
    }

    pub fn remove_by_path(&mut self, path: &Path) -> Option<WorktreeRecord> {
        let needle = git::normalize_path_key(path);
        let key = self
            .worktrees
            .iter()
            .find(|(_, rec)| git::normalize_path_key(&rec.path) == needle)
            .map(|(k, _)| k.clone())?;
        self.worktrees.remove(&key)
    }

    pub fn used_slots(&self) -> HashSet<u16> {
        self.worktrees.values().map(|r| r.slot).collect()
    }

    pub fn allocated_ports(&self) -> HashSet<u16> {
        self.worktrees
            .values()
            .flat_map(|r| r.ports.values().copied())
            .collect()
    }
}

/// Format the current UTC wall clock as an ISO-8601 timestamp without external crates.
pub fn utc_now_iso8601() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;

    // Howard Hinnant's civil-from-days algorithm (Gregorian calendar, proleptic)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn atomic_save_load_round_trip() {
        let dir = tempdir().unwrap();
        let mut state = State::default();
        let mut ports = BTreeMap::new();
        ports.insert("PORT".to_string(), 3001);

        state.worktrees.insert(
            "feat/auth".to_string(),
            WorktreeRecord {
                branch: "feat/auth".to_string(),
                path: dir.path().join("wt/feat-auth"),
                slot: 1,
                port_offset: 1,
                base_ports: BTreeMap::from([("PORT".to_string(), 3000)]),
                ports,
                created_at: utc_now_iso8601(),
            },
        );

        state.save(dir.path()).unwrap();
        let loaded = State::load(dir.path()).unwrap();
        assert_eq!(loaded.version, STATE_VERSION);
        assert_eq!(loaded.worktrees.len(), 1);
        assert_eq!(loaded.worktrees["feat/auth"].ports["PORT"], 3001);
        assert!(loaded.worktrees["feat/auth"].created_at.ends_with('Z'));
    }

    #[test]
    fn reconciles_stale_worktrees() {
        let dir = tempdir().unwrap();
        let active_path = dir.path().join("active");
        let stale_path = dir.path().join("stale");

        let mut state = State::default();
        state.worktrees.insert(
            "feat/active".to_string(),
            WorktreeRecord {
                branch: "feat/active".to_string(),
                path: active_path.clone(),
                slot: 1,
                port_offset: 1,
                base_ports: BTreeMap::new(),
                ports: BTreeMap::from([("PORT".to_string(), 3001)]),
                created_at: "2026-01-01T00:00:00Z".to_string(),
            },
        );
        state.worktrees.insert(
            "feat/stale".to_string(),
            WorktreeRecord {
                branch: "feat/stale".to_string(),
                path: stale_path,
                slot: 2,
                port_offset: 2,
                base_ports: BTreeMap::new(),
                ports: BTreeMap::from([("PORT".to_string(), 3002)]),
                created_at: "2026-01-01T00:00:00Z".to_string(),
            },
        );

        let git_wts = vec![GitWorktree {
            path: active_path,
            head: None,
            branch: Some("feat/active".to_string()),
            bare: false,
            detached: false,
            prunable: false,
            is_primary: false,
        }];

        let pruned = state.reconcile(&git_wts);
        assert_eq!(pruned, vec!["feat/stale".to_string()]);
        assert!(state.worktrees.contains_key("feat/active"));
        assert!(!state.worktrees.contains_key("feat/stale"));
    }
}
