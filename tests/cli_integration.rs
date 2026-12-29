use serde_json::Value;
use std::fs;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn wt_deck_bin() -> &'static str {
    env!("CARGO_BIN_EXE_wt-deck")
}

fn run_git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("failed to execute git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

fn run_wt_deck(dir: &Path, args: &[&str]) -> Output {
    Command::new(wt_deck_bin())
        .args(args)
        .current_dir(dir)
        .env("NO_COLOR", "1")
        .output()
        .expect("failed to execute wt-deck")
}

fn assert_ok(out: &Output, label: &str) -> String {
    assert!(
        out.status.success(),
        "{label} failed (code {:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn create_temp_repo(base_dir: &Path, name: &str) -> PathBuf {
    let repo_dir = base_dir.join(name);
    fs::create_dir_all(&repo_dir).unwrap();
    run_git(&repo_dir, &["init", "-b", "develop"]);
    run_git(&repo_dir, &["config", "user.name", "Test User"]);
    run_git(&repo_dir, &["config", "user.email", "test@example.com"]);
    fs::write(
        repo_dir.join(".gitignore"),
        ".env\n.env.local\n.env.development\n!.env.example\n",
    )
    .unwrap();
    fs::write(repo_dir.join("README.md"), "# demo\n").unwrap();
    fs::write(repo_dir.join(".env.example"), "PORT=3000\n").unwrap();
    run_git(&repo_dir, &["add", "."]);
    run_git(&repo_dir, &["commit", "-m", "chore: initial commit"]);
    repo_dir
}

/// Find a free base port where `base..=base+15` are currently unbound on 127.0.0.1.
fn find_free_port_block(start: u16) -> u16 {
    let mut base = start;
    while base < 60_000 {
        let all_free =
            (0..=15).all(|off| TcpListener::bind((Ipv4Addr::LOCALHOST, base + off)).is_ok());
        if all_free {
            return base;
        }
        base += 20;
    }
    panic!("could not find a free port block for test");
}

#[test]
fn init_scans_env_and_respects_force_flag() {
    let tmp = TempDir::new().unwrap();
    let repo = create_temp_repo(tmp.path(), "app-init");

    fs::write(
        repo.join(".env"),
        "# main env\nPORT=3000\nAPI_PORT=8080\nNEXT_PUBLIC_APP_URL=http://localhost:3000\nDATABASE_URL=postgres://localhost:5432/db\n",
    )
    .unwrap();
    fs::write(repo.join(".env.local"), "VITE_PORT=5173\n").unwrap();

    let out = run_wt_deck(&repo, &["init"]);
    let stdout = assert_ok(&out, "wt-deck init");
    assert!(stdout.contains(".wt-deck.toml"));

    let config_text = fs::read_to_string(repo.join(".wt-deck.toml")).unwrap();
    assert!(config_text.contains("PORT = 3000"));
    assert!(config_text.contains("API_PORT = 8080"));
    assert!(config_text.contains("VITE_PORT = 5173"));
    assert!(config_text.contains("env_files = [\".env\", \".env.local\"]"));
    assert!(config_text.contains("NEXT_PUBLIC_APP_URL"));
    assert!(config_text.contains("DATABASE_URL"));

    // Second init without --force must fail
    let second = run_wt_deck(&repo, &["init"]);
    assert!(!second.status.success());

    // With --force succeeds
    let forced = run_wt_deck(&repo, &["init", "--force"]);
    assert_ok(&forced, "wt-deck init --force");
}

#[test]
fn spawn_ls_live_port_probe_and_child_worktree_state() {
    let tmp = TempDir::new().unwrap();
    let repo = create_temp_repo(tmp.path(), "acme-web");
    let web_base = find_free_port_block(41_000);
    let api_base = find_free_port_block(42_000);
    let vite_base = find_free_port_block(43_000);

    let env_content = format!(
        "# Core settings\nPORT={web_base} # web server\nAPI_PORT=\"{api_base}\"\n\nNEXT_PUBLIC_APP_URL='http://localhost:{web_base}/app'\nINTERNAL_API=http://127.0.0.1:{api_base}/v1\nDATABASE_URL=\"postgres://postgres:secret@localhost:5432/acme\"\n"
    );
    fs::write(repo.join(".env"), &env_content).unwrap();
    fs::write(repo.join(".env.local"), format!("VITE_PORT={vite_base}\n")).unwrap();

    let spawn_out = run_wt_deck(&repo, &["spawn", "feat/auth", "feat/billing"]);
    let spawn_stdout = assert_ok(&spawn_out, "wt-deck spawn");
    assert!(spawn_stdout.contains("feat/auth"));
    assert!(spawn_stdout.contains("feat/billing"));
    assert!(spawn_stdout.contains(&format!("http://localhost:{}", web_base + 1)));
    assert!(spawn_stdout.contains(&format!("http://localhost:{}", web_base + 2)));

    let wt_root = tmp.path().join("acme-web-wt");
    let auth_wt = wt_root.join("feat-auth");
    let billing_wt = wt_root.join("feat-billing");
    assert!(auth_wt.is_dir());
    assert!(billing_wt.is_dir());

    // Verify format-preserving hydration for slot 1 (feat/auth)
    let auth_env = fs::read_to_string(auth_wt.join(".env")).unwrap();
    let expected_auth_env = format!(
        "# Core settings\nPORT={} # web server\nAPI_PORT=\"{}\"\n\nNEXT_PUBLIC_APP_URL='http://localhost:{}/app'\nINTERNAL_API=http://127.0.0.1:{}/v1\nDATABASE_URL=\"postgres://postgres:secret@localhost:5432/acme\"\n",
        web_base + 1,
        api_base + 1,
        web_base + 1,
        api_base + 1
    );
    assert_eq!(auth_env, expected_auth_env);
    assert_eq!(
        fs::read_to_string(auth_wt.join(".env.local")).unwrap(),
        format!("VITE_PORT={}\n", vite_base + 1)
    );

    // Verify slot 2 (feat/billing)
    let billing_env = fs::read_to_string(billing_wt.join(".env")).unwrap();
    assert!(billing_env.contains(&format!("PORT={} # web server", web_base + 2)));
    assert!(billing_env.contains(&format!("http://localhost:{}/app", web_base + 2)));
    assert!(billing_env.contains("localhost:5432/acme"));

    // Verify shared state.json lives inside <git-common-dir>/wt-deck/state.json
    let state_file = repo.join(".git").join("wt-deck").join("state.json");
    assert!(state_file.is_file());

    // Bind a real TCP listener on feat/auth's PORT and dirty feat/billing
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, web_base + 1)).unwrap();
    fs::write(billing_wt.join("dirty.txt"), "uncommitted\n").unwrap();

    // Run `wt-deck ls --json` from INSIDE a child worktree to prove shared git-common-dir state
    let ls_out = run_wt_deck(&auth_wt, &["ls", "--json"]);
    let ls_stdout = assert_ok(&ls_out, "wt-deck ls --json from child worktree");
    let rows: Vec<Value> = serde_json::from_str(&ls_stdout).unwrap();
    assert_eq!(rows.len(), 3);

    let auth_row = rows.iter().find(|r| r["branch"] == "feat/auth").unwrap();
    assert_eq!(auth_row["port_status"], "UP");
    assert_eq!(auth_row["git_status"], "clean");
    assert_eq!(auth_row["slot"], 1);
    assert_eq!(auth_row["ports"]["PORT"], web_base + 1);

    let billing_row = rows.iter().find(|r| r["branch"] == "feat/billing").unwrap();
    assert_eq!(billing_row["port_status"], "IDLE");
    assert_eq!(billing_row["git_status"], "dirty");
    assert_eq!(billing_row["dirty"], true);
    assert_eq!(billing_row["slot"], 2);

    // Also verify human-readable `list` alias works
    let list_out = run_wt_deck(&repo, &["list"]);
    let list_stdout = assert_ok(&list_out, "wt-deck list");
    assert!(list_stdout.contains("BRANCH"));
    assert!(list_stdout.contains("UP"));
    assert!(list_stdout.contains("dirty"));

    drop(listener);
}

#[test]
fn sync_preserves_assigned_ports_and_injects_metadata_idempotently() {
    let tmp = TempDir::new().unwrap();
    let repo = create_temp_repo(tmp.path(), "sync-demo");
    let web_base = find_free_port_block(44_000);

    fs::write(repo.join(".wt-deck.toml"), "inject_metadata = true\n").unwrap();
    fs::write(
        repo.join(".env"),
        format!("PORT={web_base}\nNEXT_PUBLIC_APP_URL=http://localhost:{web_base}\n"),
    )
    .unwrap();

    assert_ok(
        &run_wt_deck(&repo, &["spawn", "feat/one", "feat/two"]),
        "spawn two branches",
    );

    let wt_one = tmp.path().join("sync-demo-wt").join("feat-one");
    let wt_two = tmp.path().join("sync-demo-wt").join("feat-two");

    // Mutate primary .env (add a new key & another localhost URL)
    fs::write(
        repo.join(".env"),
        format!(
            "PORT={web_base}\nNEXT_PUBLIC_APP_URL=http://localhost:{web_base}/v2\nNEW_SECRET=xyz\n"
        ),
    )
    .unwrap();

    // Sync all worktrees
    assert_ok(&run_wt_deck(&repo, &["sync"]), "wt-deck sync");
    // Run sync a second time on a single branch to verify idempotency
    assert_ok(
        &run_wt_deck(&repo, &["sync", "feat/one"]),
        "wt-deck sync feat/one",
    );

    let env_one = fs::read_to_string(wt_one.join(".env")).unwrap();
    assert!(env_one.contains(&format!("PORT={}", web_base + 1)));
    assert!(env_one.contains(&format!("http://localhost:{}/v2", web_base + 1)));
    assert!(env_one.contains("NEW_SECRET=xyz"));
    assert_eq!(env_one.matches("WT_DECK_SLOT=1").count(), 1);
    assert_eq!(env_one.matches("WT_DECK_BRANCH=feat/one").count(), 1);

    let env_two = fs::read_to_string(wt_two.join(".env")).unwrap();
    assert!(env_two.contains(&format!("PORT={}", web_base + 2)));
    assert!(env_two.contains(&format!("http://localhost:{}/v2", web_base + 2)));
    assert!(env_two.contains("NEW_SECRET=xyz"));
    assert_eq!(env_two.matches("WT_DECK_SLOT=2").count(), 1);
    assert_eq!(env_two.matches("WT_DECK_BRANCH=feat/two").count(), 1);
}

#[test]
fn spawn_supports_from_dir_port_offset_no_env_and_exec_hook() {
    let tmp = TempDir::new().unwrap();
    let repo = create_temp_repo(tmp.path(), "flags-demo");
    let web_base = find_free_port_block(45_000);

    fs::write(repo.join(".env"), format!("PORT={web_base}\n")).unwrap();

    // Create a base branch with a distinctive commit
    run_git(&repo, &["checkout", "-b", "release/base"]);
    fs::write(repo.join("base.txt"), "from-release\n").unwrap();
    run_git(&repo, &["add", "base.txt"]);
    run_git(&repo, &["commit", "-m", "feat: base commit"]);
    run_git(&repo, &["checkout", "develop"]);

    let custom_dir = tmp.path().join("custom-wts");
    let exec_cmd = if cfg!(windows) {
        "echo %WT_DECK_SLOT%:%PORT% > hook.txt"
    } else {
        "printf '%s:%s' \"$WT_DECK_SLOT\" \"$PORT\" > hook.txt"
    };

    let out = run_wt_deck(
        &repo,
        &[
            "spawn",
            "feat/custom",
            "--from",
            "release/base",
            "--dir",
            custom_dir.to_str().unwrap(),
            "--port-offset",
            "5",
            "--no-env",
            "--exec",
            exec_cmd,
        ],
    );
    assert_ok(&out, "wt-deck spawn with flags");

    let wt_dir = custom_dir.join("feat-custom");
    assert!(wt_dir.join("base.txt").is_file(), "--from commit missing");
    assert!(
        !wt_dir.join(".env").exists(),
        "--no-env should skip .env hydration"
    );

    let hook_output = fs::read_to_string(wt_dir.join("hook.txt")).unwrap();
    assert_eq!(hook_output.trim(), format!("5:{}", web_base + 5));

    // Spawning an already checked-out branch must fail cleanly
    let dup = run_wt_deck(&repo, &["spawn", "feat/custom"]);
    assert!(!dup.status.success());
}

#[test]
fn clean_enforces_dirty_guard_supports_merged_delete_branch_and_releases_slots() {
    let tmp = TempDir::new().unwrap();
    let repo = create_temp_repo(tmp.path(), "clean-demo");
    let web_base = find_free_port_block(46_000);

    fs::write(repo.join(".env"), format!("PORT={web_base}\n")).unwrap();

    assert_ok(
        &run_wt_deck(
            &repo,
            &["spawn", "feat/merged", "feat/unmerged", "feat/dirty"],
        ),
        "spawn three branches",
    );

    let wt_root = tmp.path().join("clean-demo-wt");
    let merged_wt = wt_root.join("feat-merged");
    let unmerged_wt = wt_root.join("feat-unmerged");
    let dirty_wt = wt_root.join("feat-dirty");

    // Make a commit on feat/merged and merge into develop
    fs::write(merged_wt.join("done.txt"), "done\n").unwrap();
    run_git(&merged_wt, &["add", "done.txt"]);
    run_git(&merged_wt, &["commit", "-m", "feat: merged work"]);
    run_git(
        &repo,
        &["merge", "--no-ff", "feat/merged", "-m", "merge feat/merged"],
    );

    // Make an unmerged commit on feat/unmerged
    fs::write(unmerged_wt.join("wip.txt"), "wip\n").unwrap();
    run_git(&unmerged_wt, &["add", "wip.txt"]);
    run_git(&unmerged_wt, &["commit", "-m", "feat: wip"]);

    // Make feat/dirty have an unmerged WIP commit plus an uncommitted file
    fs::write(dirty_wt.join("wip-dirty.txt"), "wip\n").unwrap();
    run_git(&dirty_wt, &["add", "wip-dirty.txt"]);
    run_git(&dirty_wt, &["commit", "-m", "feat: dirty branch wip"]);
    fs::write(dirty_wt.join("scratch.txt"), "dirty\n").unwrap();

    // Cleaning dirty worktree without --force must fail and preserve directory
    let refuse = run_wt_deck(&repo, &["clean", "feat/dirty"]);
    assert!(!refuse.status.success());
    assert!(dirty_wt.exists());

    // Clean only merged branches and delete their local branch refs
    let clean_merged = run_wt_deck(&repo, &["clean", "--merged", "--delete-branch"]);
    assert_ok(&clean_merged, "wt-deck clean --merged --delete-branch");
    assert!(!merged_wt.exists());
    assert!(unmerged_wt.exists());
    assert!(dirty_wt.exists());

    // Local branch `feat/merged` should be deleted
    let branch_check = Command::new("git")
        .args(["show-ref", "--verify", "--quiet", "refs/heads/feat/merged"])
        .current_dir(&repo)
        .status()
        .unwrap();
    assert!(
        !branch_check.success(),
        "feat/merged branch should be deleted"
    );

    // Spawning a new branch should reuse slot #1 released by feat/merged
    assert_ok(
        &run_wt_deck(&repo, &["spawn", "feat/reused"]),
        "spawn reusing slot",
    );
    let ls_json = assert_ok(&run_wt_deck(&repo, &["ls", "--json"]), "ls --json");
    let rows: Vec<Value> = serde_json::from_str(&ls_json).unwrap();
    let reused = rows.iter().find(|r| r["branch"] == "feat/reused").unwrap();
    assert_eq!(reused["slot"], 1);
    assert_eq!(reused["ports"]["PORT"], web_base + 1);

    // Clean all remaining secondary worktrees forcefully
    assert_ok(
        &run_wt_deck(&repo, &["clean", "--all", "--force", "--delete-branch"]),
        "wt-deck clean --all --force --delete-branch",
    );

    let final_ls = assert_ok(&run_wt_deck(&repo, &["ls", "--json"]), "final ls --json");
    let final_rows: Vec<Value> = serde_json::from_str(&final_ls).unwrap();
    assert_eq!(final_rows.len(), 1);
    assert_eq!(final_rows[0]["is_primary"], true);
}

#[test]
fn symlinks_config_and_merged_dirty_refusal() {
    let tmp = TempDir::new().unwrap();
    let repo = create_temp_repo(tmp.path(), "symlink-demo");
    let web_base = find_free_port_block(47_000);

    // Create a gitignored shared directory (e.g. cached deps) and configure symlink
    fs::write(
        repo.join(".gitignore"),
        ".env\n.env.local\nshared_cache/\n!.env.example\n",
    )
    .unwrap();
    fs::create_dir_all(repo.join("shared_cache")).unwrap();
    fs::write(repo.join("shared_cache").join("marker.txt"), "cached\n").unwrap();
    fs::write(
        repo.join(".wt-deck.toml"),
        "symlinks = [\"shared_cache\"]\n",
    )
    .unwrap();
    fs::write(repo.join(".env"), format!("PORT={web_base}\n")).unwrap();
    run_git(&repo, &["add", ".gitignore", ".wt-deck.toml"]);
    run_git(&repo, &["commit", "-m", "chore: configure symlink"]);

    assert_ok(
        &run_wt_deck(&repo, &["spawn", "feat/linked"]),
        "spawn with symlink",
    );
    let linked_wt = tmp.path().join("symlink-demo-wt").join("feat-linked");
    assert_eq!(
        fs::read_to_string(linked_wt.join("shared_cache").join("marker.txt")).unwrap(),
        "cached\n"
    );

    // Leave feat/linked at develop's commit (merged) but add an untracked dirty file
    fs::write(linked_wt.join("untracked.tmp"), "keep me\n").unwrap();
    let merged_refuse = run_wt_deck(&repo, &["clean", "--merged"]);
    assert!(
        !merged_refuse.status.success(),
        "--merged must refuse dirty worktrees"
    );
    assert!(linked_wt.exists());

    // Invoke `wt-deck clean --merged --force` from INSIDE the child worktree
    let forced_from_child = run_wt_deck(&linked_wt, &["clean", "--merged", "--force"]);
    assert_ok(
        &forced_from_child,
        "clean --merged --force from child worktree",
    );
    assert!(!linked_wt.exists());
    // Primary repo's symlink target must remain completely intact!
    assert_eq!(
        fs::read_to_string(repo.join("shared_cache").join("marker.txt")).unwrap(),
        "cached\n"
    );
}
