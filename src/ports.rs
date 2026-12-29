use anyhow::{bail, Result};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::time::Duration;

const MAX_AUTO_SLOT: u16 = 10_000;
const PROBE_TIMEOUT_V4: Duration = Duration::from_millis(60);
const PROBE_TIMEOUT_V6: Duration = Duration::from_millis(40);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortAllocation {
    pub slot: u16,
    pub port_offset: u16,
    pub base_ports: BTreeMap<String, u16>,
    pub ports: BTreeMap<String, u16>,
}

impl PortAllocation {
    /// Build a map from managed `base_port -> allocated_port` for localhost URL rewriting.
    pub fn port_rewrite_map(&self) -> BTreeMap<u16, u16> {
        let mut map = BTreeMap::new();
        for (key, &base) in &self.base_ports {
            if let Some(&allocated) = self.ports.get(key) {
                map.insert(base, allocated);
            }
        }
        map
    }

    /// Pick the most intuitive primary preview URL from allocated ports.
    pub fn preview_url(&self) -> Option<String> {
        preview_url_from_ports(&self.ports)
    }
}

/// Select the primary preview URL from a port map (prefers `PORT`, `WEB_PORT`, `VITE_PORT`, `APP_PORT`).
pub fn preview_url_from_ports(ports: &BTreeMap<String, u16>) -> Option<String> {
    for preferred in [
        "PORT",
        "WEB_PORT",
        "VITE_PORT",
        "APP_PORT",
        "FRONTEND_PORT",
        "API_PORT",
    ] {
        if let Some(&port) = ports.get(preferred) {
            return Some(format!("http://localhost:{port}"));
        }
    }
    ports
        .values()
        .next()
        .map(|&port| format!("http://localhost:{port}"))
}

/// Verify a port is currently free to bind on `127.0.0.1`.
pub fn is_port_free(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

/// Fast non-blocking-style TCP probe to detect whether a local server is listening on `port`.
pub fn is_port_listening(port: u16) -> bool {
    let addr_v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
    if TcpStream::connect_timeout(&addr_v4, PROBE_TIMEOUT_V4).is_ok() {
        return true;
    }
    let addr_v6 = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), port);
    TcpStream::connect_timeout(&addr_v6, PROBE_TIMEOUT_V6).is_ok()
}

/// Compute shifted ports for a known `offset` without probing (used by `wt-deck sync`).
pub fn compute_ports_for_offset(
    base_ports: &BTreeMap<String, u16>,
    offset: u16,
) -> Result<BTreeMap<String, u16>> {
    let mut ports = BTreeMap::new();
    for (key, &base) in base_ports {
        let shifted = base.checked_add(offset).ok_or_else(|| {
            anyhow::anyhow!("port overflow computing {key} ({base} + {offset} > 65535)")
        })?;
        ports.insert(key.clone(), shifted);
    }
    Ok(ports)
}

/// Allocate a deterministic, verified-free port slot using real `TcpListener` checks.
pub fn allocate_slot(
    base_ports: &BTreeMap<String, u16>,
    used_slots: &HashSet<u16>,
    occupied_ports: &HashSet<u16>,
    explicit_offset: Option<u16>,
) -> Result<PortAllocation> {
    allocate_slot_with_probe(
        base_ports,
        used_slots,
        occupied_ports,
        explicit_offset,
        is_port_free,
    )
}

/// Deterministic slot allocator with injectable port availability probe (for unit testing).
pub fn allocate_slot_with_probe<F>(
    base_ports: &BTreeMap<String, u16>,
    used_slots: &HashSet<u16>,
    occupied_ports: &HashSet<u16>,
    explicit_offset: Option<u16>,
    probe_free: F,
) -> Result<PortAllocation>
where
    F: Fn(u16) -> bool,
{
    if let Some(offset) = explicit_offset {
        if offset == 0 {
            bail!("--port-offset must be >= 1 to avoid colliding with primary worktree ports");
        }
        let ports = compute_ports_for_offset(base_ports, offset)?;
        let unique: BTreeSet<u16> = ports.values().copied().collect();

        for &port in &unique {
            if occupied_ports.contains(&port) {
                bail!("port {port} (offset +{offset}) is already allocated to another active worktree");
            }
            if !probe_free(port) {
                bail!("port {port} (offset +{offset}) is currently in use on 127.0.0.1");
            }
        }

        return Ok(PortAllocation {
            slot: offset,
            port_offset: offset,
            base_ports: base_ports.clone(),
            ports,
        });
    }

    for slot in 1..=MAX_AUTO_SLOT {
        if used_slots.contains(&slot) {
            continue;
        }
        let Ok(ports) = compute_ports_for_offset(base_ports, slot) else {
            break;
        };
        let unique: BTreeSet<u16> = ports.values().copied().collect();
        let all_available = unique
            .iter()
            .all(|&port| !occupied_ports.contains(&port) && probe_free(port));

        if all_available {
            return Ok(PortAllocation {
                slot,
                port_offset: slot,
                base_ports: base_ports.clone(),
                ports,
            });
        }
    }

    bail!("unable to find an available port slot within offsets 1..={MAX_AUTO_SLOT}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocates_incrementing_slots_skipping_used_and_busy_ports() {
        let base = BTreeMap::from([("PORT".to_string(), 3000), ("API_PORT".to_string(), 8080)]);
        let used_slots = HashSet::from([1]);
        let occupied_ports = HashSet::from([3001, 8081]);
        // Simulate 8082 being occupied by an external process
        let alloc =
            allocate_slot_with_probe(&base, &used_slots, &occupied_ports, None, |p| p != 8082)
                .unwrap();

        assert_eq!(alloc.slot, 3);
        assert_eq!(alloc.ports["PORT"], 3003);
        assert_eq!(alloc.ports["API_PORT"], 8083);
        assert_eq!(
            alloc.preview_url().as_deref(),
            Some("http://localhost:3003")
        );
    }

    #[test]
    fn skips_live_bound_tcp_port() {
        // Bind an ephemeral port on 127.0.0.1, then treat (ephemeral - 1) as base port
        // so slot +1 hits the exact bound port and must advance to slot +2.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let busy_port = listener.local_addr().unwrap().port();
        let base_port = busy_port - 1;
        let base = BTreeMap::from([("PORT".to_string(), base_port)]);

        let alloc = allocate_slot(&base, &HashSet::new(), &HashSet::new(), None).unwrap();
        assert!(alloc.slot >= 2);
        assert_ne!(alloc.ports["PORT"], busy_port);
        assert!(is_port_listening(busy_port));
        drop(listener);
    }

    #[test]
    fn explicit_offset_rejects_busy_port() {
        let base = BTreeMap::from([("PORT".to_string(), 3000)]);
        let err = allocate_slot_with_probe(
            &base,
            &HashSet::new(),
            &HashSet::from([3005]),
            Some(5),
            |_| true,
        )
        .unwrap_err();
        assert!(err.to_string().contains("3005"));
    }
}
