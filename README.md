# wt-deck

[![CI](https://github.com/hatimbenayad/wt-deck/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/hatimbenayad/wt-deck/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/hatimbenayad/=2563eb)](https://github.com/hatimbenayad/wt-deck/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](LICENSE)

Fast, zero-friction **Git Worktree, Port & `.env` Manager** built in Rust for developers running parallel coding agents (Claude Code, Codex, OpenCode, Cursor).

When spinning up 3â€“5 parallel `git worktree` checkouts, you immediately hit three friction points: missing gitignored `.env*` files, `EADDRINUSE` port collisions on `localhost:3000`, and tedious manual cleanup after merging. **`wt-deck` solves all three in one command.**

---

## Features

- **Native single binary** â€” Pure Rust, `<20ms` startup, zero runtime dependencies, cross-platform (**Windows**, **Linux**, **macOS**).
- **Real `git` integration** â€” Shells out directly to your system `git` so SSH keys, GPG signing, hooks, credential helpers, and `.gitconfig` work identically to native git.
- **Deterministic non-colliding ports** â€” Allocates verified-free port slots (`+1`, `+2`, `+3`â€¦) tested via live `TcpListener::bind("127.0.0.1:<port>")`.
- **Format-preserving `.env` hydration** â€” Copies gitignored `.env*` files while preserving comments, blank lines, key ordering, quote styles (`'...'` / `"..."`), and CRLF/LF endings; rewrites managed port keys and matching `localhost:<port>` / `127.0.0.1:<port>` URLs without touching unmanaged ports (like `DATABASE_URL`).
- **Shared worktree state** â€” Persists slot state atomically in `<git-common-dir>/wt-deck/state.json`, so commands work identically from the primary repository or any child worktree.
- **Agent-friendly output** â€” Minimalist monochrome + blue/gold ANSI tables for humans and `--json` output for scripts and coding agents.

---

## Installation

### Install Prebuilt Binary (No Rust Toolchain Needed)

**macOS (Apple Silicon):**
```sh
curl -fsSL https://github.com/hatimbenayad/wt-deck/releases/latest/download/wt-deck-v0.1.0-aarch64-apple-darwin.tar.gz | tar -xz
sudo mv wt-deck /usr/local/bin/wt-deck
```

**Linux (x86_64):**
```sh
curl -fsSL https://github.com/hatimbenayad/wt-deck/releases/latest/download/wt-deck-v0.1.0-x86_64-unknown-linux-gnu.tar.gz | tar -xz
sudo mv wt-deck /usr/local/bin/wt-deck
```

**Windows (PowerShell x64):**
```powershell
irm https://github.com/hatimbenayad/wt-deck/releases/latest/download/wt-deck-v0.1.0-x86_64-pc-windows-msvc.zip -OutFile wt-deck.zip
Expand-Archive wt-deck.zip -DestinationPath "$env:LOCALAPPDATA\wt-deck" -Force
```


### From source (Rust 1.74+)

```bash
cargo install --path .
```

Or build an optimized release binary:

```bash
cargo build --release
# Binary output: target/release/wt-deck (or wt-deck.exe on Windows)
```

---

## Quick Start

### Install Prebuilt Binary (No Rust Toolchain Needed)

**macOS (Apple Silicon):**
```sh
curl -fsSL https://github.com/hatimbenayad/wt-deck/releases/latest/download/wt-deck-v0.1.0-aarch64-apple-darwin.tar.gz | tar -xz
sudo mv wt-deck /usr/local/bin/wt-deck
```

**Linux (x86_64):**
```sh
curl -fsSL https://github.com/hatimbenayad/wt-deck/releases/latest/download/wt-deck-v0.1.0-x86_64-unknown-linux-gnu.tar.gz | tar -xz
sudo mv wt-deck /usr/local/bin/wt-deck
```

**Windows (PowerShell x64):**
```powershell
irm https://github.com/hatimbenayad/wt-deck/releases/latest/download/wt-deck-v0.1.0-x86_64-pc-windows-msvc.zip -OutFile wt-deck.zip
Expand-Archive wt-deck.zip -DestinationPath "$env:LOCALAPPDATA\wt-deck" -Force
```


```bash
# 1. (Optional) Scan your repo and generate .wt-deck.toml
wt-deck init

# 2. Spawn parallel worktrees with hydrated .env files and non-colliding ports
wt-deck spawn feat/auth feat/billing feat/ui

# 3. Inspect active worktrees, ports, live server status (UP/IDLE), and git state
wt-deck ls
wt-deck ls --json

# 4. Re-sync .env* changes from the primary repo without changing assigned ports
wt-deck sync

# 5. Clean up merged worktrees, prune git metadata, and free port slots
wt-deck clean --merged --delete-branch
```

---

## Commands

### `wt-deck spawn`

```text
wt-deck spawn <branches...> [--from <ref>] [--dir <root>] [--port-offset <n>] [--no-env] [--exec <cmd>]
```

- Creates each worktree under `../<repo-name>-wt/<sanitized-branch>` by default (creating new branches from `--from` or `HEAD`, or checking out existing local/remote branches).
- Allocates a collision-free port slot and hydrates `.env*` files from the primary worktree.
- Optionally executes `--exec <cmd>` (or `post_spawn` from `.wt-deck.toml`) inside each spawned worktree with `WT_DECK_SLOT`, `WT_DECK_BRANCH`, `WT_DECK_PATH`, and allocated port variables injected into the hook environment.

Example output:

```text
BRANCH         PATH                         PORTS                      PREVIEW URL
â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€â”€
feat/auth      ../my-app-wt/feat-auth       API_PORT=8081, PORT=3001   http://localhost:3001
feat/billing   ../my-app-wt/feat-billing    API_PORT=8082, PORT=3002   http://localhost:3002
```

### `wt-deck ls` (alias `list`)

```text
wt-deck ls [--json]
```

Cross-references `git worktree list --porcelain` with shared state, concurrently probing each worktree's git status (`clean` / `dirty`) and localhost TCP port liveness (`UP` / `IDLE`).

### `wt-deck clean`

```text
wt-deck clean [branches...] [--merged] [--all] [--force] [--delete-branch]
```

- Removes specified worktrees, all merged worktrees (`--merged`), or all secondary worktrees (`--all`).
- Refuses to remove dirty worktrees unless `--force` is passed.
- Runs `git worktree remove` + `git worktree prune`, releases allocated port slots, and optionally deletes local branches (`--delete-branch` / `-D`).

### `wt-deck sync`

```text
wt-deck sync [branch]
```

Re-syncs `.env*` files (and configured symlinks) from the primary worktree into one or all active secondary worktrees while preserving each worktree's assigned port offset.

### `wt-deck init`

```text
wt-deck init [--force]
```

Scans the repository for `.env*` files and common port/URL variables (`PORT`, `APP_PORT`, `WEB_PORT`, `API_PORT`, `VITE_PORT`, `NEXT_PUBLIC_APP_URL`, `DATABASE_URL`) and writes a clean, commented `.wt-deck.toml`.

---

## Configuration (`.wt-deck.toml`)

`wt-deck` works out of the box with zero configuration. Add an optional `.wt-deck.toml` in your repository root to customize behavior:

```toml
# Optional parent directory for spawned worktrees (default: "../<repo-name>-wt")
# worktree_dir = "../my-app-wt"

# Explicit .env* files to hydrate (when omitted, auto-discovers untracked/gitignored .env* files)
env_files = [".env", ".env.local", ".env.development"]

# Files or directories to symlink from the primary worktree
# symlinks = ["node_modules"]

# Append/update WT_DECK_SLOT and WT_DECK_BRANCH in hydrated .env* files
inject_metadata = false

# Optional post-spawn shell command executed inside each spawned worktree
# post_spawn = "pnpm install --prefer-offline"

# Managed port variables and default base ports
[ports]
PORT = 3000
API_PORT = 8080
VITE_PORT = 5173
```

### Smart `.env` Hydration Example

Given a primary `.env`:

```dotenv
# Core ports
PORT=3000 # Next.js dev server
API_PORT="8080"

# Managed URLs shift automatically; unmanaged ports stay untouched
NEXT_PUBLIC_APP_URL='http://localhost:3000/dashboard'
INTERNAL_API=http://127.0.0.1:8080/v1
DATABASE_URL="postgres://postgres:postgres@localhost:5432/app"
```

Worktree slot `#1` (`feat/auth`) receives:

```dotenv
# Core ports
PORT=3001 # Next.js dev server
API_PORT="8081"

# Managed URLs shift automatically; unmanaged ports stay untouched
NEXT_PUBLIC_APP_URL='http://localhost:3001/dashboard'
INTERNAL_API=http://127.0.0.1:8081/v1
DATABASE_URL="postgres://postgres:postgres@localhost:5432/app"
```

---

## Architecture

See [SPEC.md](SPEC.md) for the complete technical specification, state file schema, and module design.

## License

MIT â€” see [LICENSE](LICENSE).
