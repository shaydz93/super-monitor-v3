use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemMetrics {
    pub timestamp: DateTime<Utc>,
    pub cpu_percent: Option<f64>,
    pub ram_percent: Option<f64>,
    pub disk_percent: Option<f64>,
    pub temperature: Option<f64>,
    pub interfaces: Option<usize>,
    pub failed_logins: Option<u32>,
    pub host_status: HashMap<String, Option<f64>>,
}
impl SystemMetrics {
    pub fn new() -> Self {
        Self {
            timestamp: Utc::now(),
            cpu_percent: None,
            ram_percent: None,
            disk_percent: None,
            temperature: None,
            interfaces: None,
            failed_logins: None,
            host_status: HashMap::new(),
        }
    }
}
#[derive(Debug, Clone)]
pub struct BaselineStats {
    pub mean: f64,
    pub std: f64,
}
