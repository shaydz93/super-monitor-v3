use crate::models::{
    auth::{LoginRequest, PasswordChangeRequest},
    config::SecurityConfig,
};
use anyhow::{anyhow, ensure, Result};
use argon2::{
    password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString},
    Argon2,
};
use rand::rngs::OsRng;
use std::{
    collections::HashMap,
    fs,
    io::Write,
    time::{Duration, Instant},
};
use tokio::sync::Mutex;
use uuid::Uuid;
const HASH_PATH: &str = "data/admin.phc";
const MAX_SESSIONS: usize = 16;
struct State {
    hash: String,
    sessions: HashMap<String, Instant>,
    attempts: u32,
    window: Instant,
}
pub struct AuthService {
    state: Mutex<State>,
    attempts_limit: u32,
    pub lifetime: Duration,
}
pub(crate) fn hash_password(password: &str) -> Result<String> {
    ensure!(
        (12..=128).contains(&password.len()) && password.trim().len() >= 12,
        "Use 12-128 password bytes"
    );
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| anyhow!("Password hashing failed"))
}
fn verify(hash: &str, password: &str) -> bool {
    password.len() <= 128
        && PasswordHash::new(hash).is_ok_and(|phc| {
            Argon2::default()
                .verify_password(password.as_bytes(), &phc)
                .is_ok()
        })
}
fn store(hash: &str, initial: bool) -> Result<()> {
    let tmp = format!("data/{}.tmp", Uuid::new_v4());
    let mut options = fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    let result = (|| -> Result<()> {
        file.write_all(hash.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if initial {
            fs::hard_link(&tmp, HASH_PATH)?;
        } else {
            fs::rename(&tmp, HASH_PATH)?;
        }
        Ok(())
    })();
    if initial || result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
impl AuthService {
    pub fn initialize(config: &SecurityConfig) -> Result<Self> {
        fs::create_dir_all("data")?;
        let hash = match fs::read_to_string(HASH_PATH) {
            Ok(hash) => {
                ensure!(
                    hash.starts_with("$argon2id$") && PasswordHash::new(&hash).is_ok(),
                    "Invalid admin hash"
                );
                hash
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let password = rpassword::prompt_password("New admin password (12-128 bytes): ")?;
                ensure!(
                    password == rpassword::prompt_password("Confirm password: ")?,
                    "Passwords differ"
                );
                let hash = hash_password(&password)?;
                store(&hash, true)?;
                hash
            }
            Err(e) => return Err(e.into()),
        };
        Ok(Self::new(hash, config))
    }
    pub(crate) fn new(hash: String, config: &SecurityConfig) -> Self {
        Self {
            state: Mutex::new(State {
                hash,
                sessions: HashMap::new(),
                attempts: 0,
                window: Instant::now(),
            }),
            attempts_limit: config.max_login_attempts.clamp(1, 10),
            lifetime: Duration::from_secs(config.session_timeout.clamp(1, 3600)),
        }
    }
    pub async fn login(&self, req: LoginRequest) -> Result<String> {
        let mut state = self.state.lock().await;
        if state.window.elapsed() >= Duration::from_secs(60) {
            state.window = Instant::now();
            state.attempts = 0;
        }
        ensure!(state.attempts < self.attempts_limit, "Rate limited");
        state.attempts += 1;
        let hash = state.hash.clone();
        ensure!(req.username == "admin", "Invalid login");
        let valid = tokio::task::spawn_blocking(move || verify(&hash, &req.password)).await?;
        ensure!(valid, "Invalid login");
        state.sessions.retain(|_, expiry| *expiry > Instant::now());
        ensure!(state.sessions.len() < MAX_SESSIONS, "Session limit");
        let token = Uuid::new_v4().to_string();
        state
            .sessions
            .insert(token.clone(), Instant::now() + self.lifetime);
        Ok(token)
    }
    pub async fn verify_token(&self, token: &str) -> bool {
        let mut state = self.state.lock().await;
        state.sessions.retain(|_, expiry| *expiry > Instant::now());
        state.sessions.contains_key(token)
    }
    pub async fn logout(&self, token: &str) {
        self.state.lock().await.sessions.remove(token);
    }
    pub async fn change_password(&self, token: &str, req: PasswordChangeRequest) -> Result<()> {
        let mut state = self.state.lock().await;
        ensure!(
            state
                .sessions
                .get(token)
                .is_some_and(|t| *t > Instant::now()),
            "Expired session"
        );
        ensure!(req.new_password == req.confirm_password, "Passwords differ");
        let old = state.hash.clone();
        let hash = tokio::task::spawn_blocking(move || {
            ensure!(verify(&old, &req.current_password), "Invalid login");
            hash_password(&req.new_password)
        })
        .await??;
        store(&hash, false)?;
        state.hash = hash;
        state.sessions.clear();
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn logout_revokes_and_login_is_bounded() {
        let password = Uuid::new_v4().to_string();
        let auth = AuthService::new(
            hash_password(&password).unwrap(),
            &SecurityConfig {
                max_login_attempts: 1,
                ..Default::default()
            },
        );
        let request = || LoginRequest {
            username: "admin".into(),
            password: password.clone(),
        };
        let token = auth.login(request()).await.unwrap();
        assert!(auth.verify_token(&token).await);
        auth.logout(&token).await;
        assert!(!auth.verify_token(&token).await);
        assert!(auth.login(request()).await.is_err());
    }
}
