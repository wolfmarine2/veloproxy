use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use veloproxy_core::{AppConfig, AuthConfig, PortMode, ProxyServer};

async fn spawn_echo_server() -> std::net::SocketAddr {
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

async fn spawn_http_backend() -> std::net::SocketAddr {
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

async fn socks5_connect_and_echo(
    proxy_port: u16,
    target: std::net::SocketAddr,
    creds: Option<(&str, &str)>,
) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", proxy_port)).await?;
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

    let std::net::SocketAddr::V4(v4) = target else {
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
