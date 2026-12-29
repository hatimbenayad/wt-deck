use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct HydrateOptions {
    pub managed_port_keys: BTreeSet<String>,
    pub port_offset: u16,
    pub allocated_ports: BTreeMap<String, u16>,
    pub port_rewrite_map: BTreeMap<u16, u16>,
    pub inject_metadata: bool,
    pub slot: u16,
    pub branch: String,
}

#[derive(Debug, Clone, Default)]
pub struct HydrateStats {
    pub files_written: usize,
    pub port_keys_rewritten: usize,
    pub urls_rewritten: usize,
    pub symlinks_created: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QuoteStyle {
    None,
    Single,
    Double,
}

struct ParsedLine<'a> {
    prefix: &'a str,
    key: &'a str,
    quote: QuoteStyle,
    value: &'a str,
    suffix: &'a str,
}

/// Extract `(KEY, value)` entries from `.env` text using the same parser as the hydrator.
pub fn extract_env_entries(content: &str) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    for (line, _) in split_lines_preserving_endings(content) {
        if let Some(parsed) = parse_env_line(line) {
            entries.push((parsed.key.to_string(), parsed.value.to_string()));
        }
    }
    entries
}

/// Hydrate `.env*` files and configured symlinks from `primary_worktree` into `target_worktree`.
pub fn hydrate_worktree(
    primary_worktree: &Path,
    target_worktree: &Path,
    env_files: &[PathBuf],
    symlinks: &[String],
    opts: &HydrateOptions,
) -> Result<HydrateStats> {
    let mut stats = HydrateStats::default();

    for rel in env_files {
        let src = primary_worktree.join(rel);
        if !src.is_file() {
            continue;
        }
        let dst = target_worktree.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create directory {}", parent.display()))?;
        }

        let content = fs::read_to_string(&src)
            .with_context(|| format!("failed to read {}", src.display()))?;
        let (hydrated, ports_changed, urls_changed) = hydrate_env_content(&content, opts);

        fs::write(&dst, hydrated).with_context(|| format!("failed to write {}", dst.display()))?;

        stats.files_written += 1;
        stats.port_keys_rewritten += ports_changed;
        stats.urls_rewritten += urls_changed;
    }

    for link_rel in symlinks {
        let src = primary_worktree.join(link_rel);
        let dst = target_worktree.join(link_rel);
        if !src.exists() {
            stats.warnings.push(format!(
                "symlink source '{}' not found in primary worktree; skipped",
                link_rel
            ));
            continue;
        }
        if dst.exists() || dst.symlink_metadata().is_ok() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        match create_symlink(&src, &dst) {
            Ok(()) => stats.symlinks_created += 1,
            Err(err) => stats
                .warnings
                .push(format!("failed to symlink '{}': {}", link_rel, err)),
        }
    }

    Ok(stats)
}

/// Safely unlink configured symlinks/junctions in a worktree before `git worktree remove`
/// so git never fails on Windows junctions or traverses into primary worktree targets.
pub fn cleanup_worktree_symlinks(worktree_path: &Path, symlinks: &[String]) {
    for link_rel in symlinks {
        let dst = worktree_path.join(link_rel);
        let Ok(meta) = fs::symlink_metadata(&dst) else {
            continue;
        };

        #[cfg(unix)]
        {
            if meta.file_type().is_symlink() {
                let _ = fs::remove_file(&dst);
            }
        }

        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;

            let attrs = meta.file_attributes();
            let is_reparse = (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0;
            let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0;

            if is_reparse || meta.file_type().is_symlink() {
                if is_dir {
                    let _ = fs::remove_dir(&dst);
                } else {
                    let _ = fs::remove_file(&dst);
                }
            }
        }
    }
}

/// Deterministically rewrite port keys and managed `localhost`/`127.0.0.1` URLs
/// while preserving comments, blank lines, ordering, line endings, quotes, and inline comments.
pub fn hydrate_env_content(content: &str, opts: &HydrateOptions) -> (String, usize, usize) {
    let lines = split_lines_preserving_endings(content);
    let default_ending = if lines.iter().any(|(_, end)| *end == "\r\n") {
        "\r\n"
    } else {
        "\n"
    };

    let mut effective_port_map = opts.port_rewrite_map.clone();
    for (line, _) in &lines {
        if let Some(parsed) = parse_env_line(line) {
            if opts.managed_port_keys.contains(parsed.key) {
                if let Ok(old_port) = parsed.value.trim().parse::<u16>() {
                    if let Some(target_port) = opts
                        .allocated_ports
                        .get(parsed.key)
                        .copied()
                        .or_else(|| old_port.checked_add(opts.port_offset))
                    {
                        effective_port_map.entry(old_port).or_insert(target_port);
                    }
                }
            }
        }
    }

    let mut out = String::with_capacity(content.len() + 64);
    let mut ports_rewritten = 0usize;
    let mut urls_rewritten = 0usize;
    let mut seen_slot = false;
    let mut seen_branch = false;

    for (line, ending) in &lines {
        if let Some(parsed) = parse_env_line(line) {
            if parsed.key == "WT_DECK_SLOT" {
                seen_slot = true;
                if opts.inject_metadata {
                    write_rebuilt_line(&mut out, &parsed, &opts.slot.to_string(), ending);
                    continue;
                }
            } else if parsed.key == "WT_DECK_BRANCH" {
                seen_branch = true;
                if opts.inject_metadata {
                    write_rebuilt_line(&mut out, &parsed, &opts.branch, ending);
                    continue;
                }
            }

            let mut new_value = parsed.value.to_string();
            let mut modified = false;

            if opts.managed_port_keys.contains(parsed.key) {
                if let Ok(old_port) = parsed.value.trim().parse::<u16>() {
                    let target_port = opts
                        .allocated_ports
                        .get(parsed.key)
                        .copied()
                        .or_else(|| opts.port_rewrite_map.get(&old_port).copied())
                        .or_else(|| old_port.checked_add(opts.port_offset));

                    if let Some(new_port) = target_port {
                        if new_port != old_port {
                            new_value = new_port.to_string();
                            ports_rewritten += 1;
                            modified = true;
                        }
                    }
                }
            } else if !effective_port_map.is_empty() {
                let (rewritten, count) = rewrite_localhost_urls(parsed.value, &effective_port_map);
                if count > 0 {
                    new_value = rewritten;
                    urls_rewritten += count;
                    modified = true;
                }
            }

            if modified {
                write_rebuilt_line(&mut out, &parsed, &new_value, ending);
            } else {
                out.push_str(line);
                out.push_str(ending);
            }
        } else {
            out.push_str(line);
            out.push_str(ending);
        }
    }

    if opts.inject_metadata && (!seen_slot || !seen_branch) {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(default_ending);
        }
        if !seen_slot && !seen_branch {
            if !out.is_empty() && !out.ends_with("\n\n") && !out.ends_with("\r\n\r\n") {
                out.push_str(default_ending);
            }
            out.push_str("# wt-deck metadata");
            out.push_str(default_ending);
        }
        if !seen_slot {
            out.push_str(&format!("WT_DECK_SLOT={}{default_ending}", opts.slot));
        }
        if !seen_branch {
            out.push_str(&format!("WT_DECK_BRANCH={}{default_ending}", opts.branch));
        }
    }

    (out, ports_rewritten, urls_rewritten)
}

/// Rewrite `localhost:<port>` and `127.0.0.1:<port>` occurrences for managed ports only.
pub fn rewrite_localhost_urls(input: &str, port_map: &BTreeMap<u16, u16>) -> (String, usize) {
    if port_map.is_empty() {
        return (input.to_string(), 0);
    }

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut replacements = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        let host_len = if starts_with_ignore_ascii_case(&bytes[i..], b"localhost:") {
            Some("localhost:".len())
        } else if bytes[i..].starts_with(b"127.0.0.1:") {
            Some("127.0.0.1:".len())
        } else {
            None
        };

        let valid_left_boundary = i == 0 || !is_host_char(bytes[i - 1]);

        if let (Some(hlen), true) = (host_len, valid_left_boundary) {
            let port_start = i + hlen;
            let mut port_end = port_start;
            while port_end < bytes.len() && bytes[port_end].is_ascii_digit() {
                port_end += 1;
            }

            if port_end > port_start {
                if let Ok(old_port) = input[port_start..port_end].parse::<u16>() {
                    if let Some(&new_port) = port_map.get(&old_port) {
                        out.push_str(&input[i..port_start]);
                        out.push_str(&new_port.to_string());
                        if new_port != old_port {
                            replacements += 1;
                        }
                        i = port_end;
                        continue;
                    }
                }
            }
        }

        // Advance by one UTF-8 character to keep indexing always valid
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    (out, replacements)
}

fn write_rebuilt_line(out: &mut String, parsed: &ParsedLine<'_>, new_value: &str, ending: &str) {
    out.push_str(parsed.prefix);
    match parsed.quote {
        QuoteStyle::None => out.push_str(new_value),
        QuoteStyle::Single => {
            out.push('\'');
            out.push_str(new_value);
            out.push('\'');
        }
        QuoteStyle::Double => {
            out.push('"');
            out.push_str(new_value);
            out.push('"');
        }
    }
    out.push_str(parsed.suffix);
    out.push_str(ending);
}

fn parse_env_line(line: &str) -> Option<ParsedLine<'_>> {
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return None;
    }

    let leading_len = line.len() - trimmed.len();
    let after_export = if let Some(rest) = trimmed.strip_prefix("export") {
        let ws_rest = rest.trim_start_matches([' ', '\t']);
        if ws_rest.len() < rest.len() {
            ws_rest
        } else {
            trimmed
        }
    } else {
        trimmed
    };

    let key_offset = line.len() - after_export.len();
    let eq_rel = after_export.find('=')?;
    let key_raw = &after_export[..eq_rel];
    let key = key_raw.trim_end_matches([' ', '\t']);
    if !is_valid_env_key(key) {
        return None;
    }

    let eq_abs = key_offset + eq_rel;
    let after_eq = &line[eq_abs + 1..];
    let rhs_ws = after_eq.len() - after_eq.trim_start_matches([' ', '\t']).len();
    let val_start = eq_abs + 1 + rhs_ws;
    let rhs = &line[val_start..];
    let prefix = &line[..val_start];
    let _ = leading_len;

    if let Some(inner_and_rest) = rhs.strip_prefix('"') {
        // Find matching unescaped closing double quote on the same line
        let mut escaped = false;
        let mut close_idx = None;
        for (idx, ch) in inner_and_rest.char_indices() {
            if escaped {
                escaped = false;
                continue;
            }
            if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                close_idx = Some(idx);
                break;
            }
        }
        let close = close_idx?;
        let value = &inner_and_rest[..close];
        let suffix = &inner_and_rest[close + 1..];
        return Some(ParsedLine {
            prefix,
            key,
            quote: QuoteStyle::Double,
            value,
            suffix,
        });
    }

    if let Some(inner_and_rest) = rhs.strip_prefix('\'') {
        let close = inner_and_rest.find('\'')?;
        let value = &inner_and_rest[..close];
        let suffix = &inner_and_rest[close + 1..];
        return Some(ParsedLine {
            prefix,
            key,
            quote: QuoteStyle::Single,
            value,
            suffix,
        });
    }

    // Unquoted value: inline `#` comment begins only after whitespace (or at start of rhs)
    let mut comment_pos = None;
    let rhs_bytes = rhs.as_bytes();
    for (idx, &b) in rhs_bytes.iter().enumerate() {
        if b == b'#' && (idx == 0 || rhs_bytes[idx - 1] == b' ' || rhs_bytes[idx - 1] == b'\t') {
            comment_pos = Some(idx);
            break;
        }
    }

    let (raw_val, comment_part) = match comment_pos {
        Some(pos) => (&rhs[..pos], &rhs[pos..]),
        None => (rhs, ""),
    };
    let trimmed_val = raw_val.trim_end_matches([' ', '\t']);
    let suffix_start = trimmed_val.len();
    let suffix = &rhs[suffix_start..];
    let _ = comment_part;

    Some(ParsedLine {
        prefix,
        key,
        quote: QuoteStyle::None,
        value: trimmed_val,
        suffix,
    })
}

fn is_valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_host_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'.' || b == b'-'
}

fn starts_with_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.len() >= needle.len() && haystack[..needle.len()].eq_ignore_ascii_case(needle)
}

fn split_lines_preserving_endings(content: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let bytes = content.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'\n' {
            if i > start && bytes[i - 1] == b'\r' {
                out.push((&content[start..i - 1], "\r\n"));
            } else {
                out.push((&content[start..i], "\n"));
            }
            i += 1;
            start = i;
        } else {
            i += 1;
        }
    }

    if start < bytes.len() {
        out.push((&content[start..], ""));
    }

    out
}

fn create_symlink(src: &Path, dst: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(src, dst)?;
        Ok(())
    }

    #[cfg(windows)]
    {
        if src.is_dir() {
            match std::os::windows::fs::symlink_dir(src, dst) {
                Ok(()) => Ok(()),
                Err(_) => {
                    // Fallback to NTFS directory junction when Windows Developer Mode is disabled
                    let status = std::process::Command::new("cmd")
                        .args(["/C", "mklink", "/J"])
                        .arg(dst)
                        .arg(src)
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status()?;
                    if status.success() {
                        Ok(())
                    } else {
                        anyhow::bail!(
                            "unable to create directory symlink or junction (enable Windows Developer Mode for symlinks)"
                        );
                    }
                }
            }
        } else {
            std::os::windows::fs::symlink_file(src, dst).or_else(|_| {
                // Hard link fallback for files on same volume
                fs::hard_link(src, dst)
                    .map_err(|e| anyhow::anyhow!("symlink and hard_link both failed: {e}"))
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_opts(inject_metadata: bool) -> HydrateOptions {
        HydrateOptions {
            managed_port_keys: BTreeSet::from([
                "PORT".to_string(),
                "API_PORT".to_string(),
                "VITE_PORT".to_string(),
            ]),
            port_offset: 2,
            allocated_ports: BTreeMap::from([
                ("PORT".to_string(), 3002),
                ("API_PORT".to_string(), 8082),
            ]),
            port_rewrite_map: BTreeMap::from([(3000, 3002), (8080, 8082)]),
            inject_metadata,
            slot: 2,
            branch: "feat/billing".to_string(),
        }
    }

    #[test]
    fn preserves_formatting_comments_quotes_and_rewrites_selectively() {
        let input = "\
# Application config
PORT=3000 # primary web port
export API_PORT = \"8080\"  # backend api

# URLs (only managed ports should change)
NEXT_PUBLIC_APP_URL=\"http://localhost:3000/dashboard\"
CORS_ORIGINS='http://localhost:3000,http://127.0.0.1:8080'
DATABASE_URL=\"postgres://user:pass@localhost:5432/mydb\"
UNRELATED_PORT_URL=http://localhost:30000/metrics
SECRET_WITH_HASH=abc#12345
";

        let (result, ports_changed, urls_changed) = hydrate_env_content(input, &sample_opts(false));

        let expected = "\
# Application config
PORT=3002 # primary web port
export API_PORT = \"8082\"  # backend api

# URLs (only managed ports should change)
NEXT_PUBLIC_APP_URL=\"http://localhost:3002/dashboard\"
CORS_ORIGINS='http://localhost:3002,http://127.0.0.1:8082'
DATABASE_URL=\"postgres://user:pass@localhost:5432/mydb\"
UNRELATED_PORT_URL=http://localhost:30000/metrics
SECRET_WITH_HASH=abc#12345
";

        assert_eq!(result, expected);
        assert_eq!(ports_changed, 2);
        assert_eq!(urls_changed, 3);
    }

    #[test]
    fn preserves_crlf_and_injects_metadata_idempotently() {
        let input = "PORT=3000\r\nNEXT_PUBLIC_APP_URL=http://localhost:3000\r\n";
        let opts = sample_opts(true);

        let (first, _, _) = hydrate_env_content(input, &opts);
        assert!(first.contains("PORT=3002\r\n"));
        assert!(first.contains("WT_DECK_SLOT=2\r\n"));
        assert!(first.contains("WT_DECK_BRANCH=feat/billing\r\n"));

        // Running again on already-hydrated output updates in place without duplicating metadata
        let mut opts_v2 = opts;
        opts_v2.slot = 3;
        opts_v2.branch = "feat/updated".to_string();
        let (second, _, _) = hydrate_env_content(&first, &opts_v2);
        assert_eq!(second.matches("WT_DECK_SLOT=").count(), 1);
        assert_eq!(second.matches("WT_DECK_BRANCH=").count(), 1);
        assert!(second.contains("WT_DECK_SLOT=3\r\n"));
        assert!(second.contains("WT_DECK_BRANCH=feat/updated\r\n"));
    }

    #[test]
    fn does_not_false_match_partial_hostnames() {
        let map = BTreeMap::from([(3000, 3001)]);
        let (out, count) = rewrite_localhost_urls("http://mylocalhost:3000", &map);
        assert_eq!(out, "http://mylocalhost:3000");
        assert_eq!(count, 0);
    }
}
