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

/// Percent of its transmit time each confirmed active radio may use, by sensor.
type Readings = BTreeMap<PathBuf, u8>;

async fn read_radios(sysfs: &Path) -> Readings {
    let mut readings = Readings::new();
    for sensor in active_sensors(sysfs).await {
        // Zero precedes the firmware's first report.
        if let Some(airtime) = read_number(&sensor.join("throttle1"))
            .await
            .and_then(|n| u8::try_from(n).ok())
            .filter(|n| (1..=FULL_AIRTIME).contains(n))
        {
            readings.insert(sensor, airtime);
        }
    }
    readings
}

/// A PHY interface cannot establish which radio is active on a shared PHY.
async fn active_sensors(sysfs: &Path) -> Vec<PathBuf> {
    let on = radios_on(&sysfs.join("net")).await;
    let Ok(mut entries) = tokio::fs::read_dir(sysfs.join("hwmon")).await else {
        return Vec::new();
    };
    let mut by_phy = BTreeMap::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let sensor = entry.path();
        let Ok(phy) = tokio::fs::canonicalize(sensor.join("device")).await else {
            continue;
        };
        if !on.contains(&phy) {
            continue;
        }
        if matches!(
            tokio::fs::try_exists(sensor.join("throttle1")).await,
            Ok(false)
        ) {
            continue;
        }
        by_phy
            .entry(phy)
            .and_modify(|sensor| *sensor = None)
            .or_insert(Some(sensor));
    }
    let mut sensors = Vec::new();
    for sensor in by_phy.into_values().flatten() {
        // The hwmon class can reuse its numeric IDs after device removal.
        if let Ok(path) = tokio::fs::canonicalize(sensor).await {
            sensors.push(path);
        }
    }
    sensors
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
    Limited {
        airtime_percent: u8,
        sensor: PathBuf,
    },
    Recovered {
        times: u32,
        lasted: Duration,
    },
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
        let limited = radios
            .iter()
            .filter(|(_, airtime)| **airtime < FULL_AIRTIME);
        if let Some((sensor, airtime)) = limited.clone().min_by_key(|(_, airtime)| **airtime) {
            let started = self.0.is_none();
            let episode = self.0.get_or_insert_with(|| Episode {
                started: now,
                times: 1,
                affected: BTreeSet::new(),
                clear_since: None,
            });
            episode
                .affected
                .extend(limited.map(|(sensor, _)| sensor.clone()));
            if episode.clear_since.take().is_some() {
                episode.times += 1;
            }
            return started.then(|| Report::Limited {
                airtime_percent: *airtime,
                sensor: sensor.clone(),
            });
        }
        let episode = self.0.as_mut()?;
        if !episode.affected.iter().all(|s| radios.contains_key(s)) {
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
        Report::Limited {
            airtime_percent,
            sensor,
        } => {
            let at = read_number(&sensor.join("temp1_input"))
                .await
                .map(|millidegrees| millidegrees / 1000)
                .filter(|t| (1..150).contains(t))
                .map(|t| format!(" (radio at {t} °C)"))
                .unwrap_or_default();
            format!("Heat limited a Wi-Fi radio to sending {airtime_percent}% of the time{at}")
        }
        Report::Recovered { times, lasted } => {
            let lasted = format_duration(lasted);
            if times == 1 {
                format!("Heat is no longer limiting Wi-Fi, after limiting it for {lasted}")
            } else {
                format!(
                    "Heat is no longer limiting Wi-Fi, after limiting it {times} times over {lasted}"
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limited(airtime_percent: u8, sensor: impl Into<PathBuf>) -> Report {
        Report::Limited {
            airtime_percent,
            sensor: sensor.into(),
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

    fn minutes(airtime: u8, minutes: usize) -> impl Iterator<Item = Readings> {
        std::iter::repeat_n(Readings::from([("hwmon0".into(), airtime)]), minutes * 2)
    }

    #[test]
    fn repeated_slowdowns_under_one_load_are_one_episode() {
        let reports = replay(
            minutes(100, 16)
                .chain(minutes(50, 3))
                .chain(minutes(100, 9))
                .chain(minutes(50, 3))
                .chain(minutes(100, 40)),
        );
        assert_eq!(
            reports,
            vec![
                (Duration::from_secs(16 * 60), limited(50, "hwmon0")),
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
        let reports = replay(minutes(50, 3).chain(minutes(100, 20)).chain(minutes(25, 3)));
        assert_eq!(reports.len(), 3);
        assert_eq!(
            reports[2],
            (Duration::from_secs(23 * 60), limited(25, "hwmon0"))
        );
    }

    #[test]
    fn turning_the_radios_off_ends_an_episode_without_a_report() {
        let reports = replay(
            minutes(50, 3)
                .chain([Readings::new()])
                .chain(minutes(100, 30)),
        );
        assert_eq!(reports.len(), 1);
    }

    #[test]
    fn a_radio_without_throttling_reports_nothing() {
        assert!(replay(minutes(100, 120)).is_empty());
    }

    #[tokio::test]
    async fn entries_distinguish_airtime_from_throughput() {
        let root = sysfs(&[("50", "114000", true), ("25", "0", true)]);
        let hwmon = root.path().join("hwmon");
        assert_eq!(
            describe(limited(50, hwmon.join("hwmon0"))).await,
            "Heat limited a Wi-Fi radio to sending 50% of the time (radio at 114 °C)"
        );
        assert_eq!(
            describe(limited(25, hwmon.join("hwmon1"))).await,
            "Heat limited a Wi-Fi radio to sending 25% of the time"
        );
        assert_eq!(
            describe(Report::Recovered {
                times: 1,
                lasted: Duration::from_secs(210)
            })
            .await,
            "Heat is no longer limiting Wi-Fi, after limiting it for 3m 30s"
        );
        assert_eq!(
            describe(Report::Recovered {
                times: 2,
                lasted: Duration::from_secs(900)
            })
            .await,
            "Heat is no longer limiting Wi-Fi, after limiting it 2 times over 15m 0s"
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

    fn airtimes(radios: &Readings) -> Vec<u8> {
        radios.values().copied().collect()
    }

    #[tokio::test]
    async fn a_shared_phy_interface_does_not_confirm_a_radio_is_active() {
        let root = sysfs(&[
            ("100", "57000", true),
            ("50", "114000", false),
            ("25", "114000", true),
        ]);
        let device = root.path().join("hwmon/hwmon1/device");
        std::fs::remove_file(&device).unwrap();
        std::os::unix::fs::symlink(root.path().join("ieee80211/phy0"), &device).unwrap();
        assert_eq!(airtimes(&read_radios(root.path()).await), [25]);
    }

    #[tokio::test]
    async fn a_radio_without_a_report_yet_has_no_reading() {
        let root = sysfs(&[("0", "25000", true)]);
        assert!(read_radios(root.path()).await.is_empty());
    }

    #[tokio::test]
    async fn reports_the_worst_limit_and_requires_recovery_from_both_radios() {
        let root = sysfs(&[("25", "114000", true), ("50", "114000", true)]);
        let mut watch = HeatWatch::default();
        let start = Instant::now();
        let sensor = std::fs::canonicalize(root.path().join("hwmon/hwmon0")).unwrap();
        assert_eq!(
            watch.observe(&read_radios(root.path()).await, start),
            Some(limited(25, sensor))
        );
        std::fs::write(root.path().join("hwmon/hwmon0/throttle1"), "100\n").unwrap();
        std::fs::remove_dir_all(root.path().join("net/phy1-ap0")).unwrap();
        let radios = read_radios(root.path()).await;
        assert_eq!(airtimes(&radios), [100]);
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
            Some(Report::Limited { .. })
        ));
        std::fs::remove_file(root.path().join("hwmon/hwmon1/throttle1")).unwrap();
        let radios = read_radios(root.path()).await;
        assert_eq!(airtimes(&radios), [100]);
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
