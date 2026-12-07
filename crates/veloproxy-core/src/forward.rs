use crate::server::ProxyMetrics;
use anyhow::{Context, Result};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

const UDP_SESSION_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// Start a TCP port forwarder listening on `listen_addr` and relaying to `target_addr`.
pub async fn start_tcp_forward(
    listen_addr: SocketAddr,
    target_addr: String,
    metrics: Arc<ProxyMetrics>,
    connect_timeout: Duration,
    cancel: CancellationToken,
) -> Result<(SocketAddr, JoinHandle<()>)> {
    let listener = TcpListener::bind(listen_addr)
        .await
        .with_context(|| format!("failed to bind TCP forward listener on {listen_addr}"))?;
    let local_addr = listener.local_addr()?;
    info!("TCP forward listening on {local_addr} -> {target_addr}");

    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    debug!("TCP forward {local_addr} -> {target_addr} shutting down");
                    break;
                }
                accept_res = listener.accept() => {
                    match accept_res {
                        Ok((client, peer_addr)) => {
                            let target = target_addr.clone();
                            let metrics = metrics.clone();
                            tokio::spawn(async move {
                                metrics.on_connect();
                                let res = relay_tcp(client, peer_addr, &target, metrics.clone(), connect_timeout).await;
                                metrics.on_disconnect();
                                if let Err(e) = res {
                                    debug!("TCP forward {peer_addr} -> {target} ended: {e:#}");
                                }
                            });
                        }
                        Err(e) => {
                            warn!("TCP forward accept error on {local_addr}: {e}");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }
                }
            }
        }
    });

    Ok((local_addr, handle))
}

async fn relay_tcp(
    mut client: TcpStream,
    peer_addr: SocketAddr,
    target_addr: &str,
    metrics: Arc<ProxyMetrics>,
    connect_timeout: Duration,
) -> Result<()> {
    debug!("TCP forward CONNECT {peer_addr} -> {target_addr}");
    let mut upstream = tokio::time::timeout(connect_timeout, TcpStream::connect(target_addr))
        .await
        .with_context(|| format!("timed out connecting to forward target {target_addr}"))?
        .with_context(|| format!("failed to connect to forward target {target_addr}"))?;

    let _ = client.set_nodelay(true);
    let _ = upstream.set_nodelay(true);

    let (to_upstream, to_client) = tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    metrics.add_bytes(to_upstream, to_client);
    Ok(())
}

struct UdpForwardSession {
    upstream: Arc<UdpSocket>,
    last_active: Arc<Mutex<Instant>>,
}

/// Start a UDP port forwarder listening on `listen_addr` and relaying datagrams to `target_addr`.
pub async fn start_udp_forward(
    listen_addr: SocketAddr,
    target_addr: String,
    metrics: Arc<ProxyMetrics>,
    cancel: CancellationToken,
) -> Result<(SocketAddr, JoinHandle<()>)> {
    let listener = Arc::new(
        UdpSocket::bind(listen_addr)
            .await
            .with_context(|| format!("failed to bind UDP forward listener on {listen_addr}"))?,
    );
    let local_addr = listener.local_addr()?;
    info!("UDP forward listening on {local_addr} -> {target_addr}");

    let handle = tokio::spawn(async move {
        let sessions: Arc<Mutex<HashMap<SocketAddr, UdpForwardSession>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let mut buf = vec![0u8; 65535];

        loop {
            tokio::select! {
                _ = cancel.cancelled() => {
                    debug!("UDP forward {local_addr} -> {target_addr} shutting down");
                    break;
                }
                recv_res = listener.recv_from(&mut buf) => {
                    let (n, client_addr) = match recv_res {
                        Ok(v) => v,
                        Err(e) => {
                            warn!("UDP forward recv error on {local_addr}: {e}");
                            continue;
                        }
                    };

                    let payload = &buf[..n];
                    let upstream_sock = {
                        let mut map = sessions.lock().await;
                        if let Some(session) = map.get(&client_addr) {
                            *session.last_active.lock().await = Instant::now();
                            Some(session.upstream.clone())
                        } else {
                            let resolved = match tokio::net::lookup_host(&target_addr).await {
                                Ok(mut addrs) => addrs.next(),
                                Err(e) => {
                                    warn!("UDP forward DNS resolve failed for {target_addr}: {e}");
                                    None
                                }
                            };
                            let Some(dest_addr) = resolved else {
                                continue;
                            };
                            let bind_ip = if dest_addr.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
                            match UdpSocket::bind(bind_ip).await {
                                Ok(sock) => {
                                    if let Err(e) = sock.connect(dest_addr).await {
                                        warn!("UDP forward connect to {dest_addr} failed: {e}");
                                        continue;
                                    }
                                    let upstream = Arc::new(sock);
                                    let last_active = Arc::new(Mutex::new(Instant::now()));
                                    map.insert(
                                        client_addr,
                                        UdpForwardSession {
                                            upstream: upstream.clone(),
                                            last_active: last_active.clone(),
                                        },
                                    );
                                    metrics.on_connect();

                                    // Spawn return-path task for this client session
                                    let listener_clone = listener.clone();
                                    let upstream_clone = upstream.clone();
                                    let sessions_clone = sessions.clone();
                                    let metrics_clone = metrics.clone();
                                    let cancel_clone = cancel.clone();
                                    tokio::spawn(async move {
                                        let mut resp_buf = vec![0u8; 65535];
                                        loop {
                                            tokio::select! {
                                                _ = cancel_clone.cancelled() => break,
                                                res = tokio::time::timeout(UDP_SESSION_IDLE_TIMEOUT, upstream_clone.recv(&mut resp_buf)) => {
                                                    match res {
                                                        Ok(Ok(rn)) => {
                                                            *last_active.lock().await = Instant::now();
                                                            if let Err(e) = listener_clone.send_to(&resp_buf[..rn], client_addr).await {
                                                                debug!("UDP forward reply to {client_addr} failed: {e}");
                                                                break;
                                                            }
                                                            metrics_clone.add_bytes(0, rn as u64);
                                                        }
                                                        Ok(Err(e)) => {
                                                            debug!("UDP forward upstream recv error: {e}");
                                                            break;
                                                        }
                                                        Err(_) => {
                                                            if last_active.lock().await.elapsed() >= UDP_SESSION_IDLE_TIMEOUT {
                                                                break;
                                                            }
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                        sessions_clone.lock().await.remove(&client_addr);
                                        metrics_clone.on_disconnect();
                                    });

                                    Some(upstream)
                                }
                                Err(e) => {
                                    warn!("UDP forward upstream bind failed: {e}");
                                    None
                                }
                            }
                        }
                    };

                    if let Some(upstream) = upstream_sock {
                        if let Err(e) = upstream.send(payload).await {
                            debug!("UDP forward send to {target_addr} failed: {e}");
                        } else {
                            metrics.add_bytes(n as u64, 0);
                        }
                    }
                }
            }
        }
    });

    Ok((local_addr, handle))
}
