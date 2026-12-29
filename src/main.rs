mod cli;
mod config;
mod display;
mod env_sync;
mod git;
mod ports;
mod state;

use anyhow::{bail, Context, Result};
use clap::Parser;
use cli::{CleanArgs, Cli, Command, InitArgs, LsArgs, SpawnArgs, SyncArgs};
use config::{Config, CONFIG_FILE_NAME};
use display::{LsRow, SpawnRow};
use env_sync::HydrateOptions;
use git::GitWorktree;
use state::{State, WorktreeRecord};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::process::{Command as ProcessCommand, ExitCode};

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            display::print_error(&format!("{err:#}"));
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Spawn(args) => cmd_spawn(args),
        Command::Ls(args) => cmd_ls(args),
        Command::Clean(args) => cmd_clean(args),
        Command::Sync(args) => cmd_sync(args),
        Command::Init(args) => cmd_init(args),
    }
}

fn cmd_spawn(args: SpawnArgs) -> Result<()> {
    let cwd = std::env::current_dir().context("failed to read current working directory")?;
    let repo = git::discover_repo(&cwd)?;

    if !git::has_commits(&repo.primary_worktree)? {
        bail!("repository has no commits yet; create an initial commit before spawning worktrees");
    }

    // Reject duplicate branch arguments upfront
    let mut seen_args = HashSet::new();
    for branch in &args.branches {
        if !seen_args.insert(branch.as_str()) {
            bail!("duplicate branch argument '{branch}'");
        }
    }

    let config = Config::load(&repo.primary_worktree)?;
    let worktree_root = config.resolve_worktree_root(&repo, args.dir.as_deref());
    let env_files = config.resolve_env_files(&repo.primary_worktree)?;
    let base_ports = config.discover_base_ports(&repo.primary_worktree, &env_files)?;
    let managed_port_keys = config.managed_port_keys();

    let mut active_worktrees = git::list_worktrees(&repo.primary_worktree)?;
    let mut state = State::load(&repo.git_common_dir)?;
    state.reconcile(&active_worktrees);

    let hook_cmd = args.exec.as_deref().or(config.post_spawn.as_deref());
    let mut rows = Vec::with_capacity(args.branches.len());

    for (idx, branch) in args.branches.iter().enumerate() {
        // Guard: branch already checked out in an active worktree
        if let Some(existing) = active_worktrees
            .iter()
            .find(|wt| wt.branch.as_deref() == Some(branch.as_str()))
        {
            bail!(
                "branch '{branch}' is already checked out at {}",
                git::relative_display_path(&repo.cwd, &existing.path)
            );
        }

        let dir_name = git::sanitize_branch_name(branch)?;
        let target_path = worktree_root.join(&dir_name);
        if target_path.exists() {
            bail!(
                "target directory already exists: {} (remove it or pass --dir)",
                target_path.display()
            );
        }

        let requested_offset = args
            .port_offset
            .map(|start| {
                start
                    .checked_add(idx as u16)
                    .ok_or_else(|| anyhow::anyhow!("--port-offset overflow for branch '{branch}'"))
            })
            .transpose()?;

        let used_slots = state.used_slots();
        let occupied_ports = state.allocated_ports();
        let alloc =
            ports::allocate_slot(&base_ports, &used_slots, &occupied_ports, requested_offset)?;

        git::worktree_add(
            &repo.primary_worktree,
            &target_path,
            branch,
            args.from.as_deref(),
        )?;

        let canonical_target = git::canonical_clean(&target_path);

        if !args.no_env {
            let hydrate_opts = HydrateOptions {
                managed_port_keys: managed_port_keys.clone(),
                port_offset: alloc.port_offset,
                allocated_ports: alloc.ports.clone(),
                port_rewrite_map: alloc.port_rewrite_map(),
                inject_metadata: config.inject_metadata,
                slot: alloc.slot,
                branch: branch.clone(),
            };
            let stats = env_sync::hydrate_worktree(
                &repo.primary_worktree,
                &canonical_target,
                &env_files,
                &config.symlinks,
                &hydrate_opts,
            )?;
            for warning in stats.warnings {
                display::print_warn(&warning);
            }
        }

        let record = WorktreeRecord {
            branch: branch.clone(),
            path: canonical_target.clone(),
            slot: alloc.slot,
            port_offset: alloc.port_offset,
            base_ports: alloc.base_ports.clone(),
            ports: alloc.ports.clone(),
            created_at: state::utc_now_iso8601(),
        };
        state.worktrees.insert(branch.clone(), record);
        state.save(&repo.git_common_dir)?;

        // Keep in-memory list updated for subsequent branches in the same batch
        active_worktrees.push(GitWorktree {
            path: canonical_target.clone(),
            head: None,
            branch: Some(branch.clone()),
            bare: false,
            detached: false,
            prunable: false,
            is_primary: false,
        });

        if let Some(cmd) = hook_cmd {
            run_post_spawn_hook(cmd, &canonical_target, branch, alloc.slot, &alloc.ports)?;
        }

        rows.push(SpawnRow {
            branch: branch.clone(),
            path: git::relative_display_path(&repo.cwd, &canonical_target),
            ports: alloc.ports.clone(),
            preview_url: alloc.preview_url().unwrap_or_else(|| "-".to_string()),
        });
    }

    display::print_spawn_table(&rows);
    Ok(())
}

fn cmd_ls(args: LsArgs) -> Result<()> {
    let cwd = std::env::current_dir().context("failed to read current working directory")?;
    let repo = git::discover_repo(&cwd)?;
    let config = Config::load(&repo.primary_worktree)?;
    let env_files = config.resolve_env_files(&repo.primary_worktree)?;
    let primary_base_ports = config.discover_base_ports(&repo.primary_worktree, &env_files)?;

    let worktrees = git::list_worktrees(&repo.primary_worktree)?;
    let state = State::load(&repo.git_common_dir)?;

    // Probe git dirty status and live TCP port liveness concurrently across worktrees
    let rows: Vec<LsRow> = std::thread::scope(|scope| {
        let handles: Vec<_> = worktrees
            .iter()
            .map(|wt| {
                let record = wt
                    .branch
                    .as_deref()
                    .and_then(|b| state.worktrees.get(b))
                    .or_else(|| state.find_by_path(&wt.path))
                    .cloned();
                let primary_ports = if wt.is_primary {
                    primary_base_ports.clone()
                } else {
                    BTreeMap::new()
                };
                let cwd_ref = &repo.cwd;

                scope.spawn(move || {
                    let branch = wt.branch.clone().unwrap_or_else(|| {
                        if wt.bare {
                            "(bare)".to_string()
                        } else {
                            "(detached)".to_string()
                        }
                    });

                    let (slot, ports_map) = if let Some(rec) = record {
                        (Some(rec.slot), rec.ports)
                    } else if wt.is_primary {
                        (None, primary_ports)
                    } else {
                        (None, BTreeMap::new())
                    };

                    let mut active_ports = Vec::new();
                    for &port in ports_map.values() {
                        if !active_ports.contains(&port) && ports::is_port_listening(port) {
                            active_ports.push(port);
                        }
                    }

                    let port_status = if ports_map.is_empty() {
                        "-".to_string()
                    } else if !active_ports.is_empty() {
                        "UP".to_string()
                    } else {
                        "IDLE".to_string()
                    };

                    let dirty = git::is_dirty(&wt.path).unwrap_or(false);
                    let git_status = if dirty { "dirty" } else { "clean" }.to_string();
                    let preview_url = ports::preview_url_from_ports(&ports_map);

                    LsRow {
                        branch,
                        path: wt.path.to_string_lossy().replace('\\', "/"),
                        relative_path: git::relative_display_path(cwd_ref, &wt.path),
                        is_primary: wt.is_primary,
                        slot,
                        ports: ports_map,
                        port_status,
                        active_ports,
                        dirty,
                        git_status,
                        preview_url,
                    }
                })
            })
            .collect();

        handles
            .into_iter()
            .map(|h| h.join().expect("worktree probe thread panicked"))
            .collect()
    });

    if args.json {
        display::print_ls_json(&rows)?;
    } else {
        display::print_ls_table(&rows);
    }

    Ok(())
}

fn cmd_clean(args: CleanArgs) -> Result<()> {
    if args.branches.is_empty() && !args.merged && !args.all {
        bail!("specify one or more branch names, or pass --merged / --all");
    }

    let cwd = std::env::current_dir().context("failed to read current working directory")?;
    let repo = git::discover_repo(&cwd)?;
    let config = Config::load(&repo.primary_worktree)?;
    let worktrees = git::list_worktrees(&repo.primary_worktree)?;
    let mut state = State::load(&repo.git_common_dir)?;

    let mut targets: Vec<GitWorktree> = Vec::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut errors: Vec<String> = Vec::new();

    let mut push_target = |wt: &GitWorktree| {
        let key = git::normalize_path_key(&wt.path);
        if seen_paths.insert(key) {
            targets.push(wt.clone());
        }
    };

    if args.all {
        for wt in worktrees.iter().filter(|w| !w.is_primary) {
            push_target(wt);
        }
    }

    if args.merged {
        let default_branch = git::detect_default_branch(&repo.primary_worktree, &worktrees)?;
        let default_short = default_branch
            .strip_prefix("origin/")
            .unwrap_or(&default_branch);
        for wt in worktrees.iter().filter(|w| !w.is_primary) {
            if let Some(branch) = wt.branch.as_deref() {
                if branch == default_short {
                    continue;
                }
                if git::is_branch_merged(&repo.primary_worktree, branch, &default_branch)? {
                    push_target(wt);
                }
            }
        }
    }

    for needle in &args.branches {
        match find_worktree_by_selector(&worktrees, needle) {
            Some(wt) if wt.is_primary => {
                errors.push(format!("cannot remove primary worktree '{needle}'"));
            }
            Some(wt) => push_target(wt),
            None => {
                errors.push(format!("no active worktree matched '{needle}'"));
            }
        }
    }

    if targets.is_empty() {
        if !errors.is_empty() {
            bail!("{}", errors.join("; "));
        }
        display::print_info("No matching worktrees to clean.");
        return Ok(());
    }

    // Avoid self-locking the directory on Windows if invoked from inside a target worktree
    let cwd_key = git::normalize_path_key(&repo.cwd);
    let inside_target = targets.iter().any(|wt| {
        let wt_key = git::normalize_path_key(&wt.path);
        cwd_key == wt_key || cwd_key.starts_with(&format!("{wt_key}/"))
    });
    if inside_target {
        let _ = std::env::set_current_dir(&repo.primary_worktree);
    }

    let mut removed_count = 0usize;
    let mut released_slots = 0usize;

    for wt in &targets {
        let label = wt
            .branch
            .clone()
            .unwrap_or_else(|| git::relative_display_path(&repo.cwd, &wt.path));

        if wt.prunable || !wt.path.exists() {
            // Directory already deleted externally; `git worktree prune` below will clean metadata
            removed_count += 1;
        } else {
            if !args.force && git::is_dirty(&wt.path)? {
                let msg = format!(
                    "refusing to remove dirty worktree '{label}' (pass --force to override)"
                );
                display::print_warn(&msg);
                errors.push(msg);
                continue;
            }

            env_sync::cleanup_worktree_symlinks(&wt.path, &config.symlinks);
            git::worktree_remove(&repo.primary_worktree, &wt.path, args.force)?;
            removed_count += 1;
        }

        let removed_rec = wt
            .branch
            .as_deref()
            .and_then(|b| state.worktrees.remove(b))
            .or_else(|| state.remove_by_path(&wt.path));

        if removed_rec.is_some() {
            released_slots += 1;
        }

        let mut detail = format!("Removed worktree '{label}'");
        if let Some(rec) = removed_rec {
            detail.push_str(&format!(" (released slot #{})", rec.slot));
        }

        if args.delete_branch {
            if let Some(branch) = wt.branch.as_deref() {
                match git::delete_branch(&repo.primary_worktree, branch, args.force) {
                    Ok(()) => detail.push_str(&format!(" and deleted branch '{branch}'")),
                    Err(err) => {
                        let msg = format!("{err:#}");
                        display::print_warn(&msg);
                        errors.push(msg);
                    }
                }
            }
        }

        display::print_success(&detail);
    }

    git::worktree_prune(&repo.primary_worktree)?;
    let remaining = git::list_worktrees(&repo.primary_worktree)?;
    state.reconcile(&remaining);
    state.save(&repo.git_common_dir)?;

    if removed_count > 0 {
        let wt_word = if removed_count == 1 {
            "worktree"
        } else {
            "worktrees"
        };
        let slot_word = if released_slots == 1 { "slot" } else { "slots" };
        display::print_info(&format!(
            "Cleaned {removed_count} {wt_word}, released {released_slots} port {slot_word}."
        ));
    }

    if !errors.is_empty() {
        bail!("completed with {} issue(s)", errors.len());
    }

    Ok(())
}

fn cmd_sync(args: SyncArgs) -> Result<()> {
    let cwd = std::env::current_dir().context("failed to read current working directory")?;
    let repo = git::discover_repo(&cwd)?;
    let config = Config::load(&repo.primary_worktree)?;
    let env_files = config.resolve_env_files(&repo.primary_worktree)?;
    let base_ports = config.discover_base_ports(&repo.primary_worktree, &env_files)?;
    let managed_port_keys = config.managed_port_keys();

    let worktrees = git::list_worktrees(&repo.primary_worktree)?;
    let mut state = State::load(&repo.git_common_dir)?;
    state.reconcile(&worktrees);

    let targets: Vec<&GitWorktree> = if let Some(selector) = args.branch.as_deref() {
        let wt = find_worktree_by_selector(&worktrees, selector)
            .ok_or_else(|| anyhow::anyhow!("no active worktree matched '{selector}'"))?;
        if wt.is_primary {
            bail!("'{selector}' is the primary worktree; sync targets secondary worktrees");
        }
        vec![wt]
    } else {
        worktrees.iter().filter(|w| !w.is_primary).collect()
    };

    if targets.is_empty() {
        display::print_info("No secondary worktrees to sync.");
        return Ok(());
    }

    for wt in targets {
        let branch = wt.branch.clone().unwrap_or_else(|| {
            wt.path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("detached")
                .to_string()
        });

        let existing = state
            .worktrees
            .get(&branch)
            .or_else(|| state.find_by_path(&wt.path))
            .cloned();

        let (slot, port_offset, allocated_ports, created_at) = if let Some(rec) = existing {
            let shifted = ports::compute_ports_for_offset(&base_ports, rec.port_offset)?;
            (rec.slot, rec.port_offset, shifted, rec.created_at)
        } else {
            let alloc = ports::allocate_slot(
                &base_ports,
                &state.used_slots(),
                &state.allocated_ports(),
                None,
            )?;
            (
                alloc.slot,
                alloc.port_offset,
                alloc.ports,
                state::utc_now_iso8601(),
            )
        };

        let mut port_rewrite_map = BTreeMap::new();
        for (key, &base) in &base_ports {
            if let Some(&shifted) = allocated_ports.get(key) {
                port_rewrite_map.insert(base, shifted);
            }
        }

        let hydrate_opts = HydrateOptions {
            managed_port_keys: managed_port_keys.clone(),
            port_offset,
            allocated_ports: allocated_ports.clone(),
            port_rewrite_map,
            inject_metadata: config.inject_metadata,
            slot,
            branch: branch.clone(),
        };

        let stats = env_sync::hydrate_worktree(
            &repo.primary_worktree,
            &wt.path,
            &env_files,
            &config.symlinks,
            &hydrate_opts,
        )?;
        for warning in stats.warnings {
            display::print_warn(&warning);
        }

        state.worktrees.insert(
            branch.clone(),
            WorktreeRecord {
                branch: branch.clone(),
                path: wt.path.clone(),
                slot,
                port_offset,
                base_ports: base_ports.clone(),
                ports: allocated_ports.clone(),
                created_at,
            },
        );

        display::print_success(&format!(
            "Synced '{branch}' ({} file(s), {})",
            stats.files_written,
            display::format_ports_inline(&allocated_ports)
        ));
    }

    state.save(&repo.git_common_dir)?;
    Ok(())
}

fn cmd_init(args: InitArgs) -> Result<()> {
    let cwd = std::env::current_dir().context("failed to read current working directory")?;
    let repo = git::discover_repo(&cwd)?;
    let target = repo.primary_worktree.join(CONFIG_FILE_NAME);

    if target.exists() && !args.force {
        bail!(
            "{} already exists (pass --force to overwrite)",
            git::relative_display_path(&repo.cwd, &target)
        );
    }

    let (rendered, report) = config::scan_and_render_init_toml(&repo.primary_worktree)?;
    std::fs::write(&target, rendered)
        .with_context(|| format!("failed to write {}", target.display()))?;

    display::print_success(&format!(
        "Created {}",
        git::relative_display_path(&repo.cwd, &target)
    ));
    if report.env_files.is_empty() {
        display::print_info("Env files: none found yet (auto-discovery enabled)");
    } else {
        display::print_info(&format!("Env files: {}", report.env_files.join(", ")));
    }
    display::print_info(&format!(
        "Managed ports: {}",
        display::format_ports_inline(&report.detected_ports)
    ));
    if !report.detected_urls.is_empty() {
        let keys: Vec<&str> = report
            .detected_urls
            .iter()
            .map(|(k, _)| k.as_str())
            .collect();
        display::print_info(&format!("Detected URL vars: {}", keys.join(", ")));
    }

    Ok(())
}

fn find_worktree_by_selector<'a>(
    worktrees: &'a [GitWorktree],
    selector: &str,
) -> Option<&'a GitWorktree> {
    // 1. Exact branch match
    if let Some(wt) = worktrees
        .iter()
        .find(|w| w.branch.as_deref() == Some(selector))
    {
        return Some(wt);
    }

    // 2. Folder name / sanitized branch name match
    let sanitized_selector = git::sanitize_branch_name(selector).ok();
    worktrees.iter().find(|w| {
        let folder = w.path.file_name().and_then(|n| n.to_str());
        if folder == Some(selector) {
            return true;
        }
        if let (Some(f), Some(san)) = (folder, sanitized_selector.as_deref()) {
            return f == san;
        }
        false
    })
}

fn run_post_spawn_hook(
    cmd: &str,
    worktree_path: &Path,
    branch: &str,
    slot: u16,
    ports: &BTreeMap<String, u16>,
) -> Result<()> {
    display::print_info(&format!("Running post-spawn hook in '{branch}': {cmd}"));

    let mut command = if cfg!(windows) {
        let mut c = ProcessCommand::new("cmd");
        c.args(["/C", cmd]);
        c
    } else {
        let mut c = ProcessCommand::new("sh");
        c.args(["-c", cmd]);
        c
    };

    command
        .current_dir(worktree_path)
        .env("WT_DECK_SLOT", slot.to_string())
        .env("WT_DECK_BRANCH", branch)
        .env("WT_DECK_PATH", worktree_path);

    for (key, port) in ports {
        command.env(key, port.to_string());
    }

    let status = command
        .status()
        .with_context(|| format!("failed to execute post-spawn hook '{cmd}'"))?;

    if !status.success() {
        bail!(
            "post-spawn hook failed in '{branch}' with exit code {}",
            status
                .code()
                .map(|c| c.to_string())
                .unwrap_or_else(|| "signal".to_string())
        );
    }

    Ok(())
}
