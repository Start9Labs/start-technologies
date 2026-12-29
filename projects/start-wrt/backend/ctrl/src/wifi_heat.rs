//! Records the onset and recovery of Wi-Fi heat throttling in the Activity log.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::ssh_sessions::format_duration;

const SYSFS: &str = "/sys/class";
const POLL: Duration = Duration::from_secs(30);
/// Shorter recoveries belong to the same episode.
const RECOVERED: Duration = Duration::from_secs(15 * 60);
const FULL_AIRTIME: u8 = 100;

/// Watches the radios for the daemon's lifetime.
pub async fn run() {
    let mut watch = HeatWatch::default();
    loop {
        let radios = read_radios(Path::new(SYSFS)).await;
        if let Some(report) = watch.observe(&radios, Instant::now()) {
            let recovered = matches!(report, Report::Recovered { .. });
            let summary = describe(report).await;
            crate::activity::log("wifi", "heat", recovered, &summary, None);
        }
        tokio::time::sleep(POLL).await;
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Throttle {
    airtime_percent: u8,
    hwmon: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Reading {
    Clear,
    Throttled(Throttle),
}

/// Absent PHYs have no usable reading.
type Readings = BTreeMap<PathBuf, Reading>;

async fn read_radios(sysfs: &Path) -> Readings {
    let on = radios_on(&sysfs.join("net")).await;
    let mut readings = Readings::new();
    let Ok(mut entries) = tokio::fs::read_dir(sysfs.join("hwmon")).await else {
        return readings;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let hwmon = entry.path();
        let Ok(phy) = tokio::fs::canonicalize(hwmon.join("device")).await else {
            continue;
        };
        // The driver retains its last reading while the radio is off.
        if !on.contains(&phy) {
            continue;
        }
        // Zero precedes the firmware's first report.
        let reading = match read_number(&hwmon.join("throttle1")).await {
            Some(n) if n == u32::from(FULL_AIRTIME) => Reading::Clear,
            Some(n) if (1..u32::from(FULL_AIRTIME)).contains(&n) => Reading::Throttled(Throttle {
                airtime_percent: n as u8,
                hwmon,
            }),
            _ => continue,
        };
        readings.insert(phy, reading);
    }
    readings
}

async fn radios_on(net: &Path) -> BTreeSet<PathBuf> {
    let mut radios = BTreeSet::new();
    let Ok(mut entries) = tokio::fs::read_dir(net).await else {
        return radios;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if let Ok(radio) = tokio::fs::canonicalize(entry.path().join("phy80211")).await {
            radios.insert(radio);
        }
    }
    radios
}

async fn read_number(path: &Path) -> Option<u32> {
    tokio::fs::read_to_string(path)
        .await
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[derive(Debug, PartialEq, Eq)]
enum Report {
    Slowed(Throttle),
    Recovered { times: u32, lasted: Duration },
}

struct Episode {
    started: Instant,
    times: u32,
    affected: BTreeSet<PathBuf>,
    clear_since: Option<Instant>,
}

#[derive(Default)]
struct HeatWatch(Option<Episode>);

impl HeatWatch {
    /// Recovery requires uninterrupted clear readings from every affected radio.
    fn observe(&mut self, radios: &Readings, now: Instant) -> Option<Report> {
        let throttled = radios.iter().filter_map(|(phy, reading)| match reading {
            Reading::Clear => None,
            Reading::Throttled(throttle) => Some((phy, throttle)),
        });
        if let Some((_, worst)) = throttled.clone().min_by_key(|(_, t)| t.airtime_percent) {
            let started = self.0.is_none();
            let episode = self.0.get_or_insert_with(|| Episode {
                started: now,
                times: 1,
                affected: BTreeSet::new(),
                clear_since: None,
            });
            episode
                .affected
                .extend(throttled.map(|(phy, _)| phy.clone()));
            if episode.clear_since.take().is_some() {
                episode.times += 1;
            }
            return started.then(|| Report::Slowed(worst.clone()));
        }
        let episode = self.0.as_mut()?;
        if !episode
            .affected
            .iter()
            .all(|phy| radios.get(phy) == Some(&Reading::Clear))
        {
            self.0 = None;
            return None;
        }
        let clear = *episode.clear_since.get_or_insert(now);
        if now - clear < RECOVERED {
            return None;
        }
        let report = Report::Recovered {
            times: episode.times,
            lasted: clear - episode.started,
        };
        self.0 = None;
        Some(report)
    }
}

async fn describe(report: Report) -> String {
    match report {
        Report::Slowed(Throttle {
            airtime_percent,
            hwmon,
        }) => {
            let at = read_number(&hwmon.join("temp1_input"))
                .await
                .map(|millidegrees| millidegrees / 1000)
                .filter(|t| (1..150).contains(t))
                .map(|t| format!(" (radio at {t} °C)"))
                .unwrap_or_default();
            format!("Heat capped a Wi-Fi radio's transmit time at {airtime_percent}%{at}")
        }
        Report::Recovered { times, lasted } => {
            let lasted = format_duration(lasted);
            if times == 1 {
                format!("Heat no longer limits Wi-Fi after a {lasted} slowdown")
            } else {
                format!("Heat no longer limits Wi-Fi after {times} slowdowns over {lasted}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn throttle(airtime_percent: u8, hwmon: impl Into<PathBuf>) -> Throttle {
        Throttle {
            airtime_percent,
            hwmon: hwmon.into(),
        }
    }

    fn replay(readings: impl IntoIterator<Item = Readings>) -> Vec<(Duration, Report)> {
        let mut watch = HeatWatch::default();
        let start = Instant::now();
        readings
            .into_iter()
            .enumerate()
            .filter_map(|(i, radios)| {
                let elapsed = POLL * i as u32;
                watch
                    .observe(&radios, start + elapsed)
                    .map(|report| (elapsed, report))
            })
            .collect()
    }

    fn minutes(reading: Reading, minutes: usize) -> impl Iterator<Item = Readings> {
        std::iter::repeat_n(Readings::from([("phy0".into(), reading)]), minutes * 2)
    }

    #[test]
    fn repeated_slowdowns_under_one_load_are_one_episode() {
        let limited = throttle(50, "hwmon0");
        let reports = replay(
            minutes(Reading::Clear, 16)
                .chain(minutes(Reading::Throttled(limited.clone()), 3))
                .chain(minutes(Reading::Clear, 9))
                .chain(minutes(Reading::Throttled(limited.clone()), 3))
                .chain(minutes(Reading::Clear, 40)),
        );
        assert_eq!(
            reports,
            vec![
                (Duration::from_secs(16 * 60), Report::Slowed(limited)),
                (
                    Duration::from_secs(46 * 60),
                    Report::Recovered {
                        times: 2,
                        lasted: Duration::from_secs(15 * 60)
                    }
                ),
            ]
        );
    }

    #[test]
    fn a_later_slowdown_starts_a_new_episode() {
        let later = throttle(25, "hwmon0");
        let reports = replay(
            minutes(Reading::Throttled(throttle(50, "hwmon0")), 3)
                .chain(minutes(Reading::Clear, 20))
                .chain(minutes(Reading::Throttled(later.clone()), 3)),
        );
        assert_eq!(reports.len(), 3);
        assert_eq!(
            reports[2],
            (Duration::from_secs(23 * 60), Report::Slowed(later))
        );
    }

    #[test]
    fn turning_the_radios_off_ends_an_episode_without_a_report() {
        let reports = replay(
            minutes(Reading::Throttled(throttle(50, "hwmon0")), 3)
                .chain([Readings::new()])
                .chain(minutes(Reading::Clear, 30)),
        );
        assert_eq!(reports.len(), 1);
    }

    #[test]
    fn a_radio_without_throttling_reports_nothing() {
        assert!(replay(minutes(Reading::Clear, 120)).is_empty());
    }

    #[tokio::test]
    async fn entries_distinguish_airtime_from_throughput() {
        let root = sysfs(&[("50", "114000", true), ("25", "0", true)]);
        let warm = throttle(50, root.path().join("hwmon/hwmon0"));
        let no_temperature = throttle(25, root.path().join("hwmon/hwmon1"));
        assert_eq!(
            describe(Report::Slowed(warm)).await,
            "Heat capped a Wi-Fi radio's transmit time at 50% (radio at 114 °C)"
        );
        assert_eq!(
            describe(Report::Slowed(no_temperature)).await,
            "Heat capped a Wi-Fi radio's transmit time at 25%"
        );
        assert_eq!(
            describe(Report::Recovered {
                times: 1,
                lasted: Duration::from_secs(210)
            })
            .await,
            "Heat no longer limits Wi-Fi after a 3m 30s slowdown"
        );
        assert_eq!(
            describe(Report::Recovered {
                times: 2,
                lasted: Duration::from_secs(900)
            })
            .await,
            "Heat no longer limits Wi-Fi after 2 slowdowns over 15m 0s"
        );
    }

    /// Builds the sysfs links shared by hwmon and Wi-Fi interfaces.
    fn sysfs(radios: &[(&str, &str, bool)]) -> tempfile::TempDir {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let dir = |path: String| {
            let path = root.path().join(path);
            std::fs::create_dir_all(&path).unwrap();
            path
        };
        dir("hwmon".into());
        dir("net/eth0".into());
        for (i, (throttle, temperature, on)) in radios.iter().enumerate() {
            let phy = dir(format!("ieee80211/phy{i}"));
            let hwmon = dir(format!("hwmon/hwmon{i}"));
            symlink(&phy, hwmon.join("device")).unwrap();
            std::fs::write(hwmon.join("temp1_input"), format!("{temperature}\n")).unwrap();
            std::fs::write(hwmon.join("throttle1"), format!("{throttle}\n")).unwrap();
            if *on {
                symlink(&phy, dir(format!("net/phy{i}-ap0")).join("phy80211")).unwrap();
            }
        }
        root
    }

    #[tokio::test]
    async fn reports_the_worst_limit_and_requires_recovery_from_both_radios() {
        let root = sysfs(&[("25", "114000", true), ("50", "114000", true)]);
        let mut watch = HeatWatch::default();
        let start = Instant::now();
        let worst = throttle(25, root.path().join("hwmon/hwmon0"));
        assert_eq!(
            watch.observe(&read_radios(root.path()).await, start),
            Some(Report::Slowed(worst))
        );
        std::fs::write(root.path().join("hwmon/hwmon0/throttle1"), "100\n").unwrap();
        std::fs::remove_dir_all(root.path().join("net/phy1-ap0")).unwrap();
        let radios = read_radios(root.path()).await;
        assert_eq!(radios.values().collect::<Vec<_>>(), vec![&Reading::Clear]);
        for poll in 1..=32 {
            assert_eq!(watch.observe(&radios, start + POLL * poll), None);
        }
    }

    #[tokio::test]
    async fn a_missing_throttle_reading_does_not_confirm_recovery() {
        let root = sysfs(&[("100", "57000", true), ("50", "57000", true)]);
        let mut watch = HeatWatch::default();
        let start = Instant::now();
        assert!(matches!(
            watch.observe(&read_radios(root.path()).await, start),
            Some(Report::Slowed(_))
        ));
        std::fs::remove_file(root.path().join("hwmon/hwmon1/throttle1")).unwrap();
        let radios = read_radios(root.path()).await;
        assert_eq!(radios.values().collect::<Vec<_>>(), vec![&Reading::Clear]);
        for poll in 1..=32 {
            assert_eq!(watch.observe(&radios, start + POLL * poll), None);
        }
    }

    #[tokio::test]
    async fn a_router_without_sensors_has_no_readings() {
        let root = tempfile::tempdir().unwrap();
        assert!(read_radios(root.path()).await.is_empty());
    }
}
