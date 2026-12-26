use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

#[derive(Deserialize)]
pub struct PasswordChangeRequest {
    pub current_password: String,
    pub new_password: String,
    pub confirm_password: String,
}

#[derive(Serialize)]
pub struct DashboardData {
    pub status: Vec<String>,
    pub anomalies: Vec<String>,
    pub has_anomaly: bool,
    pub graphs: serde_json::Value,
}
