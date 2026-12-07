use crate::auth::Authenticator;
use crate::server::ProxyMetrics;
use anyhow::{bail, Context, Result};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::{debug, warn};

const MAX_HEADER_BYTES: usize = 64 * 1024;

/// Handle a single HTTP/HTTPS proxy connection (RFC 9110 + CONNECT tunnel).
pub async fn handle_connection(
    mut client: TcpStream,
    peer_addr: SocketAddr,
    auth: Arc<Authenticator>,
    metrics: Arc<ProxyMetrics>,
    connect_timeout: Duration,
) -> Result<()> {
    let (raw_head, leftover) = read_http_head(&mut client).await?;
    let head_str = std::str::from_utf8(&raw_head).context("HTTP request headers are not UTF-8")?;

    let mut lines = head_str.split("\r\n");
    let request_line = lines.next().context("empty HTTP request")?;
    let mut req_parts = request_line.split_whitespace();
    let method = req_parts.next().context("missing HTTP method")?;
    let target_uri = req_parts.next().context("missing HTTP request target")?;
    let version = req_parts.next().unwrap_or("HTTP/1.1");

    let mut headers: Vec<(&str, &str)> = Vec::new();
    let mut proxy_auth_header: Option<&str> = None;
    let mut host_header: Option<&str> = None;

    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            let name = name.trim();
            let value = value.trim();
            if name.eq_ignore_ascii_case("proxy-authorization") {
                proxy_auth_header = Some(value);
            } else if name.eq_ignore_ascii_case("host") {
                host_header = Some(value);
            }
            headers.push((name, value));
        }
    }

    if auth.is_enabled() {
        let ok = proxy_auth_header
            .map(|h| auth.verify_basic_header(h))
            .unwrap_or(false);
        if !ok {
            metrics.inc_auth_failures();
            warn!("HTTP proxy auth failed from {peer_addr}");
            let resp = "HTTP/1.1 407 Proxy Authentication Required\r\n\
                        Proxy-Authenticate: Basic realm=\"VeloProxy\"\r\n\
                        Content-Length: 0\r\n\
                        Connection: close\r\n\r\n";
            let _ = client.write_all(resp.as_bytes()).await;
            bail!("HTTP proxy authentication failed");
        }
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        handle_connect(
            client,
            peer_addr,
            target_uri,
            &leftover,
            metrics,
            connect_timeout,
        )
        .await
    } else {
        handle_plain_http(
            client,
            peer_addr,
            method,
            target_uri,
            version,
            &headers,
            host_header,
            &leftover,
            metrics,
            connect_timeout,
        )
        .await
    }
}

async fn handle_connect(
    mut client: TcpStream,
    peer_addr: SocketAddr,
    authority: &str,
    leftover: &[u8],
    metrics: Arc<ProxyMetrics>,
    connect_timeout: Duration,
) -> Result<()> {
    let target = normalize_authority(authority, 443);
    debug!("HTTP CONNECT {peer_addr} -> {target}");

    let mut upstream = match tokio::time::timeout(connect_timeout, TcpStream::connect(&target)).await
    {
        Ok(Ok(stream)) => stream,
        Ok(Err(e)) => {
            let _ = client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            return Err(e).with_context(|| format!("failed to connect to {target}"));
        }
        Err(_) => {
            let _ = client
                .write_all(b"HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            bail!("timed out connecting to {target}");
        }
    };

    let _ = upstream.set_nodelay(true);
    let _ = client.set_nodelay(true);

    client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await?;

    let mut initial_sent = 0u64;
    if !leftover.is_empty() {
        upstream.write_all(leftover).await?;
        initial_sent = leftover.len() as u64;
    }

    let (to_upstream, to_client) = tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    metrics.add_bytes(initial_sent + to_upstream, to_client);

    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_plain_http(
    mut client: TcpStream,
    peer_addr: SocketAddr,
    method: &str,
    target_uri: &str,
    version: &str,
    headers: &[(&str, &str)],
    host_header: Option<&str>,
    leftover: &[u8],
    metrics: Arc<ProxyMetrics>,
    connect_timeout: Duration,
) -> Result<()> {
    let (host_port, origin_path, derived_host) = parse_http_target(target_uri, host_header)?;
    debug!("HTTP {method} {peer_addr} -> {host_port}{origin_path}");

    let mut upstream =
        match tokio::time::timeout(connect_timeout, TcpStream::connect(&host_port)).await {
            Ok(Ok(stream)) => stream,
            Ok(Err(e)) => {
                let _ = client
                    .write_all(
                        b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                return Err(e).with_context(|| format!("failed to connect to {host_port}"));
            }
            Err(_) => {
                let _ = client
                    .write_all(
                        b"HTTP/1.1 504 Gateway Timeout\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                bail!("timed out connecting to {host_port}");
            }
        };

    let _ = upstream.set_nodelay(true);
    let _ = client.set_nodelay(true);

    // Rebuild HTTP request with origin-form path and stripped proxy headers.
    let mut forwarded = String::with_capacity(512);
    forwarded.push_str(method);
    forwarded.push(' ');
    forwarded.push_str(&origin_path);
    forwarded.push(' ');
    forwarded.push_str(version);
    forwarded.push_str("\r\n");

    let mut has_host = false;
    for &(name, value) in headers {
        if name.eq_ignore_ascii_case("proxy-authorization")
            || name.eq_ignore_ascii_case("proxy-connection")
            || name.eq_ignore_ascii_case("connection")
            || name.eq_ignore_ascii_case("keep-alive")
        {
            continue;
        }
        if name.eq_ignore_ascii_case("host") {
            has_host = true;
        }
        forwarded.push_str(name);
        forwarded.push_str(": ");
        forwarded.push_str(value);
        forwarded.push_str("\r\n");
    }

    if !has_host {
        forwarded.push_str("Host: ");
        forwarded.push_str(&derived_host);
        forwarded.push_str("\r\n");
    }
    forwarded.push_str("Connection: close\r\n\r\n");

    upstream.write_all(forwarded.as_bytes()).await?;
    let mut initial_sent = forwarded.len() as u64;
    if !leftover.is_empty() {
        upstream.write_all(leftover).await?;
        initial_sent += leftover.len() as u64;
    }

    let (to_upstream, to_client) = tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    metrics.add_bytes(initial_sent + to_upstream, to_client);

    Ok(())
}

async fn read_http_head(stream: &mut TcpStream) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 2048];

    loop {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            bail!("client closed connection before sending complete HTTP headers");
        }
        buf.extend_from_slice(&chunk[..n]);

        if let Some(pos) = find_header_end(&buf) {
            let head = buf[..pos].to_vec();
            let leftover = buf[pos + 4..].to_vec();
            return Ok((head, leftover));
        }

        if buf.len() > MAX_HEADER_BYTES {
            bail!("HTTP header exceeds maximum allowed size ({MAX_HEADER_BYTES} bytes)");
        }
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn normalize_authority(authority: &str, default_port: u16) -> String {
    if authority.starts_with('[') {
        if authority.contains("]:") {
            authority.to_string()
        } else {
            format!("{authority}:{default_port}")
        }
    } else if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:{default_port}")
    }
}

fn parse_http_target(
    target_uri: &str,
    host_header: Option<&str>,
) -> Result<(String, String, String)> {
    if let Some(rest) = target_uri
        .strip_prefix("http://")
        .or_else(|| target_uri.strip_prefix("HTTP://"))
    {
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        let host_port = normalize_authority(authority, 80);
        Ok((host_port, path.to_string(), authority.to_string()))
    } else if let Some(host) = host_header {
        let host_port = normalize_authority(host, 80);
        let path = if target_uri.is_empty() {
            "/".to_string()
        } else {
            target_uri.to_string()
        };
        Ok((host_port, path, host.to_string()))
    } else {
        bail!("cannot determine upstream host from URI '{target_uri}' without Host header");
    }
}
