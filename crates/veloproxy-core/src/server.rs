use crate::auth::Authenticator;
use crate::config::{AppConfig, ForwardProtocol, PortMode, RuntimeStatus};
use crate::{forward, http_proxy, socks5};
use anyhow::{Context, Result};
use chrono::Utc;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

/// Thread-safe proxy traffic and connection metrics.
#[derive(Debug, Default)]
pub struct ProxyMetrics {
    pub active_connections: AtomicU64,
    pub total_connections: AtomicU64,
    pub bytes_sent: AtomicU64,
    pub bytes_received: AtomicU64,
    pub auth_failures: AtomicU64,
}

impl ProxyMetrics {
    pub fn on_connect(&self) {
        self.active_connections.fetch_add(1, Ordering::Relaxed);
        self.total_connections.fetch_add(1, Ordering::Relaxed);
    }

    pub fn on_disconnect(&self) {
        self.active_connections.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn add_bytes(&self, sent: u64, received: u64) {
        self.bytes_sent.fetch_add(sent, Ordering::Relaxed);
        self.bytes_received.fetch_add(received, Ordering::Relaxed);
    }

    pub fn inc_auth_failures(&self) {
        self.auth_failures.fetch_add(1, Ordering::Relaxed);
    }

    pub fn snapshot(&self, endpoints: Vec<String>, last_error: Option<String>) -> RuntimeStatus {
        RuntimeStatus {
            running: true,
            pid: std::process::id(),
            updated_at: Utc::now(),
            endpoints,
            active_connections: self.active_connections.load(Ordering::Relaxed),
            total_connections: self.total_connections.load(Ordering::Relaxed),
            bytes_sent: self.bytes_sent.load(Ordering::Relaxed),
            bytes_received: self.bytes_received.load(Ordering::Relaxed),
            auth_failures: self.auth_failures.load(Ordering::Relaxed),
            last_error,
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum ListenerKind {
    Socks5,
    Http,
    Mixed,
}

/// Running proxy & port-forwarding server instance with graceful shutdown.
pub struct ProxyServer {
    cancel: CancellationToken,
    tasks: Vec<JoinHandle<()>>,
    metrics: Arc<ProxyMetrics>,
    endpoints: Vec<String>,
}

impl ProxyServer {
    pub async fn start(config: AppConfig) -> Result<Self> {
        config.validate()?;
        let metrics = Arc::new(ProxyMetrics::default());
        Self::start_with_metrics(config, metrics).await
    }

    pub async fn start_with_metrics(
        config: AppConfig,
        metrics: Arc<ProxyMetrics>,
    ) -> Result<Self> {
        config.validate()?;
        let auth = Arc::new(Authenticator::new(config.auth.clone()));
        let timeout = Duration::from_secs(config.connect_timeout_secs.max(1));
        let udp_enabled = config.socks5_udp_enabled;
        let cancel = CancellationToken::new();
        let mut tasks = Vec::new();
        let mut endpoints = Vec::new();

        match config.port_mode {
            PortMode::Separate => {
                if config.socks5_enabled {
                    let addr = format!("{}:{}", config.bind_addr, config.socks5_port);
                    let listener = TcpListener::bind(&addr)
                        .await
                        .with_context(|| format!("failed to bind SOCKS5 listener on {addr}"))?;
                    let local_addr = listener.local_addr()?;
                    let udp_tag = if udp_enabled { "+UDP" } else { "" };
                    info!("SOCKS5{udp_tag} proxy listening on {local_addr}");
                    endpoints.push(format!("SOCKS5{udp_tag}://{local_addr}"));
                    tasks.push(spawn_accept_loop(
                        listener,
                        ListenerKind::Socks5,
                        auth.clone(),
                        metrics.clone(),
                        timeout,
                        udp_enabled,
                        cancel.clone(),
                    ));
                }
                if config.http_enabled {
                    let addr = format!("{}:{}", config.bind_addr, config.http_port);
                    let listener = TcpListener::bind(&addr)
                        .await
                        .with_context(|| format!("failed to bind HTTP listener on {addr}"))?;
                    let local_addr = listener.local_addr()?;
                    info!("HTTP proxy listening on {local_addr}");
                    endpoints.push(format!("HTTP://{local_addr}"));
                    tasks.push(spawn_accept_loop(
                        listener,
                        ListenerKind::Http,
                        auth.clone(),
                        metrics.clone(),
                        timeout,
                        udp_enabled,
                        cancel.clone(),
                    ));
                }
            }
            PortMode::Mixed => {
                let addr = format!("{}:{}", config.bind_addr, config.mixed_port);
                let listener = TcpListener::bind(&addr)
                    .await
                    .with_context(|| format!("failed to bind Mixed proxy listener on {addr}"))?;
                let local_addr = listener.local_addr()?;
                let udp_tag = if udp_enabled { "+UDP" } else { "" };
                info!("Mixed (SOCKS5{udp_tag} + HTTP) proxy listening on {local_addr}");
                endpoints.push(format!("MIXED{udp_tag}://{local_addr}"));
                tasks.push(spawn_accept_loop(
                    listener,
                    ListenerKind::Mixed,
                    auth.clone(),
                    metrics.clone(),
                    timeout,
                    udp_enabled,
                    cancel.clone(),
                ));
            }
        }

        // Start enabled TCP / UDP port forwarding rules
        for rule in &config.forwards {
            if !rule.enabled {
                continue;
            }
            let listen_addr = rule.normalized_listen_addr()?;
            let target = rule.target_addr.trim().to_string();

            if matches!(
                rule.protocol,
                ForwardProtocol::Tcp | ForwardProtocol::TcpUdp
            ) {
                let (bound, task) = forward::start_tcp_forward(
                    listen_addr,
                    target.clone(),
                    metrics.clone(),
                    timeout,
                    cancel.clone(),
                )
                .await?;
                endpoints.push(format!("TCP-FWD://{bound} -> {target}"));
                tasks.push(task);
            }

            if matches!(
                rule.protocol,
                ForwardProtocol::Udp | ForwardProtocol::TcpUdp
            ) {
                let (bound, task) = forward::start_udp_forward(
                    listen_addr,
                    target.clone(),
                    metrics.clone(),
                    cancel.clone(),
                )
                .await?;
                endpoints.push(format!("UDP-FWD://{bound} -> {target}"));
                tasks.push(task);
            }
        }

        Ok(Self {
            cancel,
            tasks,
            metrics,
            endpoints,
        })
    }

    pub fn metrics(&self) -> Arc<ProxyMetrics> {
        self.metrics.clone()
    }

    pub fn endpoints(&self) -> &[String] {
        &self.endpoints
    }

    pub async fn shutdown(self) {
        self.cancel.cancel();
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_accept_loop(
    listener: TcpListener,
    kind: ListenerKind,
    auth: Arc<Authenticator>,
    metrics: Arc<ProxyMetrics>,
    connect_timeout: Duration,
    udp_enabled: bool,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    debug!("Listener {:?} shutting down", kind);
                    break;
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((stream, peer_addr)) => {
                            let auth = auth.clone();
                            let metrics = metrics.clone();
                            tokio::spawn(async move {
                                metrics.on_connect();
                                let res = dispatch_connection(
                                    stream,
                                    peer_addr,
                                    kind,
                                    auth,
                                    metrics.clone(),
                                    connect_timeout,
                                    udp_enabled,
                                ).await;
                                metrics.on_disconnect();
                                if let Err(e) = res {
                                    debug!("connection from {peer_addr} ended: {e:#}");
                                }
                            });
                        }
                        Err(e) => {
                            warn!("accept error on {:?} listener: {e}", kind);
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
    })
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_connection(
    stream: TcpStream,
    peer_addr: std::net::SocketAddr,
    kind: ListenerKind,
    auth: Arc<Authenticator>,
    metrics: Arc<ProxyMetrics>,
    connect_timeout: Duration,
    udp_enabled: bool,
) -> Result<()> {
    match kind {
        ListenerKind::Socks5 => {
            socks5::handle_connection(
                stream,
                peer_addr,
                auth,
                metrics,
                connect_timeout,
                udp_enabled,
            )
            .await
        }
        ListenerKind::Http => {
            http_proxy::handle_connection(stream, peer_addr, auth, metrics, connect_timeout).await
        }
        ListenerKind::Mixed => {
            let mut peek_buf = [0u8; 1];
            let n = tokio::time::timeout(Duration::from_secs(10), stream.peek(&mut peek_buf))
                .await
                .context("timed out waiting for protocol detection byte")??;
            if n == 0 {
                return Ok(());
            }
            if peek_buf[0] == 0x05 {
                socks5::handle_connection(
                    stream,
                    peer_addr,
                    auth,
                    metrics,
                    connect_timeout,
                    udp_enabled,
                )
                .await
            } else {
                http_proxy::handle_connection(stream, peer_addr, auth, metrics, connect_timeout)
                    .await
            }
        }
    }
}

/// Long-running service loop that hot-reloads `config.toml` changes and
/// publishes live metrics to `status.json`.
pub struct ServiceRunner {
    config_path: PathBuf,
    status_path: PathBuf,
}

impl ServiceRunner {
    pub fn new(config_path: PathBuf, status_path: PathBuf) -> Self {
        Self {
            config_path,
            status_path,
        }
    }

    pub async fn run(&self, shutdown: CancellationToken) -> Result<()> {
        let metrics = Arc::new(ProxyMetrics::default());
        let mut current_config = AppConfig::load_or_default(&self.config_path);
        let mut last_mtime = file_mtime(&self.config_path);
        let mut last_error: Option<String> = None;

        let mut server =
            match ProxyServer::start_with_metrics(current_config.clone(), metrics.clone()).await {
                Ok(srv) => Some(srv),
                Err(e) => {
                    error!("Failed to start proxy server: {e:#}");
                    last_error = Some(format!("{e:#}"));
                    None
                }
            };

        let mut tick = tokio::time::interval(Duration::from_secs(1));

        loop {
            tokio::select! {
                _ = shutdown.cancelled() => {
                    info!("ServiceRunner received shutdown signal");
                    break;
                }
                _ = tick.tick() => {
                    // Hot-reload if config.toml modified
                    let mtime = file_mtime(&self.config_path);
                    if mtime != last_mtime {
                        last_mtime = mtime;
                        match AppConfig::load_from(&self.config_path) {
                            Ok(new_cfg) if new_cfg != current_config => {
                                info!("Detected config change, reloading proxy & forwarding listeners...");
                                if let Some(old_srv) = server.take() {
                                    old_srv.shutdown().await;
                                }
                                match ProxyServer::start_with_metrics(new_cfg.clone(), metrics.clone()).await {
                                    Ok(new_srv) => {
                                        current_config = new_cfg;
                                        server = Some(new_srv);
                                        last_error = None;
                                    }
                                    Err(e) => {
                                        error!("Failed to reload proxy server: {e:#}");
                                        last_error = Some(format!("{e:#}"));
                                    }
                                }
                            }
                            Ok(_) => {}
                            Err(e) => {
                                warn!("Failed to reload config: {e:#}");
                                last_error = Some(format!("{e:#}"));
                            }
                        }
                    }

                    // Publish status snapshot for GUI
                    let endpoints = server
                        .as_ref()
                        .map(|s| s.endpoints().to_vec())
                        .unwrap_or_default();
                    let mut status = metrics.snapshot(endpoints, last_error.clone());
                    status.running = server.is_some();
                    let _ = status.save_to(&self.status_path);
                }
            }
        }

        if let Some(srv) = server.take() {
            srv.shutdown().await;
        }

        let mut stopped = metrics.snapshot(Vec::new(), None);
        stopped.running = false;
        let _ = stopped.save_to(&self.status_path);

        Ok(())
    }
}

fn file_mtime(path: &PathBuf) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}
