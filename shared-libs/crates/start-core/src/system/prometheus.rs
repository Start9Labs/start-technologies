use std::fmt::Write;
use std::path::{Path, PathBuf};

use rpc_toolkit::Empty;

use super::{CONTAINER_SLICE, Metrics};
use crate::PackageId;
use crate::context::RpcContext;
use crate::prelude::*;
use crate::util::io::read_file_to_string;

const MIB: f64 = 1024.0 * 1024.0;
const GB: f64 = 1_000_000_000.0;

type Labels = Vec<(&'static str, String)>;

#[derive(Default)]
struct Exposition(String);

impl Exposition {
    fn family(
        &mut self,
        name: &str,
        kind: &str,
        help: &str,
        samples: impl IntoIterator<Item = (Labels, f64)>,
    ) {
        let mut samples = samples
            .into_iter()
            .filter(|(_, v)| v.is_finite())
            .peekable();
        if samples.peek().is_none() {
            return;
        }
        let out = &mut self.0;
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} {kind}");
        for (labels, value) in samples {
            out.push_str(name);
            if !labels.is_empty() {
                out.push('{');
                for (i, (key, val)) in labels.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    let _ = write!(out, "{key}=\"{}\"", escape(val));
                }
                out.push('}');
            }
            let _ = writeln!(out, " {value}");
        }
    }

    fn gauge(&mut self, name: &str, help: &str, value: f64) {
        self.family(name, "gauge", help, [(Vec::new(), value)]);
    }
}

fn escape(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
}

/// Host, per-service and UPS metrics in the Prometheus text exposition format,
/// or one service's own series alone when `only` names it.
/// Service counters include the persistent runtime while its main is stopped.
pub async fn render(ctx: &RpcContext, only: Option<&PackageId>) -> Result<String, Error> {
    let mut out = Exposition::default();
    if only.is_none() {
        if let Some(metrics) = ctx.metrics_cache.read() {
            host(&mut out, &metrics);
        }
    }
    services(&mut out, ctx, only).await?;
    if only.is_none() {
        ups(&mut out, ctx).await?;
    }
    Ok(out.0)
}

fn host(out: &mut Exposition, m: &Metrics) {
    let cpu = &m.cpu;
    out.family(
        "startos_cpu_usage_percent",
        "gauge",
        "CPU time by mode over the last sampling interval.",
        [
            ("used", cpu.percentage_used.0),
            ("idle", cpu.idle.0),
            ("user", cpu.user_space.0),
            ("kernel", cpu.kernel_space.0),
            ("iowait", cpu.wait.0),
        ]
        .map(|(mode, v)| (vec![("mode", mode.to_owned())], v)),
    );

    let mem = &m.memory;
    out.gauge(
        "startos_memory_total_bytes",
        "Physical memory.",
        mem.total.0 * MIB,
    );
    out.gauge(
        "startos_memory_available_bytes",
        "Memory available to new allocations.",
        mem.available.0 * MIB,
    );
    out.gauge(
        "startos_memory_used_bytes",
        "Memory in use, excluding buffers, cache and slab.",
        mem.used.0 * MIB,
    );
    out.gauge(
        "startos_zram_total_bytes",
        "Compressed swap capacity.",
        mem.zram_total.0 * MIB,
    );
    out.gauge(
        "startos_zram_used_bytes",
        "Compressed swap in use.",
        mem.zram_used.0 * MIB,
    );

    let disk = &m.disk;
    out.gauge(
        "startos_disk_capacity_bytes",
        "Capacity of the data drive.",
        disk.capacity.0 * GB,
    );
    out.gauge(
        "startos_disk_used_bytes",
        "Space used on the data drive.",
        disk.used.0 * GB,
    );
    out.gauge(
        "startos_disk_available_bytes",
        "Space available on the data drive.",
        disk.available.0 * GB,
    );

    let sensors = |value: fn(&super::temperature::TemperatureSensor) -> f64| {
        m.general
            .temperatures
            .iter()
            .map(move |s| {
                (
                    vec![
                        ("sensor", s.id.clone()),
                        (
                            "kind",
                            serde_json::to_value(s.kind)
                                .ok()
                                .and_then(|k| k.as_str().map(str::to_owned))
                                .unwrap_or_default(),
                        ),
                    ],
                    value(s),
                )
            })
            .collect::<Vec<_>>()
    };
    out.family(
        "startos_temperature_celsius",
        "gauge",
        "Current sensor temperature.",
        sensors(|s| s.temperature.0),
    );
    out.family(
        "startos_temperature_high_celsius",
        "gauge",
        "Temperature at or above which the sensor is hot.",
        sensors(|s| s.high.0),
    );
    out.family(
        "startos_temperature_critical_celsius",
        "gauge",
        "Critical temperature of the sensor.",
        sensors(|s| s.critical.0),
    );
}

#[derive(Default)]
struct ContainerStats {
    cpu_seconds: Option<f64>,
    memory_bytes: Option<f64>,
    io_read_bytes: Option<f64>,
    io_write_bytes: Option<f64>,
    net_receive_bytes: Option<f64>,
    net_transmit_bytes: Option<f64>,
}

async fn services(
    out: &mut Exposition,
    ctx: &RpcContext,
    only: Option<&PackageId>,
) -> Result<(), Error> {
    let ids = match only {
        Some(id) => [id.clone()].into(),
        None => ctx.db.peek().await.as_public().as_package_data().keys()?,
    };
    let mut stats = Vec::new();
    for id in ids {
        let Some(service) = ctx.services.try_get(&id) else {
            continue;
        };
        let Some(service) = service.as_ref() else {
            continue;
        };
        let Ok(container) = service.container_id() else {
            continue;
        };
        let pid = service.container_pid().await.ok();
        stats.push((
            id.to_string(),
            container_stats(&cgroup_dir(&container), pid).await,
        ));
    }

    let mut family =
        |name: &str, kind: &str, help: &str, pick: fn(&ContainerStats) -> Option<f64>| {
            out.family(
                name,
                kind,
                help,
                stats
                    .iter()
                    .filter_map(|(id, s)| pick(s).map(|v| (vec![("package_id", id.clone())], v))),
            )
        };
    family(
        "startos_service_cpu_seconds_total",
        "counter",
        "CPU time used by the service's container.",
        |s| s.cpu_seconds,
    );
    family(
        "startos_service_memory_bytes",
        "gauge",
        "Memory charged to the service's container.",
        |s| s.memory_bytes,
    );
    family(
        "startos_service_io_read_bytes_total",
        "counter",
        "Bytes the service's container read from block devices.",
        |s| s.io_read_bytes,
    );
    family(
        "startos_service_io_write_bytes_total",
        "counter",
        "Bytes the service's container wrote to block devices.",
        |s| s.io_write_bytes,
    );
    family(
        "startos_service_network_receive_bytes_total",
        "counter",
        "Bytes received on the service's container interfaces, loopback excluded.",
        |s| s.net_receive_bytes,
    );
    family(
        "startos_service_network_transmit_bytes_total",
        "counter",
        "Bytes sent on the service's container interfaces, loopback excluded.",
        |s| s.net_transmit_bytes,
    );
    Ok(())
}

fn cgroup_dir(container: &str) -> PathBuf {
    Path::new("/sys/fs/cgroup")
        .join(CONTAINER_SLICE)
        .join("payload")
        .join(container)
}

async fn container_stats(dir: &Path, pid: Option<u32>) -> ContainerStats {
    let read = |file: &str| read_file_to_string(dir.join(file));
    let mut stats = ContainerStats::default();
    if let Ok(cpu) = read("cpu.stat").await {
        stats.cpu_seconds = keyed(&cpu, "usage_usec").map(|usec| usec / 1_000_000.0);
    }
    if let Ok(mem) = read("memory.current").await {
        stats.memory_bytes = mem.trim().parse().ok();
    }
    if let Ok(io) = read("io.stat").await {
        let sum = |key: &str| {
            io.lines()
                .flat_map(|line| line.split_whitespace().skip(1))
                .filter_map(|field| field.strip_prefix(key)?.strip_prefix('='))
                .filter_map(|v| v.parse::<f64>().ok())
                .sum::<f64>()
        };
        stats.io_read_bytes = Some(sum("rbytes"));
        stats.io_write_bytes = Some(sum("wbytes"));
    }
    if let Some(pid) = pid {
        if let Ok(dev) = read_file_to_string(format!("/proc/{pid}/net/dev")).await {
            let (rx, tx) = net_dev_totals(&dev);
            stats.net_receive_bytes = Some(rx);
            stats.net_transmit_bytes = Some(tx);
        }
    }
    stats
}

fn keyed(text: &str, key: &str) -> Option<f64> {
    text.lines().find_map(|line| {
        let (k, v) = line.split_once(' ')?;
        (k == key).then(|| v.trim().parse().ok()).flatten()
    })
}

fn net_dev_totals(dev: &str) -> (f64, f64) {
    dev.lines()
        .skip(2)
        .filter_map(|line| {
            let (iface, rest) = line.split_once(':')?;
            if iface.trim() == "lo" {
                return None;
            }
            let fields = rest.split_whitespace().collect::<Vec<_>>();
            Some((
                fields.first()?.parse::<f64>().ok()?,
                fields.get(8)?.parse::<f64>().ok()?,
            ))
        })
        .fold((0.0, 0.0), |(rx, tx), (r, t)| (rx + r, tx + t))
}

async fn ups(out: &mut Exposition, ctx: &RpcContext) -> Result<(), Error> {
    let enabled = ctx
        .db
        .peek()
        .await
        .as_public()
        .as_server_info()
        .as_nut()
        .de()
        .is_ok_and(|nut| nut.enabled);
    if !enabled {
        return Ok(());
    }
    let status = crate::nut::get_nut_status(ctx.clone(), Empty {}).await;
    out.gauge(
        "startos_ups_up",
        "Whether the configured UPS answered the last read.",
        if status.is_ok() { 1.0 } else { 0.0 },
    );
    let Ok(status) = status else {
        return Ok(());
    };
    let ups = status.target;
    out.family(
        "startos_ups_status",
        "gauge",
        "Status flags the UPS reports in ups.status, such as OL or OB, each set to 1.",
        status
            .variables
            .get("ups.status")
            .into_iter()
            .flat_map(|s| s.split_whitespace())
            .map(|flag| (vec![("ups", ups.clone()), ("flag", flag.to_owned())], 1.0)),
    );
    out.family(
        "startos_ups_variable",
        "gauge",
        "Every numeric NUT variable the UPS reports, by its NUT name.",
        status.variables.iter().filter_map(|(name, value)| {
            Some((
                vec![("ups", ups.clone()), ("variable", name.clone())],
                value.trim().parse::<f64>().ok()?,
            ))
        }),
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposition_escapes_labels_and_skips_empty_families() {
        let mut out = Exposition::default();
        out.family("startos_empty", "gauge", "Nothing.", []);
        out.family(
            "startos_x",
            "counter",
            "X.",
            [
                (vec![("a", "q\"b\\c\nd".to_owned())], 2.5),
                (vec![], f64::NAN),
            ],
        );
        assert_eq!(
            out.0,
            "# HELP startos_x X.\n# TYPE startos_x counter\nstartos_x{a=\"q\\\"b\\\\c\\nd\"} 2.5\n"
        );
    }

    #[test]
    fn net_dev_totals_exclude_loopback() {
        let dev = "Inter-|   Receive                                                |  Transmit\n face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed\n    lo:     100       1    0    0    0     0          0         0      100       1    0    0    0     0       0          0\n  eth0:    2000      10    0    0    0     0          0         0      3000      12    0    0    0     0       0          0\n";
        assert_eq!(net_dev_totals(dev), (2000.0, 3000.0));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn network_stats_survive_empty_cgroup_roots() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("ns")).unwrap();
        std::fs::write(dir.path().join("cgroup.procs"), "").unwrap();
        std::fs::write(dir.path().join("ns/cgroup.procs"), "").unwrap();

        let stats = container_stats(dir.path(), Some(std::process::id())).await;
        assert!(stats.net_receive_bytes.is_some());
        assert!(stats.net_transmit_bytes.is_some());
    }

    #[test]
    fn keyed_reads_cgroup_flat_keys() {
        assert_eq!(
            keyed("usage_usec 1500000\nuser_usec 1000000\n", "usage_usec"),
            Some(1_500_000.0)
        );
        assert_eq!(keyed("user_usec 1\n", "usage_usec"), None);
    }
}
