use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::net::{Ipv4Addr, SocketAddr};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use veloproxy_core::{
    AppConfig, AuthConfig, ForwardProtocol, ForwardRule, PortMode, ProxyServer,
};

async fn spawn_echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                loop {
                    match sock.read(&mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if sock.write_all(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
    });
    addr
}

async fn spawn_udp_echo_server() -> SocketAddr {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = sock.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while let Ok((n, peer)) = sock.recv_from(&mut buf).await {
            let _ = sock.send_to(&buf[..n], peer).await;
        }
    });
    addr
}

async fn spawn_http_backend() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\nhello world";
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    addr
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn socks5_handshake(
    stream: &mut TcpStream,
    creds: Option<(&str, &str)>,
) -> std::io::Result<()> {
    if let Some((user, pass)) = creds {
        stream.write_all(&[0x05, 0x01, 0x02]).await?;
        let mut resp = [0u8; 2];
        stream.read_exact(&mut resp).await?;
        assert_eq!(resp, [0x05, 0x02]);

        let mut auth_req = vec![0x01, user.len() as u8];
        auth_req.extend_from_slice(user.as_bytes());
        auth_req.push(pass.len() as u8);
        auth_req.extend_from_slice(pass.as_bytes());
        stream.write_all(&auth_req).await?;

        let mut auth_resp = [0u8; 2];
        stream.read_exact(&mut auth_resp).await?;
        if auth_resp[1] != 0x00 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "socks5 auth rejected",
            ));
        }
    } else {
        stream.write_all(&[0x05, 0x01, 0x00]).await?;
        let mut resp = [0u8; 2];
        stream.read_exact(&mut resp).await?;
        if resp[1] != 0x00 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "no acceptable auth method",
            ));
        }
    }
    Ok(())
}

async fn socks5_connect_and_echo(
    proxy_port: u16,
    target: SocketAddr,
    creds: Option<(&str, &str)>,
) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", proxy_port)).await?;
    socks5_handshake(&mut stream, creds).await?;

    let SocketAddr::V4(v4) = target else {
        unreachable!()
    };
    let mut req = vec![0x05, 0x01, 0x00, 0x01];
    req.extend_from_slice(&v4.ip().octets());
    req.extend_from_slice(&v4.port().to_be_bytes());
    stream.write_all(&req).await?;

    let mut rep = [0u8; 10];
    stream.read_exact(&mut rep).await?;
    assert_eq!(rep[1], 0x00);

    stream.write_all(b"ping-veloproxy").await?;
    let mut echo = [0u8; 14];
    stream.read_exact(&mut echo).await?;
    Ok(String::from_utf8_lossy(&echo).to_string())
}

#[tokio::test]
async fn test_separate_mode_socks5_and_http_with_auth() {
    let echo_addr = spawn_echo_server().await;
    let http_backend = spawn_http_backend().await;

    let socks5_port = free_port();
    let http_port = free_port();

    let cfg = AppConfig {
        bind_addr: "127.0.0.1".into(),
        port_mode: PortMode::Separate,
        socks5_enabled: true,
        socks5_port,
        socks5_udp_enabled: true,
        http_enabled: true,
        http_port,
        auth: AuthConfig {
            enabled: true,
            username: "velo".into(),
            password: "secret123".into(),
        },
        ..AppConfig::default()
    };

    let server = ProxyServer::start(cfg).await.unwrap();

    // 1. SOCKS5 with wrong credentials fails
    assert!(socks5_connect_and_echo(socks5_port, echo_addr, Some(("velo", "wrong")))
        .await
        .is_err());

    // 2. SOCKS5 without auth fails
    assert!(socks5_connect_and_echo(socks5_port, echo_addr, None)
        .await
        .is_err());

    // 3. SOCKS5 with valid credentials succeeds
    let echoed = socks5_connect_and_echo(socks5_port, echo_addr, Some(("velo", "secret123")))
        .await
        .unwrap();
    assert_eq!(echoed, "ping-veloproxy");

    // 4. HTTP GET without auth returns 407
    let mut client = TcpStream::connect(("127.0.0.1", http_port)).await.unwrap();
    let req = format!("GET http://{http_backend}/test HTTP/1.1\r\nHost: {http_backend}\r\n\r\n");
    client.write_all(req.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    client.read_to_end(&mut resp).await.unwrap();
    let resp_str = String::from_utf8_lossy(&resp);
    assert!(resp_str.starts_with("HTTP/1.1 407"));

    // 5. HTTP GET with valid Basic auth returns 200 + body
    let token = STANDARD.encode("velo:secret123");
    let mut client = TcpStream::connect(("127.0.0.1", http_port)).await.unwrap();
    let req = format!(
        "GET http://{http_backend}/test HTTP/1.1\r\nHost: {http_backend}\r\nProxy-Authorization: Basic {token}\r\n\r\n"
    );
    client.write_all(req.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    client.read_to_end(&mut resp).await.unwrap();
    let resp_str = String::from_utf8_lossy(&resp);
    assert!(resp_str.contains("200 OK"));
    assert!(resp_str.ends_with("hello world"));

    // 6. HTTP CONNECT tunnel with valid Basic auth echoes data
    let mut client = TcpStream::connect(("127.0.0.1", http_port)).await.unwrap();
    let req = format!(
        "CONNECT {echo_addr} HTTP/1.1\r\nHost: {echo_addr}\r\nProxy-Authorization: Basic {token}\r\n\r\n"
    );
    client.write_all(req.as_bytes()).await.unwrap();
    let mut head_buf = [0u8; 39];
    client.read_exact(&mut head_buf).await.unwrap();
    assert!(String::from_utf8_lossy(&head_buf).starts_with("HTTP/1.1 200"));
    client.write_all(b"tunnel-ok").await.unwrap();
    let mut echo = [0u8; 9];
    client.read_exact(&mut echo).await.unwrap();
    assert_eq!(&echo, b"tunnel-ok");

    server.shutdown().await;
}

#[tokio::test]
async fn test_mixed_mode_auto_detects_socks5_and_http() {
    let echo_addr = spawn_echo_server().await;
    let http_backend = spawn_http_backend().await;
    let mixed_port = free_port();

    let cfg = AppConfig {
        bind_addr: "127.0.0.1".into(),
        port_mode: PortMode::Mixed,
        mixed_port,
        auth: AuthConfig {
            enabled: false,
            ..AuthConfig::default()
        },
        ..AppConfig::default()
    };

    let server = ProxyServer::start(cfg).await.unwrap();

    // SOCKS5 on mixed port
    let echoed = socks5_connect_and_echo(mixed_port, echo_addr, None)
        .await
        .unwrap();
    assert_eq!(echoed, "ping-veloproxy");

    // HTTP on the exact same mixed port
    let mut client = TcpStream::connect(("127.0.0.1", mixed_port)).await.unwrap();
    let req = format!("GET http://{http_backend}/mixed HTTP/1.1\r\nHost: {http_backend}\r\n\r\n");
    client.write_all(req.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    client.read_to_end(&mut resp).await.unwrap();
    let resp_str = String::from_utf8_lossy(&resp);
    assert!(resp_str.contains("200 OK"));
    assert!(resp_str.ends_with("hello world"));

    server.shutdown().await;
}

#[tokio::test]
async fn test_socks5_udp_associate_with_auth() {
    let udp_echo = spawn_udp_echo_server().await;
    let socks5_port = free_port();

    let cfg = AppConfig {
        bind_addr: "127.0.0.1".into(),
        port_mode: PortMode::Separate,
        socks5_enabled: true,
        socks5_port,
        socks5_udp_enabled: true,
        http_enabled: false,
        auth: AuthConfig {
            enabled: true,
            username: "u1".into(),
            password: "p1".into(),
        },
        ..AppConfig::default()
    };

    let server = ProxyServer::start(cfg).await.unwrap();

    // Open SOCKS5 TCP control connection and request UDP ASSOCIATE (0x03)
    let mut ctrl = TcpStream::connect(("127.0.0.1", socks5_port))
        .await
        .unwrap();
    socks5_handshake(&mut ctrl, Some(("u1", "p1")))
        .await
        .unwrap();

    // CMD=0x03 (UDP ASSOCIATE), ATYP=0x01, 0.0.0.0:0
    ctrl.write_all(&[0x05, 0x03, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
        .await
        .unwrap();

    let mut rep = [0u8; 10];
    ctrl.read_exact(&mut rep).await.unwrap();
    assert_eq!(rep[0], 0x05);
    assert_eq!(rep[1], 0x00); // SUCCEEDED
    assert_eq!(rep[3], 0x01); // IPv4

    let relay_ip = Ipv4Addr::new(rep[4], rep[5], rep[6], rep[7]);
    let relay_port = u16::from_be_bytes([rep[8], rep[9]]);
    let relay_addr = SocketAddr::from((relay_ip, relay_port));

    // Send a SOCKS5 UDP encapsulated packet through the relay to `udp_echo`
    let client_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let SocketAddr::V4(target_v4) = udp_echo else {
        unreachable!()
    };
    let mut pkt = vec![0x00, 0x00, 0x00, 0x01];
    pkt.extend_from_slice(&target_v4.ip().octets());
    pkt.extend_from_slice(&target_v4.port().to_be_bytes());
    pkt.extend_from_slice(b"hello-socks5-udp");

    client_udp.send_to(&pkt, relay_addr).await.unwrap();

    let mut recv_buf = [0u8; 256];
    let (n, _) = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        client_udp.recv_from(&mut recv_buf),
    )
    .await
    .unwrap()
    .unwrap();

    assert_eq!(&recv_buf[..4], &[0x00, 0x00, 0x00, 0x01]);
    assert_eq!(&recv_buf[4..8], &target_v4.ip().octets());
    assert_eq!(&recv_buf[8..10], &target_v4.port().to_be_bytes());
    assert_eq!(&recv_buf[10..n], b"hello-socks5-udp");

    drop(ctrl);
    server.shutdown().await;
}

#[tokio::test]
async fn test_tcp_and_udp_port_forwarding() {
    let tcp_echo = spawn_echo_server().await;
    let udp_echo = spawn_udp_echo_server().await;
    let tcp_fwd_port = free_port();
    let udp_fwd_port = free_udp_port();

    let cfg = AppConfig {
        bind_addr: "127.0.0.1".into(),
        port_mode: PortMode::Separate,
        socks5_enabled: false,
        http_enabled: false,
        forwards: vec![
            ForwardRule {
                enabled: true,
                name: "TCP test".into(),
                protocol: ForwardProtocol::Tcp,
                listen_addr: format!(":{tcp_fwd_port}"),
                target_addr: tcp_echo.to_string(),
            },
            ForwardRule {
                enabled: true,
                name: "UDP test".into(),
                protocol: ForwardProtocol::Udp,
                listen_addr: format!("127.0.0.1:{udp_fwd_port}"),
                target_addr: udp_echo.to_string(),
            },
        ],
        ..AppConfig::default()
    };

    let server = ProxyServer::start(cfg).await.unwrap();

    // Verify TCP forwarding
    let mut tcp_client = TcpStream::connect(("127.0.0.1", tcp_fwd_port))
        .await
        .unwrap();
    tcp_client.write_all(b"tcp-forward-works").await.unwrap();
    let mut buf = [0u8; 17];
    tcp_client.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"tcp-forward-works");

    // Verify UDP forwarding
    let udp_client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    udp_client
        .send_to(b"udp-forward-works", ("127.0.0.1", udp_fwd_port))
        .await
        .unwrap();
    let mut ubuf = [0u8; 64];
    let (n, _) = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        udp_client.recv_from(&mut ubuf),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(&ubuf[..n], b"udp-forward-works");

    server.shutdown().await;
}
