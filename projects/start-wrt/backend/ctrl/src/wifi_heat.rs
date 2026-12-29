//! Records in the activity log when heat slows Wi-Fi: a `wifi.heat` entry when
//! an episode starts and another when it ends.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::ssh_sessions::format_duration;

const SYSFS: &str = "/sys/class";
const POLL: Duration = Duration::from_secs(30);
/// Unbroken full speed that ends an episode. A radio under constant load
/// recovers for minutes at a time between slowdowns.
const RECOVERED: Duration = Duration::from_secs(15 * 60);
const FULL_SPEED: u8 = 100;

/// Watches the radios for the daemon's lifetime.
pub async fn run() {
    let mut watch = HeatWatch::default();
    loop {
        let radio = slowest_radio(Path::new(SYSFS)).await;
        match watch.observe(radio, Instant::now()) {
            Some(report @ Report::Slowed(_)) => {
                crate::activity::log("wifi", "heat", false, &describe(report), None)
            }
            Some(report @ Report::Recovered { .. }) => {
                crate::activity::log("wifi", "heat", true, &describe(report), None)
            }
            None => (),
        }
        tokio::time::sleep(POLL).await;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Radio {
    /// Percent of its transmit time the firmware allows.
    speed: u8,
    /// Read for a slowed radio alone.
    celsius: Option<u32>,
}

/// `None` when no radio is on, or none reports its throttling.
async fn slowest_radio(sysfs: &Path) -> Option<Radio> {
    let on = radios_on(&sysfs.join("net")).await;
    let mut entries = tokio::fs::read_dir(sysfs.join("hwmon")).await.ok()?;
    let mut slowest: Option<(u8, PathBuf)> = None;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let dir = entry.path();
        // The driver keeps its last report while the radio is off.
        match tokio::fs::canonicalize(dir.join("device")).await {
            Ok(radio) if on.contains(&radio) => (),
            _ => continue,
        }
        // Reads 0 until the firmware first reports.
        let Some(speed) = read_number(&dir.join("throttle1"))
            .await
            .and_then(|n| u8::try_from(n).ok())
            .filter(|n| (1..=FULL_SPEED).contains(n))
        else {
            continue;
        };
        if slowest.as_ref().is_none_or(|(s, _)| speed < *s) {
            slowest = Some((speed, dir));
        }
    }
    let (speed, dir) = slowest?;
    let celsius = if speed < FULL_SPEED {
        read_number(&dir.join("temp1_input"))
            .await
            .map(|millidegrees| millidegrees / 1000)
            .filter(|t| (1..150).contains(t))
    } else {
        None
    };
    Some(Radio { speed, celsius })
}

/// The radios with a network interface, by device path.
async fn radios_on(net: &Path) -> Vec<PathBuf> {
    let mut radios = Vec::new();
    let Ok(mut entries) = tokio::fs::read_dir(net).await else {
        return radios;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if let Ok(radio) = tokio::fs::canonicalize(entry.path().join("phy80211")).await {
            radios.push(radio);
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

/// What an entry reports.
#[derive(Debug, PartialEq, Eq)]
enum Report {
    Slowed(Radio),
    Recovered { times: u32, lasted: Duration },
}

struct Episode {
    started: Instant,
    times: u32,
    full_speed_since: Option<Instant>,
}

#[derive(Default)]
struct HeatWatch(Option<Episode>);

impl HeatWatch {
    fn observe(&mut self, radio: Option<Radio>, now: Instant) -> Option<Report> {
        let Some(radio) = radio else {
            self.0 = None;
            return None;
        };
        if radio.speed < FULL_SPEED {
            let Some(episode) = &mut self.0 else {
                self.0 = Some(Episode {
                    started: now,
                    times: 1,
                    full_speed_since: None,
                });
                return Some(Report::Slowed(radio));
            };
            if episode.full_speed_since.take().is_some() {
                episode.times += 1;
            }
            return None;
        }
        let episode = self.0.as_mut()?;
        let cooled = *episode.full_speed_since.get_or_insert(now);
        if now - cooled < RECOVERED {
            return None;
        }
        let report = Report::Recovered {
            times: episode.times,
            lasted: cooled - episode.started,
        };
        self.0 = None;
        Some(report)
    }
}

fn describe(report: Report) -> String {
    match report {
        Report::Slowed(Radio { speed, celsius }) => {
            let at = celsius
                .map(|t| format!(" (radio at {t} °C)"))
                .unwrap_or_default();
            format!("Heat slowed Wi-Fi to {speed}%{at}")
        }
        Report::Recovered { times, lasted } => {
            let lasted = format_duration(lasted);
            if times == 1 {
                format!("Wi-Fi is back to full speed after heat slowed it for {lasted}")
            } else {
                format!(
                    "Wi-Fi is back to full speed after heat slowed it {times} times over {lasted}"
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(speed: u8) -> Option<Radio> {
        Some(Radio {
            speed,
            celsius: (speed < FULL_SPEED).then_some(114),
        })
    }

    /// Feeds one reading per poll and returns each report with its minute.
    fn replay(readings: impl IntoIterator<Item = Option<Radio>>) -> Vec<(u64, Report)> {
        let mut watch = HeatWatch::default();
        let start = Instant::now();
        readings
            .into_iter()
            .enumerate()
            .filter_map(|(i, radio)| {
                let elapsed = POLL * i as u32;
                watch
                    .observe(radio, start + elapsed)
                    .map(|report| (elapsed.as_secs() / 60, report))
            })
            .collect()
    }

    fn minutes(speed: u8, minutes: usize) -> impl Iterator<Item = Option<Radio>> {
        std::iter::repeat_n(at(speed), minutes * 2)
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
                (16, Report::Slowed(at(50).unwrap())),
                (
                    46,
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
        assert_eq!(reports[2], (23, Report::Slowed(at(25).unwrap())));
    }

    #[test]
    fn turning_the_radios_off_ends_an_episode_without_a_report() {
        let reports = replay(minutes(50, 3).chain([None]).chain(minutes(100, 30)));
        assert_eq!(reports.len(), 1);
    }

    #[test]
    fn a_radio_at_full_speed_reports_nothing() {
        assert!(replay(minutes(100, 120)).is_empty());
    }

    #[test]
    fn entries_say_how_much_and_how_long() {
        assert_eq!(
            describe(Report::Slowed(at(50).unwrap())),
            "Heat slowed Wi-Fi to 50% (radio at 114 °C)"
        );
        assert_eq!(
            describe(Report::Slowed(Radio {
                speed: 25,
                celsius: None
            })),
            "Heat slowed Wi-Fi to 25%"
        );
        assert_eq!(
            describe(Report::Recovered {
                times: 1,
                lasted: Duration::from_secs(210)
            }),
            "Wi-Fi is back to full speed after heat slowed it for 3m 30s"
        );
        assert_eq!(
            describe(Report::Recovered {
                times: 2,
                lasted: Duration::from_secs(900)
            }),
            "Wi-Fi is back to full speed after heat slowed it 2 times over 15m 0s"
        );
    }

    /// A `/sys/class` with a sensor on each radio and an interface on each radio that is on.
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
    async fn reads_the_slowest_radio() {
        let root = sysfs(&[("100", "90000", true), ("50", "114000", true)]);
        assert_eq!(slowest_radio(root.path()).await, at(50));
        let root = sysfs(&[("100", "90000", true), ("100", "90000", true)]);
        assert_eq!(slowest_radio(root.path()).await, at(100));
    }

    #[tokio::test]
    async fn a_radio_that_is_off_keeps_a_stale_reading() {
        let root = sysfs(&[("100", "57000", true), ("50", "57000", false)]);
        assert_eq!(slowest_radio(root.path()).await, at(100));
        let root = sysfs(&[("100", "57000", false), ("50", "57000", false)]);
        assert_eq!(slowest_radio(root.path()).await, None);
    }

    #[tokio::test]
    async fn a_radio_without_a_report_yet_is_not_slowed() {
        let root = sysfs(&[("0", "25000", true)]);
        assert_eq!(slowest_radio(root.path()).await, None);
    }

    #[tokio::test]
    async fn a_router_without_sensors_has_no_radio() {
        let root = tempfile::tempdir().unwrap();
        assert_eq!(slowest_radio(root.path()).await, None);
    }
}
