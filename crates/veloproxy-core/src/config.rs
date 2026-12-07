use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Port listening mode for VeloProxy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum PortMode {
    /// Run SOCKS5 and HTTP on separate configurable ports.
    #[default]
    Separate,
    /// Run a single mixed port that auto-detects SOCKS5 vs HTTP.
    Mixed,
}

/// Username/password authentication settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthConfig {
    pub enabled: bool,
    pub username: String,
    pub password: String,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            username: "admin".to_string(),
            password: String::new(),
        }
    }
}

/// Main persistent application configuration shared between the GUI and Service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// Listen IP address, e.g. "127.0.0.1" (local only) or "0.0.0.0" (LAN).
    pub bind_addr: String,
    /// Separate ports or single mixed port.
    pub port_mode: PortMode,
    /// Enable SOCKS5 listener when in `Separate` mode.
    pub socks5_enabled: bool,
    /// SOCKS5 port when in `Separate` mode.
    pub socks5_port: u16,
    /// Enable HTTP/HTTPS listener when in `Separate` mode.
    pub http_enabled: bool,
    /// HTTP/HTTPS port when in `Separate` mode.
    pub http_port: u16,
    /// Unified port when in `Mixed` mode.
    pub mixed_port: u16,
    /// Username/password authentication configuration.
    pub auth: AuthConfig,
    /// Outbound TCP connect timeout in seconds.
    pub connect_timeout_secs: u64,
    /// Minimize GUI window to system tray when clicking close button.
    pub minimize_to_tray_on_close: bool,
    /// Start GUI hidden in system tray.
    pub start_minimized: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            bind_addr: "127.0.0.1".to_string(),
            port_mode: PortMode::Separate,
            socks5_enabled: true,
            socks5_port: 1080,
            http_enabled: true,
            http_port: 8080,
            mixed_port: 7890,
            auth: AuthConfig::default(),
            connect_timeout_secs: 15,
            minimize_to_tray_on_close: true,
            start_minimized: false,
        }
    }
}

impl AppConfig {
    /// Returns the shared default configuration directory.
    ///
    /// On Windows, uses `%PROGRAMDATA%\VeloProxy` so both the Windows Service
    /// (running under `LocalSystem`) and the desktop GUI client read/write
    /// the exact same configuration file.
    pub fn default_config_dir() -> PathBuf {
        #[cfg(target_os = "windows")]
        {
            if let Ok(program_data) = std::env::var("PROGRAMDATA") {
                return PathBuf::from(program_data).join("VeloProxy");
            }
            PathBuf::from(r"C:\ProgramData\VeloProxy")
        }

        #[cfg(target_os = "macos")]
        {
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home)
                    .join("Library")
                    .join("Application Support")
                    .join("VeloProxy");
            }
            PathBuf::from("/tmp/veloproxy")
        }

        #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
        {
            if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
                if !xdg.is_empty() {
                    return PathBuf::from(xdg).join("veloproxy");
                }
            }
            if let Ok(home) = std::env::var("HOME") {
                return PathBuf::from(home).join(".config").join("veloproxy");
            }
            PathBuf::from("/tmp/veloproxy")
        }
    }

    pub fn default_config_path() -> PathBuf {
        Self::default_config_dir().join("config.toml")
    }

    pub fn default_status_path() -> PathBuf {
        Self::default_config_dir().join("status.json")
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("failed to read config from {}", path.display()))?;
        let cfg: Self = toml::from_str(&content)
            .with_context(|| format!("failed to parse TOML config at {}", path.display()))?;
        Ok(cfg)
    }

    pub fn load_or_default(path: &Path) -> Self {
        match Self::load_from(path) {
            Ok(cfg) => cfg,
            Err(_) => {
                let cfg = Self::default();
                let _ = cfg.save_to(path);
                cfg
            }
        }
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create config dir {}", parent.display()))?;
        }
        let serialized = toml::to_string_pretty(self).context("failed to serialize config")?;
        let tmp_path = path.with_extension("toml.tmp");
        if std::fs::write(&tmp_path, &serialized).is_ok() {
            if std::fs::rename(&tmp_path, path).is_ok() {
                return Ok(());
            }
            let _ = std::fs::remove_file(&tmp_path);
        }
        std::fs::write(path, serialized)
            .with_context(|| format!("failed to write config to {}", path.display()))?;
        Ok(())
    }

    /// Validate configuration before starting listeners or saving.
    pub fn validate(&self) -> Result<()> {
        if self.bind_addr.trim().is_empty() {
            anyhow::bail!("监听地址不能为空");
        }
        let _: std::net::IpAddr = self
            .bind_addr
            .parse()
            .with_context(|| format!("无效的监听 IP 地址: {}", self.bind_addr))?;

        match self.port_mode {
            PortMode::Separate => {
                if !self.socks5_enabled && !self.http_enabled {
                    anyhow::bail!("独立端口模式下至少需要启用 SOCKS5 或 HTTP 中的一个");
                }
                if self.socks5_enabled && self.socks5_port == 0 {
                    anyhow::bail!("SOCKS5 端口不能为 0");
                }
                if self.http_enabled && self.http_port == 0 {
                    anyhow::bail!("HTTP 端口不能为 0");
                }
                if self.socks5_enabled && self.http_enabled && self.socks5_port == self.http_port {
                    anyhow::bail!("独立端口模式下 SOCKS5 与 HTTP 端口不能相同，请改用混合端口模式");
                }
            }
            PortMode::Mixed => {
                if self.mixed_port == 0 {
                    anyhow::bail!("混合端口不能为 0");
                }
            }
        }

        if self.auth.enabled {
            if self.auth.username.trim().is_empty() {
                anyhow::bail!("启用身份验证时，用户名不能为空");
            }
            if self.auth.password.is_empty() {
                anyhow::bail!("启用身份验证时，密码不能为空");
            }
            if self.auth.username.len() > 255 || self.auth.password.len() > 255 {
                anyhow::bail!("SOCKS5 协议要求用户名和密码长度均不能超过 255 字节");
            }
        }

        Ok(())
    }

    /// Human-readable summary of active listening endpoints.
    pub fn active_endpoints(&self) -> Vec<String> {
        match self.port_mode {
            PortMode::Separate => {
                let mut list = Vec::new();
                if self.socks5_enabled {
                    list.push(format!("SOCKS5://{}:{}", self.bind_addr, self.socks5_port));
                }
                if self.http_enabled {
                    list.push(format!("HTTP://{}:{}", self.bind_addr, self.http_port));
                }
                list
            }
            PortMode::Mixed => {
                vec![format!(
                    "MIXED(SOCKS5+HTTP)://{}:{}",
                    self.bind_addr, self.mixed_port
                )]
            }
        }
    }
}

/// Snapshot of runtime metrics written by the service process for GUI consumption.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RuntimeStatus {
    pub running: bool,
    pub pid: u32,
    pub updated_at: DateTime<Utc>,
    pub endpoints: Vec<String>,
    pub active_connections: u64,
    pub total_connections: u64,
    pub bytes_sent: u64,
    pub bytes_received: u64,
    pub auth_failures: u64,
    pub last_error: Option<String>,
}

impl RuntimeStatus {
    pub fn load_from(path: &Path) -> Option<Self> {
        let content = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&content).ok()
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, &json).is_ok() {
            if std::fs::rename(&tmp, path).is_ok() {
                return Ok(());
            }
            let _ = std::fs::remove_file(&tmp);
        }
        std::fs::write(path, json)?;
        Ok(())
    }
}
