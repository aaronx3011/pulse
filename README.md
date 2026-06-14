# pulse

Ultra-lightweight system monitoring agent. Reports CPU, memory, load, and uptime from `/proc` to a central monitoring API at a configurable interval.

**Image size:** 1 MB (static Rust binary on `scratch`)

## Usage

```bash
docker run -d --restart unless-stopped \
  --name pulse \
  -e MONITORING_API_KEY="mk_..." \
  -e MONITORING_URL="https://monitoring.example.com/api/v1" \
  -e MONITORING_APP_NAME="web-01" \
  aaronx3011/pulse
```

## Configuration

| Variable | Default | Required | Description |
|---|---|---|---|
| `MONITORING_API_KEY` | — | yes | API key for authentication |
| `MONITORING_URL` | `http://localhost:3000/api/v1` | no | Base URL of the monitoring API |
| `MONITORING_INTERVAL` | `1` | no | Seconds between metric pushes |
| `MONITORING_APP_NAME` | hostname | no | Identifier for the source host |
| `MONITORING_APP_VERSION` | `""` | no | Optional version label |

## Metrics

Sent as a batch to `{MONITORING_URL}/ingest/metrics` every interval:

| Name | Type | Source |
|---|---|---|
| `cpu_usage_percent` | f64 | `/proc/stat` (delta between samples) |
| `memory_usage_percent` | f64 | `/proc/meminfo` (`MemTotal` - `MemAvailable`) |
| `load_1m` | f64 | `/proc/loadavg` |
| `load_5m` | f64 | `/proc/loadavg` |
| `load_15m` | f64 | `/proc/loadavg` |
| `uptime_seconds` | f64 | `/proc/uptime` |

A heartbeat is also sent to `{MONITORING_URL}/ingest/heartbeat` each cycle:
```json
{ "status": "up", "version": "...", "uptime_s": 12345 }
```

## Build

```bash
# x86_64 (production)
docker build -t aaronx3011/pulse .

# From ARM Mac for x86_64
docker buildx build --platform linux/amd64 -t aaronx3011/pulse --load .
```

## License

MIT
