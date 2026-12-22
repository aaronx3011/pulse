//! Reads container state from the local Docker Engine over its Unix socket.
//! Only GET requests are ever sent.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

use serde_json::{json, Value};

const TIMEOUT: Duration = Duration::from_secs(5);

/// (container CPU ns, host CPU ns) from the previous cycle, by container id.
pub type CpuHistory = HashMap<String, (u64, u64)>;

fn other(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::Other, msg)
}

/// HTTP/1.0 keeps the reply un-chunked and closes the connection at the end.
fn get(socket: &str, path: &str) -> io::Result<Value> {
    let mut stream = UnixStream::connect(socket)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    write!(stream, "GET {} HTTP/1.0\r\nHost: docker\r\n\r\n", path)?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw)?;
    parse_response(&raw)
}

fn parse_response(raw: &[u8]) -> io::Result<Value> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| other("malformed reply from Docker".into()))?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        return Err(other(format!("Docker answered {}", status)));
    }
    serde_json::from_slice(&raw[split + 4..]).map_err(|e| other(e.to_string()))
}

fn health(status_text: &str) -> &'static str {
    if status_text.contains("(unhealthy)") {
        "unhealthy"
    } else if status_text.contains("(healthy)") {
        "healthy"
    } else if status_text.contains("(health: starting)") {
        "starting"
    } else {
        "none"
    }
}

/// Same formula as `docker stats`: 100 means one full core.
fn cpu_percent(prev: (u64, u64), curr: (u64, u64), cpus: u64) -> Option<f64> {
    let used = curr.0.checked_sub(prev.0)?;
    let host = curr.1.checked_sub(prev.1)?;
    if host == 0 {
        return None;
    }
    Some(used as f64 / host as f64 * cpus as f64 * 100.0)
}

/// Same as `docker stats`: page cache that can be reclaimed is not counted.
fn memory_bytes(stats: &Value) -> Option<u64> {
    let mem = &stats["memory_stats"];
    let usage = mem["usage"].as_u64()?;
    let cache = mem["stats"]["inactive_file"]
        .as_u64()
        .or_else(|| mem["stats"]["total_inactive_file"].as_u64())
        .unwrap_or(0);
    Some(usage.saturating_sub(cache))
}

fn name_of(container: &Value) -> Option<String> {
    let names = container["Names"].as_array()?;
    // Links add extra names such as "/other/alias"; the real one has one slash.
    names
        .iter()
        .filter_map(|n| n.as_str())
        .map(|n| n.trim_start_matches('/'))
        .find(|n| !n.contains('/'))
        .map(String::from)
}

pub fn collect(socket: &str, history: &mut CpuHistory) -> io::Result<Vec<Value>> {
    let list = get(socket, "/containers/json?all=1")?;
    let mut next = CpuHistory::new();
    let mut out = Vec::new();

    for c in list.as_array().into_iter().flatten() {
        let (Some(id), Some(name)) = (c["Id"].as_str(), name_of(c)) else {
            continue;
        };
        let state = c["State"].as_str().unwrap_or("unknown");
        let status_text = c["Status"].as_str().unwrap_or("");
        let mut item = json!({
            "name": name,
            "image": c["Image"].as_str().unwrap_or(""),
            "state": state,
            "health": health(status_text),
            "status_text": status_text,
            "created": c["Created"].as_i64().unwrap_or(0),
        });

        if state == "running" {
            // A container can stop between the two calls: still report its state.
            if let Ok(s) = get(socket, &format!("/containers/{}/stats?stream=false&one-shot=true", id)) {
                let cpu = &s["cpu_stats"];
                if let (Some(used), Some(host)) = (
                    cpu["cpu_usage"]["total_usage"].as_u64(),
                    cpu["system_cpu_usage"].as_u64(),
                ) {
                    let curr = (used, host);
                    let cpus = cpu["online_cpus"].as_u64().unwrap_or(1).max(1);
                    if let Some(p) = history.get(id).and_then(|prev| cpu_percent(*prev, curr, cpus)) {
                        item["cpu_percent"] = json!(p);
                    }
                    next.insert(id.to_string(), curr);
                }
                if let Some(bytes) = memory_bytes(&s) {
                    item["memory_mb"] = json!(bytes as f64 / 1_048_576.0);
                }
            }
        }
        out.push(item);
    }

    *history = next;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ok_and_rejects_errors() {
        assert_eq!(parse_response(b"HTTP/1.0 200 OK\r\nA: b\r\n\r\n[1]").unwrap(), json!([1]));
        assert!(parse_response(b"HTTP/1.0 404 Not Found\r\n\r\n{}").is_err());
        assert!(parse_response(b"nonsense").is_err());
    }

    #[test]
    fn reads_health_from_status_text() {
        assert_eq!(health("Up 3 hours (healthy)"), "healthy");
        assert_eq!(health("Up 3 hours (unhealthy)"), "unhealthy");
        assert_eq!(health("Up 2 seconds (health: starting)"), "starting");
        assert_eq!(health("Up 3 hours"), "none");
    }

    #[test]
    fn cpu_matches_docker_stats_formula() {
        assert_eq!(cpu_percent((0, 0), (50, 400), 4), Some(50.0));
        assert_eq!(cpu_percent((10, 10), (5, 20), 4), None); // counter reset
        assert_eq!(cpu_percent((1, 5), (2, 5), 4), None);
    }

    #[test]
    fn memory_excludes_reclaimable_cache() {
        let s = json!({"memory_stats": {"usage": 100, "stats": {"inactive_file": 30}}});
        assert_eq!(memory_bytes(&s), Some(70));
        assert_eq!(memory_bytes(&json!({"memory_stats": {}})), None);
    }

    #[test]
    fn picks_the_real_name_over_link_aliases() {
        assert_eq!(name_of(&json!({"Names": ["/web/db", "/db"]})).as_deref(), Some("db"));
        assert_eq!(name_of(&json!({"Names": []})), None);
    }
}
