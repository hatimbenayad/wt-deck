use crate::env_sync::extract_env_entries;
use crate::git::{self, RepoContext};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE_NAME: &str = ".wt-deck.toml";
pub const DEFAULT_BASE_PORT: u16 = 3000;
pub const DEFAULT_PORT_KEYS: &[&str] = &["PORT", "APP_PORT", "WEB_PORT", "API_PORT", "VITE_PORT"];

const TEMPLATE_SUFFIXES: &[&str] = &[".example", ".sample", ".template", ".dist", ".defaults"];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Config {
    /// Custom parent directory for spawned worktrees (relative to primary worktree or absolute).
    #[serde(default)]
    pub worktree_dir: Option<String>,

    /// Explicit list of `.env*` files to hydrate from the primary worktree.
    #[serde(default)]
    pub env_files: Option<Vec<String>>,

    /// Managed port variables and their default base ports.
    #[serde(default)]
    pub ports: BTreeMap<String, u16>,

    /// Files or directories to symlink from the primary worktree.
    #[serde(default)]
    pub symlinks: Vec<String>,

    /// Append/update `WT_DECK_SLOT` and `WT_DECK_BRANCH` in hydrated env files.
    #[serde(default)]
    pub inject_metadata: bool,

    /// Optional shell command executed inside each spawned worktree.
    #[serde(default)]
    pub post_spawn: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ScanReport {
    pub env_files: Vec<String>,
    pub detected_ports: BTreeMap<String, u16>,
    pub detected_urls: Vec<(String, String)>,
}

impl Config {
    /// Load `.wt-deck.toml` from the primary worktree, falling back to zero-config defaults.
    pub fn load(primary_worktree: &Path) -> Result<Self> {
        let path = primary_worktree.join(CONFIG_FILE_NAME);
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let config: Config =
            toml::from_str(&raw).with_context(|| format!("failed to parse {}", path.display()))?;
        Ok(config)
    }

    /// Resolve the parent directory under which worktrees are created.
    pub fn resolve_worktree_root(&self, repo: &RepoContext, cli_dir: Option<&Path>) -> PathBuf {
        if let Some(dir) = cli_dir {
            let abs = if dir.is_absolute() {
                dir.to_path_buf()
            } else {
                repo.cwd.join(dir)
            };
            return git::canonical_clean(&abs);
        }

        if let Some(configured) = self.worktree_dir.as_deref() {
            let p = Path::new(configured);
            let abs = if p.is_absolute() {
                p.to_path_buf()
            } else {
                repo.primary_worktree.join(p)
            };
            return git::canonical_clean(&abs);
        }

        let parent = repo
            .primary_worktree
            .parent()
            .unwrap_or(&repo.primary_worktree);
        git::canonical_clean(&parent.join(format!("{}-wt", repo.repo_name)))
    }

    /// Resolve which `.env*` files (relative to `primary_worktree`) should be hydrated.
    pub fn resolve_env_files(&self, primary_worktree: &Path) -> Result<Vec<PathBuf>> {
        if let Some(explicit) = &self.env_files {
            let mut files = Vec::new();
            for entry in explicit {
                let rel = PathBuf::from(entry);
                if primary_worktree.join(&rel).is_file() {
                    files.push(rel);
                }
            }
            return Ok(files);
        }

        discover_auto_env_files(primary_worktree)
    }

    /// Full set of port variable names managed by this configuration.
    pub fn managed_port_keys(&self) -> BTreeSet<String> {
        let mut keys: BTreeSet<String> =
            DEFAULT_PORT_KEYS.iter().map(|k| (*k).to_string()).collect();
        for key in self.ports.keys() {
            keys.insert(key.clone());
        }
        keys
    }

    /// Discover base port assignments from `.wt-deck.toml` and source `.env*` files.
    /// Falls back to `PORT = 3000` if no port variables are present.
    pub fn discover_base_ports(
        &self,
        primary_worktree: &Path,
        env_files: &[PathBuf],
    ) -> Result<BTreeMap<String, u16>> {
        let managed = self.managed_port_keys();
        let mut base_ports = self.ports.clone();

        for rel in env_files {
            let full = primary_worktree.join(rel);
            if !full.is_file() {
                continue;
            }
            let content = fs::read_to_string(&full)
                .with_context(|| format!("failed to read {}", full.display()))?;
            for (key, value) in extract_env_entries(&content) {
                if managed.contains(&key) {
                    if let Ok(port) = value.trim().parse::<u16>() {
                        if port > 0 {
                            base_ports.insert(key, port);
                        }
                    }
                }
            }
        }

        if base_ports.is_empty() {
            base_ports.insert("PORT".to_string(), DEFAULT_BASE_PORT);
        }

        Ok(base_ports)
    }
}

/// Auto-discover untracked/gitignored `.env*` files in the primary worktree root.
pub fn discover_auto_env_files(primary_worktree: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let entries = fs::read_dir(primary_worktree)
        .with_context(|| format!("failed to list {}", primary_worktree.display()))?;

    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        if !is_candidate_env_name(&name) {
            continue;
        }
        let rel = PathBuf::from(&name);
        // Copy gitignored / untracked env files so we never dirty git-tracked template files
        if !git::is_file_tracked(primary_worktree, &rel) {
            found.push(rel);
        }
    }

    found.sort_by_key(|p| env_file_priority(p));
    Ok(found)
}

/// Scan repository for `.env*` files, port keys, and localhost URLs and build a commented `.wt-deck.toml`.
pub fn scan_and_render_init_toml(primary_worktree: &Path) -> Result<(String, ScanReport)> {
    let mut env_files = Vec::new();
    let mut template_files = Vec::new();

    for entry in fs::read_dir(primary_worktree)
        .with_context(|| format!("failed to scan {}", primary_worktree.display()))?
    {
        let entry = entry?;
        if !entry.path().is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(|s| s.to_string()) else {
            continue;
        };
        if !name.starts_with(".env") {
            continue;
        }
        if is_template_env_name(&name) {
            template_files.push(name);
        } else {
            env_files.push(name);
        }
    }

    env_files.sort_by_key(|name| env_file_priority(Path::new(name)));
    template_files.sort();

    let scan_sources: Vec<&String> = if !env_files.is_empty() {
        env_files.iter().collect()
    } else {
        template_files.iter().collect()
    };

    let mut detected_ports: BTreeMap<String, u16> = BTreeMap::new();
    let mut detected_urls: Vec<(String, String)> = Vec::new();
    let mut seen_url_keys: BTreeSet<String> = BTreeSet::new();

    for file_name in &scan_sources {
        let full = primary_worktree.join(file_name);
        let Ok(content) = fs::read_to_string(&full) else {
            continue;
        };
        for (key, value) in extract_env_entries(&content) {
            if is_probable_port_key(&key) {
                if let Ok(port) = value.trim().parse::<u16>() {
                    if port > 0 {
                        detected_ports.entry(key.clone()).or_insert(port);
                    }
                }
            }
            let lower_val = value.to_ascii_lowercase();
            let is_interesting_url = matches!(
                key.as_str(),
                "NEXT_PUBLIC_APP_URL" | "DATABASE_URL" | "APP_URL" | "API_URL" | "VITE_API_URL"
            ) || lower_val.contains("localhost:")
                || lower_val.contains("127.0.0.1:");

            if is_interesting_url && seen_url_keys.insert(key.clone()) {
                detected_urls.push((key, value));
            }
        }
    }

    if detected_ports.is_empty() {
        detected_ports.insert("PORT".to_string(), DEFAULT_BASE_PORT);
    }

    let mut out = String::new();
    out.push_str("# wt-deck configuration — https://github.com/hatimbenayad/wt-deck\n");
    out.push_str("# Generated by `wt-deck init`. Edit freely; all keys are optional.\n\n");

    out.push_str("# Parent directory for spawned worktrees (relative to repo root or absolute).\n");
    out.push_str("# Default: \"../<repo-name>-wt\"\n");
    out.push_str("# worktree_dir = \"../my-repo-wt\"\n\n");

    out.push_str("# .env* files copied and hydrated from the primary worktree.\n");
    if env_files.is_empty() {
        out.push_str(
            "# No local .env* files found yet; auto-discovery will pick them up once created.\n",
        );
        out.push_str("# env_files = [\".env\", \".env.local\", \".env.development\"]\n\n");
    } else {
        let quoted: Vec<String> = env_files
            .iter()
            .map(|f| format!("\"{}\"", escape_toml_str(f)))
            .collect();
        out.push_str(&format!("env_files = [{}]\n\n", quoted.join(", ")));
    }

    out.push_str(
        "# Files or directories to symlink from the primary worktree into each worktree.\n",
    );
    out.push_str("# symlinks = [\"node_modules\"]\n\n");

    out.push_str("# Append WT_DECK_SLOT and WT_DECK_BRANCH into hydrated .env* files.\n");
    out.push_str("inject_metadata = false\n\n");

    out.push_str("# Optional shell command executed inside each spawned worktree.\n");
    out.push_str("# post_spawn = \"npm install --prefer-offline\"\n\n");

    out.push_str("# Managed port variables and their base ports.\n");
    out.push_str("# Worktree slot N allocates (base_port + N) and rewrites matching localhost:<base_port> URLs.\n");
    out.push_str("[ports]\n");
    for (key, port) in &detected_ports {
        out.push_str(&format!("{key} = {port}\n"));
    }

    if !detected_urls.is_empty() {
        out.push_str("\n# Detected URL variables in your .env* files (rewritten automatically when their port is managed above):\n");
        for (key, val) in &detected_urls {
            out.push_str(&format!("#   {key} = {val}\n"));
        }
    }

    let report = ScanReport {
        env_files,
        detected_ports,
        detected_urls,
    };

    Ok((out, report))
}

fn is_candidate_env_name(name: &str) -> bool {
    (name == ".env" || name.starts_with(".env.")) && !is_template_env_name(name)
}

fn is_template_env_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    TEMPLATE_SUFFIXES.iter().any(|s| lower.ends_with(s))
}

fn is_probable_port_key(key: &str) -> bool {
    DEFAULT_PORT_KEYS.contains(&key) || key.ends_with("_PORT")
}

fn env_file_priority(path: &Path) -> (u8, String) {
    let name = path.to_string_lossy().into_owned();
    let rank = match name.as_str() {
        ".env" => 0,
        ".env.local" => 1,
        ".env.development" => 2,
        ".env.development.local" => 3,
        _ => 4,
    };
    (rank, name)
}

fn escape_toml_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn scans_env_files_and_generates_valid_toml() {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join(".env"),
            "PORT=3000\nAPI_PORT=8080\nNEXT_PUBLIC_APP_URL=http://localhost:3000\nDATABASE_URL=postgres://localhost:5432/app\n",
        )
        .unwrap();
        fs::write(dir.path().join(".env.example"), "PORT=9999\n").unwrap();

        let (toml_str, report) = scan_and_render_init_toml(dir.path()).unwrap();
        assert_eq!(report.env_files, vec![".env".to_string()]);
        assert_eq!(report.detected_ports.get("PORT"), Some(&3000));
        assert_eq!(report.detected_ports.get("API_PORT"), Some(&8080));
        assert_eq!(report.detected_urls.len(), 2);

        let parsed: Config = toml::from_str(&toml_str).unwrap();
        assert_eq!(parsed.ports.get("PORT"), Some(&3000));
        assert_eq!(parsed.ports.get("API_PORT"), Some(&8080));
        assert_eq!(parsed.env_files, Some(vec![".env".to_string()]));
        assert!(!parsed.inject_metadata);
    }
}
