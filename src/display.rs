use serde::Serialize;
use std::collections::BTreeMap;
use std::io::IsTerminal;

#[derive(Debug, Clone)]
pub struct SpawnRow {
    pub branch: String,
    pub path: String,
    pub ports: BTreeMap<String, u16>,
    pub preview_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct LsRow {
    pub branch: String,
    pub path: String,
    pub relative_path: String,
    pub is_primary: bool,
    pub slot: Option<u16>,
    pub ports: BTreeMap<String, u16>,
    pub port_status: String,
    pub active_ports: Vec<u16>,
    pub dirty: bool,
    pub git_status: String,
    pub preview_url: Option<String>,
}

struct Palette {
    enabled: bool,
}

impl Palette {
    fn detect() -> Self {
        let no_color = std::env::var_os("NO_COLOR").is_some();
        let is_tty = std::io::stdout().is_terminal();
        Self {
            enabled: is_tty && !no_color,
        }
    }

    fn bold(&self, s: &str) -> String {
        if self.enabled {
            format!("\x1b[1m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    fn dim(&self, s: &str) -> String {
        if self.enabled {
            format!("\x1b[90m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    fn blue(&self, s: &str) -> String {
        if self.enabled {
            format!("\x1b[38;5;75m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    fn gold(&self, s: &str) -> String {
        if self.enabled {
            format!("\x1b[38;5;179m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    fn muted_red(&self, s: &str) -> String {
        if self.enabled {
            format!("\x1b[38;5;174m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
}

pub fn format_ports_inline(ports: &BTreeMap<String, u16>) -> String {
    if ports.is_empty() {
        return "-".to_string();
    }
    ports
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn print_spawn_table(rows: &[SpawnRow]) {
    if rows.is_empty() {
        return;
    }

    let p = Palette::detect();
    let headers = ["BRANCH", "PATH", "PORTS", "PREVIEW URL"];
    let plain_rows: Vec<[String; 4]> = rows
        .iter()
        .map(|r| {
            [
                r.branch.clone(),
                r.path.clone(),
                format_ports_inline(&r.ports),
                r.preview_url.clone(),
            ]
        })
        .collect();

    let widths = column_widths(&headers, &plain_rows);
    let total_width: usize = widths.iter().sum::<usize>() + (widths.len() - 1) * 3;

    println!(
        "{}   {}   {}   {}",
        p.bold(&pad(headers[0], widths[0])),
        p.bold(&pad(headers[1], widths[1])),
        p.bold(&pad(headers[2], widths[2])),
        p.bold(&pad(headers[3], widths[3])),
    );
    println!("{}", p.dim(&"─".repeat(total_width)));

    for row in &plain_rows {
        println!(
            "{}   {}   {}   {}",
            p.blue(&pad(&row[0], widths[0])),
            p.dim(&pad(&row[1], widths[1])),
            pad(&row[2], widths[2]),
            p.blue(&pad(&row[3], widths[3])),
        );
    }
}

pub fn print_ls_table(rows: &[LsRow]) {
    let p = Palette::detect();
    if rows.is_empty() {
        println!("{}", p.dim("No git worktrees found."));
        return;
    }

    let headers = ["BRANCH", "PATH", "PORTS", "STATUS", "GIT"];
    let plain_rows: Vec<[String; 5]> = rows
        .iter()
        .map(|r| {
            let branch_label = if r.is_primary {
                format!("{} (primary)", r.branch)
            } else {
                r.branch.clone()
            };
            [
                branch_label,
                r.relative_path.clone(),
                format_ports_inline(&r.ports),
                r.port_status.clone(),
                r.git_status.clone(),
            ]
        })
        .collect();

    let widths = column_widths(&headers, &plain_rows);
    let total_width: usize = widths.iter().sum::<usize>() + (widths.len() - 1) * 3;

    println!(
        "{}   {}   {}   {}   {}",
        p.bold(&pad(headers[0], widths[0])),
        p.bold(&pad(headers[1], widths[1])),
        p.bold(&pad(headers[2], widths[2])),
        p.bold(&pad(headers[3], widths[3])),
        p.bold(&pad(headers[4], widths[4])),
    );
    println!("{}", p.dim(&"─".repeat(total_width)));

    for (raw, meta) in plain_rows.iter().zip(rows.iter()) {
        let branch_col = if meta.is_primary {
            p.bold(&pad(&raw[0], widths[0]))
        } else {
            p.blue(&pad(&raw[0], widths[0]))
        };
        let path_col = p.dim(&pad(&raw[1], widths[1]));
        let ports_col = pad(&raw[2], widths[2]);
        let status_col = match meta.port_status.as_str() {
            "UP" => p.gold(&pad(&raw[3], widths[3])),
            _ => p.dim(&pad(&raw[3], widths[3])),
        };
        let git_col = if meta.dirty {
            p.gold(&pad(&raw[4], widths[4]))
        } else {
            p.dim(&pad(&raw[4], widths[4]))
        };

        println!("{branch_col}   {path_col}   {ports_col}   {status_col}   {git_col}");
    }
}

pub fn print_ls_json(rows: &[LsRow]) -> anyhow::Result<()> {
    let json = serde_json::to_string_pretty(rows)?;
    println!("{json}");
    Ok(())
}

pub fn print_info(message: &str) {
    let p = Palette::detect();
    println!("{} {message}", p.blue("•"));
}

pub fn print_success(message: &str) {
    let p = Palette::detect();
    println!("{} {message}", p.gold("✓"));
}

pub fn print_warn(message: &str) {
    let p = Palette::detect();
    eprintln!("{} {message}", p.gold("!"));
}

pub fn print_error(message: &str) {
    let p = Palette::detect();
    eprintln!("{} {message}", p.muted_red("error:"));
}

fn column_widths<const N: usize>(headers: &[&str; N], rows: &[[String; N]]) -> [usize; N] {
    let mut widths = [0usize; N];
    for i in 0..N {
        widths[i] = headers[i].chars().count();
    }
    for row in rows {
        for i in 0..N {
            widths[i] = widths[i].max(row[i].chars().count());
        }
    }
    widths
}

fn pad(text: &str, width: usize) -> String {
    let len = text.chars().count();
    if len >= width {
        text.to_string()
    } else {
        format!("{text}{}", " ".repeat(width - len))
    }
}
