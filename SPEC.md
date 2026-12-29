# `wt-deck` — Architecture & Specification

> Fast, zero-friction **Git Worktree, Port & `.env` Manager** for developers running parallel coding agents (Claude Code, Codex, OpenCode, Cursor).

---

## 1. Core Principles

1. **Native Single Binary:** Pure Rust CLI with instant startup (`<20ms`), zero runtime dependencies, and first-class cross-platform support (**Windows**, **Linux**, **macOS**).
2. **Real `git` Integration:** Invokes the user's `git` binary via `std::process::Command` rather than `libgit2` worktree workarounds so SSH keys, GPG signing, hooks, credential helpers, and `.gitconfig` behave identically to native git.
3. **Shared Worktree State:** Persists worktree and port slot allocations at `<git-common-dir>/wt-deck/state.json` (resolved via `git rev-parse --git-common-dir`). Commands work identically from the primary repository or any child worktree.
4. **Zero-Config Defaults + Declarative Override:** Works immediately with automatic `.env*` discovery and deterministic port offsets; supports optional `.wt-deck.toml` for custom port keys, symlinked paths, metadata injection, and post-spawn hooks.
5. **Minimalist Aesthetic:** Clean, high-contrast monochrome tables accented with subtle steel blue and muted gold ANSI styling. Automatically disables ANSI colors when stdout is not a TTY or when `NO_COLOR` is set.

---

## 2. CLI Surface (`clap` derive)

### 2.1 `wt-deck spawn`

```text
wt-deck spawn <branches...> [--from <base-branch>] [--dir <root>] [--port-offset <n>] [--no-env] [--exec <cmd>]
```

- **Arguments & Flags:**
  - `<branches...>`: One or more branch names to spawn (e.g. `feat/auth feat/billing feat/ui`).
  - `--from <base-branch>`: Base ref/branch used when creating new branches (defaults to current `HEAD`).
  - `--dir <root>`: Override parent directory for spawned worktrees (defaults to `worktree_dir` in `.wt-deck.toml`, or `../<repo-name>-wt` relative to the primary worktree).
  - `--port-offset <n>`: Explicit starting port offset (`>= 1`). When multiple branches are spawned, subsequent branches receive `n + 1`, `n + 2`, etc. Verified free before allocation; fails fast if the explicitly requested offset collides.
  - `--no-env`: Skip `.env*` hydration for spawned worktrees.
  - `--exec <cmd>`: Post-spawn shell command executed inside each spawned worktree (takes precedence over `post_spawn` in `.wt-deck.toml`). Receives `WT_DECK_SLOT`, `WT_DECK_BRANCH`, `WT_DECK_PATH`, and all allocated port variables in its environment.
- **Behavior:**
  1. Reconciles `state.json` against `git worktree list --porcelain` so stale entries from manually removed worktrees release their slots.
  2. Resolves target directory `<root>/<sanitized-branch>`.
  3. Creates the worktree using `git worktree add`:
     - Fails cleanly if the branch is already checked out in another worktree.
     - Checks out the existing local branch if it already exists.
     - Tracks `origin/<branch>` if it exists remotely and `--from` is omitted.
     - Otherwise creates a new branch from `--from` (or `HEAD`).
  4. Allocates a deterministic, collision-free port slot (`+1`, `+2`, `+3`...) verified via `TcpListener::bind("127.0.0.1:<port>")`.
  5. Hydrates `.env*` files from the primary worktree (unless `--no-env`) and creates configured symlinks.
  6. Persists updated allocations atomically to `<git-common-dir>/wt-deck/state.json`.
  7. Runs `--exec` or `config.post_spawn` if configured.
  8. Prints a summary table: `BRANCH | PATH | PORTS | PREVIEW URL`.

### 2.2 `wt-deck ls` (alias `list`)

```text
wt-deck ls [--json]
```

- Cross-references `git worktree list --porcelain` with `<git-common-dir>/wt-deck/state.json`.
- For each worktree, displays:
  - Branch name (plus `[primary]` marker for the primary worktree, or `(detached)` when detached)
  - Relative path (from current working directory)
  - Allocated ports (or detected base ports for the primary worktree)
  - Live port status: `UP` if any managed port accepts a fast non-blocking TCP connection (`127.0.0.1` / `::1`), otherwise `IDLE`
  - Git working tree status: `clean` or `dirty` (from `git status --porcelain`)
- Probes ports and git status concurrently using `std::thread::scope` for low-latency output.
- `--json` emits a machine-readable JSON array suitable for scripts and coding agents.

### 2.3 `wt-deck clean`

```text
wt-deck clean [branches...] [--merged] [--all] [--force] [--delete-branch]
```

- Targets:
  - Explicit `[branches...]` (matched by branch name or sanitized directory name), OR
  - `--merged`: All non-primary worktrees whose branch is merged into the repository's default branch (detected via `origin/HEAD`, falling back to `develop`, `main`, `master`, or the primary worktree's checked-out branch), OR
  - `--all`: All non-primary worktrees.
- Safety & Cleanup:
  - Never removes the primary worktree.
  - Refuses to remove worktrees with uncommitted changes (`git status --porcelain` non-empty) unless `--force` is passed.
  - Executes `git worktree remove [--force] <path>`, then `git worktree prune`.
  - Releases removed worktree slots from `state.json`.
  - When `--delete-branch` is set, deletes the local branch via `git branch -d` (or `-D` with `--force`).

### 2.4 `wt-deck sync`

```text
wt-deck sync [branch]
```

- Re-syncs `.env*` files (and configured symlinks) from the primary worktree into the specified branch's worktree, or all active non-primary worktrees if `[branch]` is omitted.
- Preserves each worktree's previously assigned port slot and offset from `state.json`. If a secondary worktree exists in git without a `state.json` entry, allocates and persists a slot automatically.

### 2.5 `wt-deck init`

```text
wt-deck init [--force]
```

- Scans the primary worktree for `.env*` files and common port/URL variables (`PORT`, `APP_PORT`, `WEB_PORT`, `API_PORT`, `VITE_PORT`, `NEXT_PUBLIC_APP_URL`, `DATABASE_URL`, etc.).
- Writes a clean, commented `.wt-deck.toml` in the repository root. Refuses to overwrite an existing `.wt-deck.toml` unless `--force` is passed.

---

## 3. Configuration Schema (`.wt-deck.toml`)

All fields are optional; defaults apply when `.wt-deck.toml` is absent or fields are omitted.

```toml
# Optional parent directory for spawned worktrees (relative to repo root or absolute).
# Default: "../<repo-name>-wt"
# worktree_dir = "../my-app-wt"

# Explicit list of env files to hydrate from the primary worktree.
# When omitted, wt-deck auto-detects untracked/gitignored .env* files
# (excluding .env.example, .env.sample, .env.template, .env.dist).
# env_files = [".env", ".env.local", ".env.development"]

# Managed port variables and their default base ports.
# Base values present in source .env* files take precedence per-key.
[ports]
PORT = 3000
# API_PORT = 8080

# Files or directories to symlink from the primary worktree into spawned worktrees.
# On Windows without symlink privileges, directories fall back to NTFS junctions.
# symlinks = ["node_modules"]

# Append/update WT_DECK_SLOT and WT_DECK_BRANCH in hydrated env files.
inject_metadata = false

# Optional shell command executed inside each spawned worktree after hydration.
# post_spawn = "pnpm install --frozen-lockfile"
```

---

## 4. Shared State Schema (`<git-common-dir>/wt-deck/state.json`)

```json
{
  "version": 1,
  "worktrees": {
    "feat/auth": {
      "branch": "feat/auth",
      "path": "/abs/path/to/repo-wt/feat-auth",
      "slot": 1,
      "port_offset": 1,
      "base_ports": {
        "PORT": 3000,
        "API_PORT": 8080
      },
      "ports": {
        "PORT": 3001,
        "API_PORT": 8081
      },
      "created_at": "2026-12-29T04:55:00Z"
    }
  }
}
```

- **Atomicity:** Writes serialize to a sibling temporary file (`state.json.tmp.<pid>`), `sync_all()`, and atomically rename into `state.json`.
- **Reconciliation:** Active git worktrees are the source of truth; entries whose paths no longer appear in `git worktree list --porcelain` are pruned during mutating operations.

---

## 5. Smart `.env` Hydrator Contract (`src/env_sync.rs`)

The hydrator is deterministic, idempotent, and non-destructive:

1. **Format Preservation:**
   - Preserves original line endings (`\n` vs `\r\n`), comments (`# ...`), blank lines, key ordering, `export ` prefixes, spacing around `=`, single/double quote styles (`'...'` / `"..."`), and trailing inline comments.
2. **Port Key Rewriting:**
   - Default managed keys: `PORT`, `APP_PORT`, `WEB_PORT`, `API_PORT`, `VITE_PORT`, plus any keys defined in `[ports]` in `.wt-deck.toml`.
   - For any managed key whose value is a valid TCP port (`u16`), rewrites it to `base_port + port_offset`.
3. **Localhost URL Rewriting:**
   - Scans every key's value for `localhost:<port>` (case-insensitive) and `127.0.0.1:<port>` where `<port>` is bounded by a non-digit character or end-of-value.
   - Rewrites `<port>` **only** if `<port>` belongs to the current allocation's managed `base_port -> allocated_port` map. Unmanaged ports (e.g. `DATABASE_URL=...localhost:5432/...`) remain untouched.
4. **Metadata Injection:**
   - When `inject_metadata = true`, updates existing `WT_DECK_SLOT` / `WT_DECK_BRANCH` keys in place or appends them once at the end of the file (idempotent across `wt-deck sync`).

---

## 6. Module Architecture

```text
src/
├── main.rs         # entry point, command orchestration & error exit handling
├── cli.rs          # clap derive CLI definitions & argument validation
├── config.rs       # .wt-deck.toml schema, defaults, env discovery & init scanner
├── git.rs          # git worktree / branch / common-dir / status / merge wrappers
├── state.rs        # <git-common-dir>/wt-deck/state.json atomic load/save & UTC timestamp
├── ports.rs        # deterministic port slot allocator & TCP bind/connect probes
├── env_sync.rs     # format-preserving .env hydrator, URL rewriter & symlink helper
└── display.rs      # minimalist monochrome + blue/gold ANSI tables & JSON output
```

---

## 7. Verification Strategy

- **Unit Tests:**
  - `.env` hydration: comments, blank lines, quotes (`'`, `"`), `export` prefix, CRLF preservation, inline comments, selective localhost/127.0.0.1 rewriting (leaving unmanaged DB/Redis ports untouched), idempotent metadata injection.
  - Port allocation: slot increment, skipping slots already in `state.json`, skipping live ports bound by a real `TcpListener`, explicit `--port-offset` collision rejection.
  - Branch sanitization & config parsing/generation.
  - State atomic round-trip & stale entry pruning.
- **Integration Tests (`tests/cli_integration.rs`):**
  - End-to-end execution of the compiled `wt-deck` binary against temporary git repositories covering `init`, `spawn` (single & multi-branch, `--from`, `--port-offset`, `--no-env`, `--exec`), `ls` (table + `--json`, live `UP` port detection against a real listening socket, `dirty` detection), `sync` (preserving port slots when primary `.env` changes), and `clean` (dirty refusal, `--force`, `--merged`, `--all`, `--delete-branch`), plus invoking commands from inside a child worktree.
