use anyhow::{anyhow, bail, Context, Result};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct RepoContext {
    pub cwd: PathBuf,
    pub git_common_dir: PathBuf,
    pub primary_worktree: PathBuf,
    pub repo_name: String,
}

#[derive(Debug, Clone)]
pub struct GitWorktree {
    pub path: PathBuf,
    pub head: Option<String>,
    pub branch: Option<String>,
    pub bare: bool,
    pub detached: bool,
    pub prunable: bool,
    pub is_primary: bool,
}

/// Discover repository metadata from any working directory (primary repo or child worktree).
pub fn discover_repo(cwd: &Path) -> Result<RepoContext> {
    let common_raw = run_git_capture(cwd, &["rev-parse", "--git-common-dir"])
        .context("not inside a git repository (run wt-deck inside a git repo or worktree)")?;

    let common_candidate = PathBuf::from(common_raw.trim());
    let common_abs = if common_candidate.is_absolute() {
        common_candidate
    } else {
        cwd.join(common_candidate)
    };
    let git_common_dir = canonical_clean(&common_abs);

    let worktrees = list_worktrees(cwd)?;
    let primary_worktree = worktrees
        .first()
        .map(|wt| wt.path.clone())
        .or_else(|| git_common_dir.parent().map(canonical_clean))
        .ok_or_else(|| anyhow!("unable to determine primary worktree root"))?;

    let repo_name = primary_worktree
        .file_name()
        .and_then(|n| n.to_str())
        .map(|s| s.to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "repo".to_string());

    Ok(RepoContext {
        cwd: canonical_clean(cwd),
        git_common_dir,
        primary_worktree,
        repo_name,
    })
}

/// List all active worktrees via `git worktree list --porcelain`.
pub fn list_worktrees(dir: &Path) -> Result<Vec<GitWorktree>> {
    let output = run_git_capture(dir, &["worktree", "list", "--porcelain"])?;
    Ok(parse_worktree_porcelain(&output))
}

/// Parse the stdout of `git worktree list --porcelain`.
pub fn parse_worktree_porcelain(output: &str) -> Vec<GitWorktree> {
    let mut result = Vec::new();
    let mut current: Option<GitWorktree> = None;

    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.is_empty() {
            if let Some(wt) = current.take() {
                result.push(wt);
            }
            continue;
        }

        if let Some(path_str) = line.strip_prefix("worktree ") {
            if let Some(wt) = current.take() {
                result.push(wt);
            }
            let is_primary = result.is_empty();
            current = Some(GitWorktree {
                path: canonical_clean(Path::new(path_str)),
                head: None,
                branch: None,
                bare: false,
                detached: false,
                prunable: false,
                is_primary,
            });
        } else if let Some(wt) = current.as_mut() {
            if let Some(head) = line.strip_prefix("HEAD ") {
                wt.head = Some(head.to_string());
            } else if let Some(branch_ref) = line.strip_prefix("branch ") {
                let short = branch_ref
                    .strip_prefix("refs/heads/")
                    .unwrap_or(branch_ref)
                    .to_string();
                wt.branch = Some(short);
            } else if line == "bare" {
                wt.bare = true;
            } else if line == "detached" {
                wt.detached = true;
            } else if line.starts_with("prunable") {
                wt.prunable = true;
            }
        }
    }

    if let Some(wt) = current.take() {
        result.push(wt);
    }

    result
}

/// Returns true if HEAD points to a valid commit.
pub fn has_commits(dir: &Path) -> Result<bool> {
    run_git_status(dir, &["rev-parse", "--verify", "--quiet", "HEAD"])
}

/// Returns true if local branch `refs/heads/<branch>` exists.
pub fn branch_exists_local(dir: &Path, branch: &str) -> Result<bool> {
    let ref_name = format!("refs/heads/{branch}");
    run_git_status(dir, &["show-ref", "--verify", "--quiet", &ref_name])
}

/// Returns true if remote branch `refs/remotes/origin/<branch>` exists.
pub fn branch_exists_remote_origin(dir: &Path, branch: &str) -> Result<bool> {
    let ref_name = format!("refs/remotes/origin/{branch}");
    run_git_status(dir, &["show-ref", "--verify", "--quiet", &ref_name])
}

/// Create a new worktree for `branch` at `target_path`.
pub fn worktree_add(
    primary_dir: &Path,
    target_path: &Path,
    branch: &str,
    from: Option<&str>,
) -> Result<()> {
    if let Some(parent) = target_path.parent() {
        std::fs::create_dir_all(parent).with_context(|| {
            format!(
                "failed to create worktree parent directory {}",
                parent.display()
            )
        })?;
    }

    let target_str = target_path
        .to_str()
        .ok_or_else(|| anyhow!("target path is not valid UTF-8: {}", target_path.display()))?;

    let local_exists = branch_exists_local(primary_dir, branch)?;
    if local_exists {
        run_git_capture(primary_dir, &["worktree", "add", target_str, branch])
            .with_context(|| format!("failed to add worktree for existing branch '{branch}'"))?;
        return Ok(());
    }

    if from.is_none() && branch_exists_remote_origin(primary_dir, branch)? {
        let remote_ref = format!("origin/{branch}");
        run_git_capture(
            primary_dir,
            &[
                "worktree",
                "add",
                "--track",
                "-b",
                branch,
                target_str,
                &remote_ref,
            ],
        )
        .with_context(|| format!("failed to add worktree tracking '{remote_ref}'"))?;
        return Ok(());
    }

    let base_ref = from.unwrap_or("HEAD");
    run_git_capture(
        primary_dir,
        &["worktree", "add", "-b", branch, target_str, base_ref],
    )
    .with_context(|| {
        format!("failed to create worktree for branch '{branch}' from '{base_ref}'")
    })?;

    Ok(())
}

/// Remove a worktree via `git worktree remove`.
pub fn worktree_remove(primary_dir: &Path, target_path: &Path, force: bool) -> Result<()> {
    let target_str = target_path
        .to_str()
        .ok_or_else(|| anyhow!("target path is not valid UTF-8: {}", target_path.display()))?;

    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(target_str);

    run_git_capture(primary_dir, &args)
        .with_context(|| format!("failed to remove worktree at {}", target_path.display()))?;
    Ok(())
}

/// Run `git worktree prune`.
pub fn worktree_prune(primary_dir: &Path) -> Result<()> {
    run_git_capture(primary_dir, &["worktree", "prune"])
        .context("failed to prune stale git worktree entries")?;
    Ok(())
}

/// Delete a local branch via `git branch -d` (or `-D` when `force` is true).
pub fn delete_branch(primary_dir: &Path, branch: &str, force: bool) -> Result<()> {
    let flag = if force { "-D" } else { "-d" };
    run_git_capture(primary_dir, &["branch", flag, branch])
        .with_context(|| format!("failed to delete local branch '{branch}'"))?;
    Ok(())
}

/// Returns true if the worktree has uncommitted changes (staged, unstaged, or untracked).
pub fn is_dirty(worktree_path: &Path) -> Result<bool> {
    if !worktree_path.exists() {
        return Ok(false);
    }
    let output = run_git_capture(worktree_path, &["status", "--porcelain"])?;
    Ok(!output.trim().is_empty())
}

/// Returns true if `rel_path` is tracked in git's index for `repo_dir`.
pub fn is_file_tracked(repo_dir: &Path, rel_path: &Path) -> bool {
    let Some(rel_str) = rel_path.to_str() else {
        return false;
    };
    run_git_status(repo_dir, &["ls-files", "--error-unmatch", "--", rel_str]).unwrap_or(false)
}

/// Detect the repository's default integration branch for `--merged` checks.
pub fn detect_default_branch(primary_dir: &Path, worktrees: &[GitWorktree]) -> Result<String> {
    // 1. origin/HEAD symbolic ref (e.g. origin/develop or origin/main)
    if let Ok(sym) = run_git_capture(
        primary_dir,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    ) {
        let sym = sym.trim();
        if let Some(short) = sym.strip_prefix("origin/") {
            if branch_exists_local(primary_dir, short).unwrap_or(false) {
                return Ok(short.to_string());
            }
            return Ok(sym.to_string());
        }
    }

    // 2. Common default branch names locally
    for candidate in ["develop", "main", "master"] {
        if branch_exists_local(primary_dir, candidate).unwrap_or(false) {
            return Ok(candidate.to_string());
        }
    }

    // 3. Primary worktree's current branch
    if let Some(primary_branch) = worktrees.first().and_then(|wt| wt.branch.clone()) {
        return Ok(primary_branch);
    }

    bail!("unable to determine repository default branch")
}

/// Returns true if `branch` is merged into `base_ref` (ancestor check).
pub fn is_branch_merged(primary_dir: &Path, branch: &str, base_ref: &str) -> Result<bool> {
    let branch_ref = format!("refs/heads/{branch}");
    run_git_status(
        primary_dir,
        &["merge-base", "--is-ancestor", &branch_ref, base_ref],
    )
}

/// Sanitize a git branch name into a clean, cross-platform single directory name.
pub fn sanitize_branch_name(branch: &str) -> Result<String> {
    let mut out = String::with_capacity(branch.len());
    let mut prev_dash = false;

    for ch in branch.chars() {
        let is_safe = ch.is_ascii_alphanumeric() || ch == '_' || ch == '.' || ch == '-';
        if is_safe {
            if ch == '-' {
                if !prev_dash {
                    out.push('-');
                    prev_dash = true;
                }
            } else {
                out.push(ch);
                prev_dash = false;
            }
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }

    let trimmed = out.trim_matches(|c| c == '-' || c == '.');
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        bail!("branch name '{branch}' cannot be converted to a valid directory name");
    }

    let upper = trimmed.to_ascii_uppercase();
    let is_windows_reserved = matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    if is_windows_reserved {
        return Ok(format!("wt-{trimmed}"));
    }

    Ok(trimmed.to_string())
}

/// Canonicalize a path if it exists and strip Windows verbatim `\\?\` prefix.
pub fn canonical_clean(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| lexically_clean(path));
    strip_verbatim_prefix(&resolved)
}

/// Normalize a path into a canonical comparison key across Windows/Unix path formats.
pub fn normalize_path_key(path: &Path) -> String {
    let clean = canonical_clean(path);
    let mut s = clean.to_string_lossy().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') && !s.ends_with(":/") {
        s.pop();
    }
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

/// Compute a clean relative path string (using `/`) from `base` to `target`.
pub fn relative_display_path(base: &Path, target: &Path) -> String {
    let base_clean = canonical_clean(base);
    let target_clean = canonical_clean(target);

    if normalize_path_key(&base_clean) == normalize_path_key(&target_clean) {
        return ".".to_string();
    }

    let base_comps: Vec<Component<'_>> = base_clean.components().collect();
    let target_comps: Vec<Component<'_>> = target_clean.components().collect();

    // Ensure matching root/prefix on Windows (e.g. different drives)
    let mut common = 0;
    while common < base_comps.len() && common < target_comps.len() {
        let a = base_comps[common].as_os_str().to_string_lossy();
        let b = target_comps[common].as_os_str().to_string_lossy();
        let eq = if cfg!(windows) {
            a.eq_ignore_ascii_case(&b)
        } else {
            a == b
        };
        if eq {
            common += 1;
        } else {
            break;
        }
    }

    if common == 0 {
        return target_clean.to_string_lossy().replace('\\', "/");
    }

    let mut parts: Vec<String> = Vec::new();
    for _ in common..base_comps.len() {
        parts.push("..".to_string());
    }
    for comp in &target_comps[common..] {
        parts.push(comp.as_os_str().to_string_lossy().into_owned());
    }

    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

fn lexically_clean(path: &Path) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => stack.push(comp),
            },
            _ => stack.push(comp),
        }
    }
    stack.into_iter().collect()
}

fn run_git_capture(dir: &Path, args: &[&str]) -> Result<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .with_context(|| format!("failed to invoke `git {}`", args.join(" ")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        bail!("git {} failed: {}", args.join(" "), detail);
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn run_git_status(dir: &Path, args: &[&str]) -> Result<bool> {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .with_context(|| format!("failed to invoke `git {}`", args.join(" ")))?;
    Ok(status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_branch_names() {
        assert_eq!(sanitize_branch_name("feat/auth").unwrap(), "feat-auth");
        assert_eq!(
            sanitize_branch_name("fix/issue_123/login").unwrap(),
            "fix-issue_123-login"
        );
        assert_eq!(
            sanitize_branch_name("feat///weird  name").unwrap(),
            "feat-weird-name"
        );
        assert_eq!(sanitize_branch_name("CON").unwrap(), "wt-CON");
        assert!(sanitize_branch_name("///").is_err());
    }

    #[test]
    fn parses_worktree_porcelain() {
        let raw = "\
worktree /repo/main
HEAD 1111111111111111111111111111111111111111
branch refs/heads/develop

worktree /repo/main-wt/feat-auth
HEAD 2222222222222222222222222222222222222222
branch refs/heads/feat/auth

worktree /repo/main-wt/detached
HEAD 3333333333333333333333333333333333333333
detached
";
        let wts = parse_worktree_porcelain(raw);
        assert_eq!(wts.len(), 3);
        assert!(wts[0].is_primary);
        assert_eq!(wts[0].branch.as_deref(), Some("develop"));
        assert!(!wts[1].is_primary);
        assert_eq!(wts[1].branch.as_deref(), Some("feat/auth"));
        assert!(wts[2].detached);
        assert_eq!(wts[2].branch, None);
    }
}
