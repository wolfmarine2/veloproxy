use crate::auth::Authenticator;
use crate::server::ProxyMetrics;
use anyhow::{bail, Context, Result};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::{debug, warn};

const SOCKS5_VERSION: u8 = 0x05;
const AUTH_NONE: u8 = 0x00;
const AUTH_USERPASS: u8 = 0x02;
const AUTH_NO_ACCEPTABLE: u8 = 0xFF;

const USERPASS_VERSION: u8 = 0x01;

const CMD_CONNECT: u8 = 0x01;

const ATYP_IPV4: u8 = 0x01;
const ATYP_DOMAIN: u8 = 0x03;
const ATYP_IPV6: u8 = 0x04;

const REP_SUCCEEDED: u8 = 0x00;
const REP_GENERAL_FAILURE: u8 = 0x01;
const REP_HOST_UNREACHABLE: u8 = 0x04;
const REP_CONNECTION_REFUSED: u8 = 0x05;
const REP_COMMAND_NOT_SUPPORTED: u8 = 0x07;
const REP_ADDR_TYPE_NOT_SUPPORTED: u8 = 0x08;

/// Handle a single SOCKS5 client connection (RFC 1928 & RFC 1929).
pub async fn handle_connection(
    mut client: TcpStream,
    peer_addr: SocketAddr,
    auth: Arc<Authenticator>,
    metrics: Arc<ProxyMetrics>,
    connect_timeout: Duration,
) -> Result<()> {
    // 1. Greeting: [VER, NMETHODS, METHODS...]
    let mut header = [0u8; 2];
    client.read_exact(&mut header).await?;
    if header[0] != SOCKS5_VERSION {
        bail!("unsupported SOCKS version: {}", header[0]);
    }
    let nmethods = header[1] as usize;
    let mut methods = vec![0u8; nmethods];
    client.read_exact(&mut methods).await?;

    if auth.is_enabled() {
        if !methods.contains(&AUTH_USERPASS) {
            let _ = client
                .write_all(&[SOCKS5_VERSION, AUTH_NO_ACCEPTABLE])
                .await;
            metrics.inc_auth_failures();
            bail!("SOCKS5 client {peer_addr} does not support username/password auth");
        }
        client.write_all(&[SOCKS5_VERSION, AUTH_USERPASS]).await?;

        // 2. RFC 1929 Username/Password subnegotiation
        if !handle_userpass_auth(&mut client, &auth).await? {
            metrics.inc_auth_failures();
            warn!("SOCKS5 auth failed from {peer_addr}");
            bail!("SOCKS5 authentication failed");
        }
    } else if methods.contains(&AUTH_NONE) {
        client.write_all(&[SOCKS5_VERSION, AUTH_NONE]).await?;
    } else {
        let _ = client
            .write_all(&[SOCKS5_VERSION, AUTH_NO_ACCEPTABLE])
            .await;
        bail!("SOCKS5 client {peer_addr} does not offer NO AUTH method");
    }

    // 3. Request: [VER, CMD, RSV, ATYP, DST.ADDR, DST.PORT]
    let mut req_head = [0u8; 4];
    client.read_exact(&mut req_head).await?;
    if req_head[0] != SOCKS5_VERSION {
        bail!("invalid SOCKS5 request version: {}", req_head[0]);
    }

    let cmd = req_head[1];
    if cmd != CMD_CONNECT {
        send_reply(&mut client, REP_COMMAND_NOT_SUPPORTED, None).await?;
        bail!("unsupported SOCKS5 command: {cmd}");
    }

    let target = match req_head[3] {
        ATYP_IPV4 => {
            let mut addr = [0u8; 4];
            client.read_exact(&mut addr).await?;
            let port = client.read_u16().await?;
            let ip = Ipv4Addr::from(addr);
            format!("{ip}:{port}")
        }
        ATYP_DOMAIN => {
            let len = client.read_u8().await? as usize;
            let mut domain_bytes = vec![0u8; len];
            client.read_exact(&mut domain_bytes).await?;
            let domain =
                String::from_utf8(domain_bytes).context("invalid UTF-8 domain in SOCKS5")?;
            let port = client.read_u16().await?;
            format!("{domain}:{port}")
        }
        ATYP_IPV6 => {
            let mut addr = [0u8; 16];
            client.read_exact(&mut addr).await?;
            let port = client.read_u16().await?;
            let ip = Ipv6Addr::from(addr);
            format!("[{ip}]:{port}")
        }
        atyp => {
            send_reply(&mut client, REP_ADDR_TYPE_NOT_SUPPORTED, None).await?;
            bail!("unsupported SOCKS5 address type: {atyp}");
        }
    };

    debug!("SOCKS5 CONNECT {peer_addr} -> {target}");

    // 4. Connect to target
    let upstream_result = tokio::time::timeout(connect_timeout, TcpStream::connect(&target)).await;
    let mut upstream = match upstream_result {
        Ok(Ok(stream)) => stream,
        Ok(Err(e)) => {
            let rep = match e.kind() {
                std::io::ErrorKind::ConnectionRefused => REP_CONNECTION_REFUSED,
                std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::NotFound => {
                    REP_HOST_UNREACHABLE
                }
                _ => REP_GENERAL_FAILURE,
            };
            let _ = send_reply(&mut client, rep, None).await;
            return Err(e).with_context(|| format!("failed to connect to {target}"));
        }
        Err(_) => {
            let _ = send_reply(&mut client, REP_HOST_UNREACHABLE, None).await;
            bail!("timed out connecting to {target}");
        }
    };

    let _ = upstream.set_nodelay(true);
    let _ = client.set_nodelay(true);

    let bound_addr = upstream.local_addr().ok();
    send_reply(&mut client, REP_SUCCEEDED, bound_addr).await?;

    // 5. Bidirectional relay
    let (to_upstream, to_client) = tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    metrics.add_bytes(to_upstream, to_client);

    Ok(())
}

async fn handle_userpass_auth(client: &mut TcpStream, auth: &Authenticator) -> Result<bool> {
    let ver = client.read_u8().await?;
    if ver != USERPASS_VERSION {
        let _ = client.write_all(&[USERPASS_VERSION, 0x01]).await;
        bail!("invalid SOCKS5 auth subnegotiation version: {ver}");
    }

    let ulen = client.read_u8().await? as usize;
    let mut ubuf = vec![0u8; ulen];
    client.read_exact(&mut ubuf).await?;

    let plen = client.read_u8().await? as usize;
    let mut pbuf = vec![0u8; plen];
    client.read_exact(&mut pbuf).await?;

    let username = String::from_utf8_lossy(&ubuf);
    let password = String::from_utf8_lossy(&pbuf);

    if auth.verify(&username, &password) {
        client.write_all(&[USERPASS_VERSION, 0x00]).await?;
        Ok(true)
    } else {
        client.write_all(&[USERPASS_VERSION, 0x01]).await?;
        Ok(false)
    }
}

async fn send_reply(
    client: &mut TcpStream,
    rep: u8,
    bound_addr: Option<SocketAddr>,
) -> Result<()> {
    let mut buf = Vec::with_capacity(22);
    buf.push(SOCKS5_VERSION);
    buf.push(rep);
    buf.push(0x00); // RSV

    match bound_addr {
        Some(SocketAddr::V4(v4)) => {
            buf.push(ATYP_IPV4);
            buf.extend_from_slice(&v4.ip().octets());
            buf.extend_from_slice(&v4.port().to_be_bytes());
        }
        Some(SocketAddr::V6(v6)) => {
            buf.push(ATYP_IPV6);
            buf.extend_from_slice(&v6.ip().octets());
            buf.extend_from_slice(&v6.port().to_be_bytes());
        }
        None => {
            buf.push(ATYP_IPV4);
            buf.extend_from_slice(&[0, 0, 0, 0]);
            buf.extend_from_slice(&0u16.to_be_bytes());
        }
    }

    client.write_all(&buf).await?;
    Ok(())
}
