use clap::{Args, Parser, Subcommand};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "wt-deck",
    version,
    about = "Git worktree, port, and .env manager for running parallel coding agents",
    propagate_version = true
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Spawn one or more isolated git worktrees with hydrated .env files and non-colliding ports
    Spawn(SpawnArgs),

    /// List active worktrees with port allocations, live server status, and git state
    #[command(visible_alias = "list")]
    Ls(LsArgs),

    /// Remove worktrees, prune git metadata, and release allocated port slots
    Clean(CleanArgs),

    /// Re-sync .env* files from the primary worktree while preserving assigned ports
    Sync(SyncArgs),

    /// Scan repository for .env* files and port variables, then write .wt-deck.toml
    Init(InitArgs),
}

#[derive(Debug, Args)]
pub struct SpawnArgs {
    /// One or more branch names to spawn (e.g. feat/auth feat/billing)
    #[arg(required = true, num_args = 1..)]
    pub branches: Vec<String>,

    /// Base branch or ref when creating new branches (defaults to HEAD)
    #[arg(long, value_name = "REF")]
    pub from: Option<String>,

    /// Parent directory for spawned worktrees (default: ../<repo-name>-wt)
    #[arg(long, value_name = "ROOT")]
    pub dir: Option<PathBuf>,

    /// Explicit starting port offset (>= 1) instead of auto-allocating
    #[arg(long, value_name = "N")]
    pub port_offset: Option<u16>,

    /// Skip hydrating .env* files from the primary worktree
    #[arg(long)]
    pub no_env: bool,

    /// Post-spawn command to execute inside each created worktree
    #[arg(long, value_name = "CMD")]
    pub exec: Option<String>,
}

#[derive(Debug, Args)]
pub struct LsArgs {
    /// Emit structured JSON output for scripts and coding agents
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct CleanArgs {
    /// Branch names (or sanitized worktree folder names) to remove
    pub branches: Vec<String>,

    /// Remove all secondary worktrees whose branches are merged into the default branch
    #[arg(long)]
    pub merged: bool,

    /// Remove all secondary worktrees
    #[arg(long)]
    pub all: bool,

    /// Force removal even if a worktree has uncommitted changes
    #[arg(short, long)]
    pub force: bool,

    /// Also delete the local git branch after removing the worktree
    #[arg(short = 'D', long)]
    pub delete_branch: bool,
}

#[derive(Debug, Args)]
pub struct SyncArgs {
    /// Specific branch to sync (syncs all secondary worktrees if omitted)
    pub branch: Option<String>,
}

#[derive(Debug, Args)]
pub struct InitArgs {
    /// Overwrite an existing .wt-deck.toml file
    #[arg(short, long)]
    pub force: bool,
}
