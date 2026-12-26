use crate::models::{
    config::MonitoringConfig,
    metrics::{BaselineStats, SystemMetrics},
};
use anyhow::Result;
use std::collections::{HashMap, VecDeque};
use std::io::SeekFrom;
use std::time::Duration;
use sysinfo::{Disks, Networks, System};
use tokio::{
    fs,
    io::{AsyncReadExt, AsyncSeekExt},
    net::TcpStream,
    time::{timeout, Instant},
};
const MIN_SAMPLES: usize = 20;
const MAX_HISTORY: usize = 600;
pub struct MonitorService {
    config: MonitoringConfig,
    system: Option<System>,
    metrics_history: VecDeque<SystemMetrics>,
    baselines: HashMap<String, BaselineStats>,
}
impl MonitorService {
    pub fn new(mut config: MonitoringConfig) -> Self {
        config.window_size = config.window_size.clamp(MIN_SAMPLES, MAX_HISTORY);
        config.monitored_hosts.truncate(16);
        config
            .monitored_hosts
            .retain(|h| !h.is_empty() && h.len() <= 253);
        Self {
            config,
            system: None,
            metrics_history: VecDeque::new(),
            baselines: HashMap::new(),
        }
    }
    pub async fn update(&mut self) -> Result<()> {
        let mut metrics = SystemMetrics::new();
        let warmed_up = self.system.is_some();
        let system = self.system.get_or_insert_with(System::new);
        system.refresh_cpu();
        system.refresh_memory();
        if warmed_up && !system.cpus().is_empty() {
            metrics.cpu_percent = Some(system.global_cpu_info().cpu_usage() as f64);
        }
        if system.total_memory() > 0 {
            metrics.ram_percent =
                Some(100.0 * system.used_memory() as f64 / system.total_memory() as f64);
        }
        let disks = Disks::new_with_refreshed_list();
        let mut total = 0.0;
        let mut used = 0.0;
        for disk in &disks {
            total += disk.total_space() as f64;
            used += disk.total_space().saturating_sub(disk.available_space()) as f64;
        }
        if total > 0.0 {
            metrics.disk_percent = Some(100.0 * used / total);
        }
        let interfaces = Networks::new_with_refreshed_list().len();
        metrics.interfaces = (interfaces > 0).then_some(interfaces);
        metrics.temperature = temperature().await;
        metrics.failed_logins = failed_logins().await;
        for host in &self.config.monitored_hosts {
            let start = Instant::now();
            let result = timeout(
                Duration::from_secs(2),
                TcpStream::connect((host.as_str(), 80)),
            )
            .await;
            let elapsed =
                matches!(result, Ok(Ok(_))).then(|| start.elapsed().as_secs_f64() * 1000.0);
            metrics.host_status.insert(host.clone(), elapsed);
        }
        self.record(metrics);
        Ok(())
    }
    fn record(&mut self, metrics: SystemMetrics) {
        if self.metrics_history.len() >= self.config.window_size {
            self.metrics_history.pop_front();
        }
        self.metrics_history.push_back(metrics);
    }
    pub fn learn_baseline(&mut self) {
        self.baselines.clear();
        let mut samples: HashMap<String, Vec<f64>> = HashMap::new();
        for metrics in &self.metrics_history {
            for (name, value) in readings(metrics) {
                if let Some(value) = value {
                    samples.entry(name).or_default().push(value);
                }
            }
        }
        for (name, values) in samples {
            if values.len() < MIN_SAMPLES {
                continue;
            }
            let mean = values.iter().sum::<f64>() / values.len() as f64;
            let variance =
                values.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / values.len() as f64;
            self.baselines.insert(
                name,
                BaselineStats {
                    mean,
                    std: variance.sqrt(),
                },
            );
        }
    }
    pub fn detect_anomalies(&self) -> (Vec<String>, bool) {
        let Some(latest) = self.metrics_history.back() else {
            return (vec!["No samples".into()], false);
        };
        let mut alerts = Vec::new();
        for (name, value) in readings(latest) {
            if let (Some(value), Some(stats)) = (value, self.baselines.get(&name)) {
                if (value - stats.mean).abs() > self.config.anomaly_threshold * stats.std {
                    alerts.push(format!(
                        "Anomaly: {name} {value:.1} (mean {:.1})",
                        stats.mean
                    ));
                }
            }
        }
        for (host, value) in &latest.host_status {
            if value.is_none() {
                alerts.push(format!("TCP port 80 probe unavailable: {host}"));
            }
        }
        if alerts.is_empty() {
            let message = if self.baselines.is_empty() {
                "Learning..."
            } else {
                "No anomalies in evaluated metrics"
            };
            return (vec![message.into()], false);
        }
        (alerts, true)
    }
    pub fn status_report(&self) -> Vec<String> {
        let Some(latest) = self.metrics_history.back() else {
            return vec!["No data available".into()];
        };
        let mut lines = vec![latest.timestamp.to_rfc3339()];
        for (name, value) in readings(latest) {
            let text = value
                .map(|v| format!("{v:.1}"))
                .unwrap_or_else(|| "UNKNOWN".into());
            lines.push(format!("{name}: {text}"));
        }
        lines
    }
    pub fn get_metrics_history(&self) -> &VecDeque<SystemMetrics> {
        &self.metrics_history
    }
}
fn readings(m: &SystemMetrics) -> Vec<(String, Option<f64>)> {
    let mut values = vec![
        ("CPU %".into(), m.cpu_percent),
        ("RAM %".into(), m.ram_percent),
        ("Disk %".into(), m.disk_percent),
        ("Thermal zone (C)".into(), m.temperature),
        ("Interfaces".into(), m.interfaces.map(|n| n as f64)),
        (
            "Failed password lines".into(),
            m.failed_logins.map(f64::from),
        ),
    ];
    for (host, value) in &m.host_status {
        values.push((format!("TCP ms: {host}"), *value));
    }
    values
}
async fn temperature() -> Option<f64> {
    #[cfg(target_os = "linux")]
    for zone in 0..5 {
        let path = format!("/sys/class/thermal/thermal_zone{zone}/temp");
        if let Ok(text) = fs::read_to_string(path).await {
            if let Ok(raw) = text.trim().parse::<i32>() {
                if (-100_000..=250_000).contains(&raw) {
                    return Some(f64::from(raw) / 1000.0);
                }
            }
        }
    }
    None
}
async fn failed_logins() -> Option<u32> {
    const LIMIT: u64 = 256 * 1024;
    if !cfg!(target_os = "linux") {
        return None;
    }
    for path in ["/var/log/auth.log", "/var/log/secure"] {
        let Ok(mut file) = fs::File::open(path).await else {
            continue;
        };
        let metadata = file.metadata().await.ok()?;
        if !metadata.is_file() {
            continue;
        }
        let offset = metadata.len().saturating_sub(LIMIT);
        file.seek(SeekFrom::Start(offset)).await.ok()?;
        let mut bytes = Vec::new();
        file.take(LIMIT).read_to_end(&mut bytes).await.ok()?;
        let tail = if offset > 0 {
            &bytes[bytes.iter().position(|&b| b == b'\n')? + 1..]
        } else {
            &bytes[..]
        };
        return Some(count_failures(std::str::from_utf8(tail).ok()?));
    }
    None
}
fn count_failures(text: &str) -> u32 {
    text.lines()
        .rev()
        .take(500)
        .filter(|line| line.contains("Failed password"))
        .count() as u32
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_history_and_missing_data() {
        let mut monitor = MonitorService::new(MonitoringConfig {
            window_size: usize::MAX,
            ..Default::default()
        });
        for _ in 0..=MAX_HISTORY {
            monitor.record(SystemMetrics::new());
        }
        assert_eq!(monitor.metrics_history.len(), MAX_HISTORY);
        monitor.learn_baseline();
        assert!(monitor.baselines.is_empty());
        assert!(monitor
            .status_report()
            .iter()
            .any(|s| s.contains("UNKNOWN")));
        assert_eq!(count_failures("ok"), 0);
        assert_eq!(count_failures("Failed password\n"), 1);
        assert_eq!(
            count_failures(&format!("Failed password\n{}", "ok\n".repeat(500))),
            0
        );
    }
    #[test]
    fn flags_outlier_but_not_missing_temperature() {
        let mut monitor = MonitorService::new(Default::default());
        for i in 0..30 {
            let mut m = SystemMetrics::new();
            m.temperature = Some(40.0 + (i % 2) as f64);
            monitor.record(m);
        }
        monitor.learn_baseline();
        assert!(!monitor.detect_anomalies().1);
        let mut hot = SystemMetrics::new();
        hot.temperature = Some(90.0);
        monitor.record(hot);
        monitor.learn_baseline();
        assert!(monitor.detect_anomalies().1);
        monitor.record(SystemMetrics::new());
        monitor.learn_baseline();
        assert!(!monitor.detect_anomalies().1);
    }
}
