mod docker;

use std::env;
use std::fs;
use std::io::{self, BufRead};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;

const DEFAULT_URL: &str = "http://localhost:3000/api/v1";
const DEFAULT_INTERVAL: u64 = 1;
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy)]
struct CpuSnapshot {
    user: u64,
    nice: u64,
    system: u64,
    idle: u64,
    iowait: u64,
    irq: u64,
    softirq: u64,
    steal: u64,
}

fn read_cpu() -> io::Result<CpuSnapshot> {
    let file = fs::File::open("/proc/stat")?;
    let reader = io::BufReader::new(file);
    for line in reader.lines() {
        let line = line?;
        if line.starts_with("cpu ") {
            let parts: Vec<&str> = line.split_whitespace().collect();
            return Ok(CpuSnapshot {
                user: parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0),
                nice: parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(0),
                system: parts.get(3).and_then(|s| s.parse().ok()).unwrap_or(0),
                idle: parts.get(4).and_then(|s| s.parse().ok()).unwrap_or(0),
                iowait: parts.get(5).and_then(|s| s.parse().ok()).unwrap_or(0),
                irq: parts.get(6).and_then(|s| s.parse().ok()).unwrap_or(0),
                softirq: parts.get(7).and_then(|s| s.parse().ok()).unwrap_or(0),
                steal: parts.get(8).and_then(|s| s.parse().ok()).unwrap_or(0),
            });
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "cpu line not found in /proc/stat",
    ))
}

fn cpu_percent(prev: &CpuSnapshot, curr: &CpuSnapshot) -> f64 {
    let prev_idle = prev.idle + prev.iowait;
    let curr_idle = curr.idle + curr.iowait;
    let prev_total = prev.user
        + prev.nice
        + prev.system
        + prev.idle
        + prev.iowait
        + prev.irq
        + prev.softirq
        + prev.steal;
    let curr_total = curr.user
        + curr.nice
        + curr.system
        + curr.idle
        + curr.iowait
        + curr.irq
        + curr.softirq
        + curr.steal;
    let total_delta = curr_total.saturating_sub(prev_total);
    let idle_delta = curr_idle.saturating_sub(prev_idle);
    if total_delta == 0 {
        return 0.0;
    }
    100.0 * (1.0 - idle_delta as f64 / total_delta as f64)
}

fn read_meminfo() -> io::Result<(u64, u64)> {
    let content = fs::read_to_string("/proc/meminfo")?;
    let mut total = 0u64;
    let mut available = 0u64;
    for line in content.lines() {
        let cleaned = line.trim();
        if let Some(val) = cleaned.strip_prefix("MemTotal:") {
            total = val
                .trim()
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        } else if let Some(val) = cleaned.strip_prefix("MemAvailable:") {
            available = val
                .trim()
                .split_whitespace()
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    Ok((total, available))
}

fn read_loadavg() -> io::Result<(f64, f64, f64)> {
    let content = fs::read_to_string("/proc/loadavg")?;
    let parts: Vec<&str> = content.split_whitespace().collect();
    Ok((
        parts.first().and_then(|s| s.parse().ok()).unwrap_or(0.0),
        parts.get(1).and_then(|s| s.parse().ok()).unwrap_or(0.0),
        parts.get(2).and_then(|s| s.parse().ok()).unwrap_or(0.0),
    ))
}

fn read_uptime() -> f64 {
    let content = match fs::read_to_string("/proc/uptime") {
        Ok(s) => s,
        Err(_) => return 0.0,
    };
    content
        .split_whitespace()
        .next()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0.0)
}

fn request_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("{:x}", nanos)
}

fn send(url: &str, api_key: &str, path: &str, body: &Value) {
    let full = format!("{}{}", url.trim_end_matches('/'), path);
    let id = request_id();
    let json_str = serde_json::to_string(body).unwrap_or_default();
    if let Err(e) = ureq::post(&full)
        .set("Authorization", &format!("Bearer {}", api_key))
        .set("Content-Type", "application/json")
        .set("X-Idempotency-Key", &id)
        .timeout(HTTP_TIMEOUT)
        .send_string(&json_str)
    {
        eprintln!("[pulse] {} error: {}", path, e);
    }
}

fn main() {
    let api_key = env::var("MONITORING_API_KEY").unwrap_or_else(|_| {
        eprintln!("[pulse] MONITORING_API_KEY is required");
        std::process::exit(1);
    });
    let base_url = env::var("MONITORING_URL").unwrap_or_else(|_| DEFAULT_URL.to_string());
    let interval_secs: u64 = env::var("MONITORING_INTERVAL")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(DEFAULT_INTERVAL);
    let version = env::var("MONITORING_APP_VERSION").unwrap_or_default();
    let hostname = env::var("MONITORING_APP_NAME")
        .or_else(|_| fs::read_to_string("/etc/hostname").map(|s| s.trim().to_string()))
        .unwrap_or_else(|_| "unknown".to_string());

    // Container reporting is on only when the Docker socket is mounted.
    let docker_socket =
        env::var("PULSE_DOCKER_SOCKET").unwrap_or_else(|_| "/var/run/docker.sock".to_string());
    let watch_docker = std::path::Path::new(&docker_socket).exists();
    let mut container_cpu = docker::CpuHistory::new();

    let interval = Duration::from_secs(interval_secs);
    let mut prev_cpu: Option<CpuSnapshot> = None;

    eprintln!(
        "[pulse] started — url={} interval={}s host={}",
        base_url, interval_secs, hostname
    );

    if watch_docker {
        eprintln!("[pulse] reporting containers from {}", docker_socket);
    }

    loop {
        let cycle_start = SystemTime::now();

        // Memory
        let mem_pct = read_meminfo().ok().map(|(t, a)| {
            if t > 0 {
                (t - a) as f64 / t as f64 * 100.0
            } else {
                0.0
            }
        });

        // Load
        let load = read_loadavg().ok();

        // Uptime
        let uptime = read_uptime();
        let uptime_s = uptime as u64;

        // CPU (requires previous sample for delta)
        let cpu_pct = read_cpu().ok().and_then(|curr| {
            prev_cpu.replace(curr).map(|prev| cpu_percent(&prev, &curr))
        });

        // Build metric batch
        let mut metrics: Vec<Value> = Vec::new();
        if let Some(v) = cpu_pct {
            metrics.push(metric("cpu_usage_percent", v, &hostname));
        }
        if let Some(v) = mem_pct {
            metrics.push(metric("memory_usage_percent", v, &hostname));
        }
        if let Some((l1, l5, l15)) = load {
            metrics.push(metric("load_1m", l1, &hostname));
            metrics.push(metric("load_5m", l5, &hostname));
            metrics.push(metric("load_15m", l15, &hostname));
        }
        metrics.push(metric("uptime_seconds", uptime, &hostname));

        // Send heartbeat
        send(
            &base_url,
            &api_key,
            "/ingest/heartbeat",
            &serde_json::json!({
                "status": "up",
                "version": version,
                "uptime_s": uptime_s,
            }),
        );

        // Send metrics
        if !metrics.is_empty() {
            send(
                &base_url,
                &api_key,
                "/ingest/metrics",
                &serde_json::json!(metrics),
            );
        }

        // Send container states
        if watch_docker {
            match docker::collect(&docker_socket, &mut container_cpu) {
                Ok(containers) => send(
                    &base_url,
                    &api_key,
                    "/ingest/containers",
                    &serde_json::json!({ "containers": containers }),
                ),
                Err(e) => eprintln!("[pulse] docker error: {}", e),
            }
        }

        // Sleep for remaining interval (request time accounted for)
        let elapsed = cycle_start.elapsed().unwrap_or_default();
        if elapsed < interval {
            thread::sleep(interval - elapsed);
        }
    }
}

fn metric(name: &str, value: f64, host: &str) -> Value {
    serde_json::json!({
        "name": name,
        "value": value,
        "labels": { "host": host },
    })
}
