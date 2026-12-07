use crate::auth::Authenticator;
use crate::server::ProxyMetrics;
use anyhow::{bail, Context, Result};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tracing::{debug, warn};

const SOCKS5_VERSION: u8 = 0x05;
const AUTH_NONE: u8 = 0x00;
const AUTH_USERPASS: u8 = 0x02;
const AUTH_NO_ACCEPTABLE: u8 = 0xFF;

const USERPASS_VERSION: u8 = 0x01;

const CMD_CONNECT: u8 = 0x01;
const CMD_UDP_ASSOCIATE: u8 = 0x03;

const ATYP_IPV4: u8 = 0x01;
const ATYP_DOMAIN: u8 = 0x03;
const ATYP_IPV6: u8 = 0x04;

const REP_SUCCEEDED: u8 = 0x00;
const REP_GENERAL_FAILURE: u8 = 0x01;
const REP_HOST_UNREACHABLE: u8 = 0x04;
const REP_CONNECTION_REFUSED: u8 = 0x05;
const REP_COMMAND_NOT_SUPPORTED: u8 = 0x07;
const REP_ADDR_TYPE_NOT_SUPPORTED: u8 = 0x08;

/// Handle a single SOCKS5 client connection (RFC 1928 & RFC 1929),
/// supporting both TCP `CONNECT` and UDP `UDP ASSOCIATE`.
pub async fn handle_connection(
    mut client: TcpStream,
    peer_addr: SocketAddr,
    auth: Arc<Authenticator>,
    metrics: Arc<ProxyMetrics>,
    connect_timeout: Duration,
    udp_enabled: bool,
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
    let target = match req_head[3] {
        ATYP_IPV4 => {
            let mut addr = [0u8; 4];
            client.read_exact(&mut addr).await?;
            let port = client.read_u16().await?;
            TargetAddress::Socket(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(addr)), port))
        }
        ATYP_DOMAIN => {
            let len = client.read_u8().await? as usize;
            let mut domain_bytes = vec![0u8; len];
            client.read_exact(&mut domain_bytes).await?;
            let domain =
                String::from_utf8(domain_bytes).context("invalid UTF-8 domain in SOCKS5")?;
            let port = client.read_u16().await?;
            TargetAddress::Domain(domain, port)
        }
        ATYP_IPV6 => {
            let mut addr = [0u8; 16];
            client.read_exact(&mut addr).await?;
            let port = client.read_u16().await?;
            TargetAddress::Socket(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(addr)), port))
        }
        atyp => {
            send_reply(&mut client, REP_ADDR_TYPE_NOT_SUPPORTED, None).await?;
            bail!("unsupported SOCKS5 address type: {atyp}");
        }
    };

    match cmd {
        CMD_CONNECT => {
            handle_tcp_connect(client, peer_addr, target, metrics, connect_timeout).await
        }
        CMD_UDP_ASSOCIATE => {
            if !udp_enabled {
                send_reply(&mut client, REP_COMMAND_NOT_SUPPORTED, None).await?;
                bail!("SOCKS5 UDP ASSOCIATE is disabled in configuration");
            }
            handle_udp_associate(client, peer_addr, target, metrics).await
        }
        _ => {
            send_reply(&mut client, REP_COMMAND_NOT_SUPPORTED, None).await?;
            bail!("unsupported SOCKS5 command: {cmd}");
        }
    }
}

enum TargetAddress {
    Socket(SocketAddr),
    Domain(String, u16),
}

impl TargetAddress {
    fn to_connect_string(&self) -> String {
        match self {
            Self::Socket(addr) => addr.to_string(),
            Self::Domain(host, port) => format!("{host}:{port}"),
        }
    }
}

async fn handle_tcp_connect(
    mut client: TcpStream,
    peer_addr: SocketAddr,
    target: TargetAddress,
    metrics: Arc<ProxyMetrics>,
    connect_timeout: Duration,
) -> Result<()> {
    let target_str = target.to_connect_string();
    debug!("SOCKS5 CONNECT {peer_addr} -> {target_str}");

    let upstream_result =
        tokio::time::timeout(connect_timeout, TcpStream::connect(&target_str)).await;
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
            return Err(e).with_context(|| format!("failed to connect to {target_str}"));
        }
        Err(_) => {
            let _ = send_reply(&mut client, REP_HOST_UNREACHABLE, None).await;
            bail!("timed out connecting to {target_str}");
        }
    };

    let _ = upstream.set_nodelay(true);
    let _ = client.set_nodelay(true);

    let bound_addr = upstream.local_addr().ok();
    send_reply(&mut client, REP_SUCCEEDED, bound_addr).await?;

    let (to_upstream, to_client) = tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    metrics.add_bytes(to_upstream, to_client);

    Ok(())
}

/// RFC 1928 Section 7: SOCKS5 UDP ASSOCIATE relay.
async fn handle_udp_associate(
    mut client: TcpStream,
    peer_addr: SocketAddr,
    expected_client: TargetAddress,
    metrics: Arc<ProxyMetrics>,
) -> Result<()> {
    let local_ip = client
        .local_addr()
        .map(|a| a.ip())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));

    // Ephemeral UDP socket facing the SOCKS5 client (equivalent to --udp-port 0).
    let client_bind_addr: SocketAddr = match local_ip {
        IpAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        IpAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let client_udp = UdpSocket::bind(client_bind_addr)
        .await
        .context("failed to bind SOCKS5 UDP relay socket")?;
    let relay_port = client_udp.local_addr()?.port();
    let advertised_addr = SocketAddr::new(local_ip, relay_port);

    // Separate upstream sockets so client packets and upstream replies never collide.
    let upstream_v4 = UdpSocket::bind("0.0.0.0:0")
        .await
        .context("failed to bind SOCKS5 IPv4 upstream UDP socket")?;
    let upstream_v6 = UdpSocket::bind("[::]:0").await.ok();

    debug!("SOCKS5 UDP ASSOCIATE {peer_addr} -> advertised relay {advertised_addr}");
    send_reply(&mut client, REP_SUCCEEDED, Some(advertised_addr)).await?;

    let mut client_udp_addr: Option<SocketAddr> = match expected_client {
        TargetAddress::Socket(sa) if !sa.ip().is_unspecified() && sa.port() != 0 => Some(sa),
        _ => None,
    };

    let mut client_buf = vec![0u8; 65535];
    let mut up_v4_buf = vec![0u8; 65535];
    let mut up_v6_buf = vec![0u8; 65535];
    let mut tcp_watch_buf = [0u8; 64];

    loop {
        tokio::select! {
            // Per RFC 1928, UDP association ends when the controlling TCP connection closes.
            tcp_res = client.read(&mut tcp_watch_buf) => {
                match tcp_res {
                    Ok(0) | Err(_) => {
                        debug!("SOCKS5 UDP ASSOCIATE closed for {peer_addr}");
                        break;
                    }
                    Ok(_) => {}
                }
            }
            // Datagram from SOCKS5 client -> unwrap RFC 1928 header and send upstream
            recv_res = client_udp.recv_from(&mut client_buf) => {
                let (n, from) = recv_res?;
                if from.ip() != peer_addr.ip() {
                    debug!("ignoring SOCKS5 UDP packet from unexpected IP {from} (expected {})", peer_addr.ip());
                    continue;
                }
                client_udp_addr = Some(from);

                let Ok((dst_target, payload)) = parse_udp_request(&client_buf[..n]) else {
                    continue;
                };

                let dest_sock = match resolve_target(&dst_target).await {
                    Ok(addr) => addr,
                    Err(e) => {
                        debug!("SOCKS5 UDP resolve failed: {e:#}");
                        continue;
                    }
                };

                let sent = match dest_sock {
                    SocketAddr::V4(_) => upstream_v4.send_to(payload, dest_sock).await,
                    SocketAddr::V6(_) => {
                        if let Some(ref v6) = upstream_v6 {
                            v6.send_to(payload, dest_sock).await
                        } else {
                            continue;
                        }
                    }
                };

                if let Ok(bytes) = sent {
                    metrics.add_bytes(bytes as u64, 0);
                }
            }
            // Datagram returning from IPv4 upstream -> wrap in RFC 1928 header and send to client
            up_res = upstream_v4.recv_from(&mut up_v4_buf) => {
                let (n, src_addr) = up_res?;
                if let Some(target_client) = client_udp_addr {
                    let packet = encode_udp_response(src_addr, &up_v4_buf[..n]);
                    if client_udp.send_to(&packet, target_client).await.is_ok() {
                        metrics.add_bytes(0, n as u64);
                    }
                }
            }
            // Datagram returning from IPv6 upstream (if IPv6 socket available)
            up_v6_res = async {
                match upstream_v6.as_ref() {
                    Some(v6) => v6.recv_from(&mut up_v6_buf).await,
                    None => std::future::pending().await,
                }
            } => {
                let (n, src_addr) = up_v6_res?;
                if let Some(target_client) = client_udp_addr {
                    let packet = encode_udp_response(src_addr, &up_v6_buf[..n]);
                    if client_udp.send_to(&packet, target_client).await.is_ok() {
                        metrics.add_bytes(0, n as u64);
                    }
                }
            }
        }
    }

    Ok(())
}

fn parse_udp_request(pkt: &[u8]) -> Result<(TargetAddress, &[u8])> {
    if pkt.len() < 4 {
        bail!("SOCKS5 UDP packet too short");
    }
    let frag = pkt[2];
    if frag != 0 {
        bail!("SOCKS5 UDP fragmentation is not supported (FRAG={frag})");
    }

    match pkt[3] {
        ATYP_IPV4 => {
            if pkt.len() < 10 {
                bail!("truncated IPv4 SOCKS5 UDP packet");
            }
            let ip = Ipv4Addr::new(pkt[4], pkt[5], pkt[6], pkt[7]);
            let port = u16::from_be_bytes([pkt[8], pkt[9]]);
            Ok((
                TargetAddress::Socket(SocketAddr::new(IpAddr::V4(ip), port)),
                &pkt[10..],
            ))
        }
        ATYP_DOMAIN => {
            if pkt.len() < 5 {
                bail!("truncated domain SOCKS5 UDP packet");
            }
            let len = pkt[4] as usize;
            if pkt.len() < 5 + len + 2 {
                bail!("truncated domain payload in SOCKS5 UDP packet");
            }
            let domain = std::str::from_utf8(&pkt[5..5 + len])
                .context("invalid UTF-8 domain in SOCKS5 UDP packet")?
                .to_string();
            let port = u16::from_be_bytes([pkt[5 + len], pkt[6 + len]]);
            Ok((TargetAddress::Domain(domain, port), &pkt[7 + len..]))
        }
        ATYP_IPV6 => {
            if pkt.len() < 22 {
                bail!("truncated IPv6 SOCKS5 UDP packet");
            }
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&pkt[4..20]);
            let ip = Ipv6Addr::from(octets);
            let port = u16::from_be_bytes([pkt[20], pkt[21]]);
            Ok((
                TargetAddress::Socket(SocketAddr::new(IpAddr::V6(ip), port)),
                &pkt[22..],
            ))
        }
        atyp => bail!("unsupported ATYP in SOCKS5 UDP packet: {atyp}"),
    }
}

fn encode_udp_response(src: SocketAddr, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(22 + payload.len());
    out.extend_from_slice(&[0x00, 0x00, 0x00]); // RSV(2), FRAG(0)
    match src {
        SocketAddr::V4(v4) => {
            out.push(ATYP_IPV4);
            out.extend_from_slice(&v4.ip().octets());
            out.extend_from_slice(&v4.port().to_be_bytes());
        }
        SocketAddr::V6(v6) => {
            out.push(ATYP_IPV6);
            out.extend_from_slice(&v6.ip().octets());
            out.extend_from_slice(&v6.port().to_be_bytes());
        }
    }
    out.extend_from_slice(payload);
    out
}

async fn resolve_target(target: &TargetAddress) -> Result<SocketAddr> {
    match target {
        TargetAddress::Socket(sa) => Ok(*sa),
        TargetAddress::Domain(host, port) => {
            let mut addrs = tokio::net::lookup_host((host.as_str(), *port)).await?;
            addrs
                .next()
                .with_context(|| format!("DNS lookup returned no addresses for {host}:{port}"))
        }
    }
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
