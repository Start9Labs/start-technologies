# System Metrics

A monitoring service can read the server's own metrics from StartOS: host CPU, memory, disk and temperatures, the resource use of every installed service, and the UPS that StartOS monitors. StartOS returns them in the [Prometheus text exposition format](https://prometheus.io/docs/instrumenting/exposition_formats/), so Prometheus, VictoriaMetrics, Grafana Alloy and similar tools can store them unchanged.

Every service can read its own resource use. Declare `systemMetrics` only for a service whose purpose is monitoring the server: it unlocks host, every service's and UPS metrics.

Use these metrics to observe and alert. A service may report load in a health check or a notification, but must not refuse to start or degrade itself because of another service's metrics.

## Declare support

Add this property to `setupManifest`:

```ts
systemMetrics: true,
```

`buildManifest` requires StartOS 0.4.3 for this capability and rejects an explicit older compatibility override. The build wrapper verifies that the packed archive preserves the opt-in, and removes the output when an older Start CLI drops it.

## Read the metrics

```ts
const text = await sdk.getSystemMetrics(effects)
```

Each call returns the latest cached host sample and reads service and UPS metrics on demand. Without `systemMetrics`, it returns only the calling service's own `startos_service_*` series.

A scraper runs in a subcontainer and cannot call effects, so serve the text over HTTP from `main.ts` on the container's loopback address, which every subcontainer shares and no other service can reach:

```ts
import { createServer } from 'node:http'

const metrics = createServer(async (_, res) => {
  try {
    const body = await sdk.getSystemMetrics(effects)
    res.writeHead(200, { 'Content-Type': 'text/plain; version=0.0.4' }).end(body)
  } catch (e) {
    res.writeHead(503).end(String(e))
  }
}).listen(9101, '127.0.0.1')
effects.onLeaveContext(() => metrics.close())
```

Point the scraper at `http://127.0.0.1:9101/`. A 30 to 60 second scrape interval is plenty for these series.

## Metrics

Every family carries the `startos_` prefix. Byte values are bytes, durations are seconds, and counters end in `_total`.

| Metric                                         | Type    | Labels            | Value                                                                                |
| ---------------------------------------------- | ------- | ----------------- | ------------------------------------------------------------------------------------ |
| `startos_cpu_usage_percent`                    | gauge   | `mode`            | CPU time over the last sampling interval: `used`, `idle`, `user`, `kernel`, `iowait` |
| `startos_memory_total_bytes`                   | gauge   |                   | Physical memory                                                                      |
| `startos_memory_available_bytes`               | gauge   |                   | Memory available to new allocations                                                  |
| `startos_memory_used_bytes`                    | gauge   |                   | Memory in use, excluding buffers, cache and slab                                     |
| `startos_zram_total_bytes`                     | gauge   |                   | Compressed swap capacity                                                             |
| `startos_zram_used_bytes`                      | gauge   |                   | Compressed swap in use                                                               |
| `startos_disk_capacity_bytes`                  | gauge   |                   | Capacity of the data drive                                                           |
| `startos_disk_used_bytes`                      | gauge   |                   | Space used on the data drive                                                         |
| `startos_disk_available_bytes`                 | gauge   |                   | Space available on the data drive                                                    |
| `startos_temperature_celsius`                  | gauge   | `sensor`, `kind`  | Current sensor temperature                                                           |
| `startos_temperature_high_celsius`             | gauge   | `sensor`, `kind`  | Temperature at or above which the sensor is hot                                      |
| `startos_temperature_critical_celsius`         | gauge   | `sensor`, `kind`  | Critical temperature of the sensor                                                   |
| `startos_service_cpu_seconds_total`            | counter | `package_id`      | CPU time used by the service's container                                             |
| `startos_service_memory_bytes`                 | gauge   | `package_id`      | Memory charged to the service's container                                            |
| `startos_service_io_read_bytes_total`          | counter | `package_id`      | Bytes read from block devices                                                        |
| `startos_service_io_write_bytes_total`         | counter | `package_id`      | Bytes written to block devices                                                       |
| `startos_service_network_receive_bytes_total`  | counter | `package_id`      | Bytes received, loopback excluded                                                    |
| `startos_service_network_transmit_bytes_total` | counter | `package_id`      | Bytes sent, loopback excluded                                                        |
| `startos_ups_up`                               | gauge   |                   | 1 when the configured UPS answered, 0 when it did not                                |
| `startos_ups_status`                           | gauge   | `ups`, `flag`     | 1 for each flag in the UPS's `ups.status`, such as `OL` or `OB`                      |
| `startos_ups_variable`                         | gauge   | `ups`, `variable` | Every numeric NUT variable the UPS reports, by its NUT name                          |

Host metrics appear once StartOS has taken its first sample after boot. Service metrics cover each installed service's persistent container, including its JavaScript runtime while the service's main daemons are stopped. A service's counters reset when that persistent container is recreated, which Prometheus's `rate()` and `increase()` handle. UPS metrics appear while **System > UPS Monitor** is enabled; `startos_ups_up` reports whether the UPS answered. The NUT variable names are listed in the [NUT variable reference](https://github.com/networkupstools/nut/blob/master/docs/nut-names.txt).
