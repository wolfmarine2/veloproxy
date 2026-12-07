use crate::config::{normalize_listen_socket_addr, AppConfig, ForwardProtocol, ForwardRule, PortMode};
use anyhow::Result;

/// Summary of what was imported from goproxy CLI / `.bat` commands.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub socks_updated: bool,
    pub http_updated: bool,
    pub forwards_added: usize,
    pub forwards_updated: usize,
}

/// Parse one or more goproxy command lines (such as a `.bat` script) and apply them to `config`.
///
/// Supported goproxy subcommands:
/// - `socks -p "0.0.0.0:7890" [--udp] [-a "user:pass"]`
/// - `http  -p "0.0.0.0:8080" [-a "user:pass"]`
/// - `tcp   -p ":12443" -P "192.168.253.9:443"`
/// - `udp   -p ":5353"  -P "8.8.8.8:53"`
pub fn import_goproxy_commands(config: &mut AppConfig, script: &str) -> Result<ImportReport> {
    let mut report = ImportReport::default();

    for raw_line in script.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with('@')
            || line.starts_with('#')
            || line.starts_with("::")
            || line.to_ascii_lowercase().starts_with("rem ")
        {
            continue;
        }

        let tokens = tokenize_command(line);
        if tokens.is_empty() {
            continue;
        }

        // Find the goproxy subcommand token (`socks`, `http`, `tcp`, `udp`).
        let Some((sub_idx, subcmd)) = tokens.iter().enumerate().find_map(|(i, t)| {
            let lower = t.to_ascii_lowercase();
            match lower.as_str() {
                "socks" | "http" | "tcp" | "udp" => Some((i, lower)),
                _ => None,
            }
        }) else {
            continue;
        };

        let args = &tokens[sub_idx + 1..];
        let listen = find_flag_value(args, &["-p", "--local"]);
        let parent = find_flag_value(args, &["-P", "--parent"]);
        let auth = find_flag_value(args, &["-a", "--auth"]);
        let has_udp = args.iter().any(|a| a == "--udp" || a == "-u");

        if let Some(auth_val) = auth {
            if let Some((u, p)) = auth_val.split_once(':') {
                config.auth.enabled = true;
                config.auth.username = u.to_string();
                config.auth.password = p.to_string();
            }
        }

        match subcmd.as_str() {
            "socks" => {
                if let Some(p_val) = listen {
                    if let Ok(sa) = normalize_listen_socket_addr(&p_val) {
                        config.port_mode = PortMode::Separate;
                        config.bind_addr = sa.ip().to_string();
                        config.socks5_enabled = true;
                        config.socks5_port = sa.port();
                        if has_udp {
                            config.socks5_udp_enabled = true;
                        }
                        report.socks_updated = true;
                    }
                }
            }
            "http" => {
                if let Some(p_val) = listen {
                    if let Ok(sa) = normalize_listen_socket_addr(&p_val) {
                        config.port_mode = PortMode::Separate;
                        config.bind_addr = sa.ip().to_string();
                        config.http_enabled = true;
                        config.http_port = sa.port();
                        report.http_updated = true;
                    }
                }
            }
            "tcp" | "udp" => {
                if let (Some(l_val), Some(t_val)) = (listen, parent) {
                    let proto = if subcmd == "udp" {
                        ForwardProtocol::Udp
                    } else {
                        ForwardProtocol::Tcp
                    };
                    let l_norm = normalize_listen_socket_addr(&l_val).ok();
                    if let Some(existing) = config.forwards.iter_mut().find(|r| {
                        r.protocol == proto
                            && r.normalized_listen_addr().ok() == l_norm
                            && l_norm.is_some()
                    }) {
                        existing.enabled = true;
                        existing.listen_addr = l_val;
                        existing.target_addr = t_val;
                        report.forwards_updated += 1;
                    } else {
                        config.forwards.push(ForwardRule {
                            enabled: true,
                            name: format!("{} 转发", proto.label()),
                            protocol: proto,
                            listen_addr: l_val,
                            target_addr: t_val,
                        });
                        report.forwards_added += 1;
                    }
                }
            }
            _ => {}
        }
    }

    Ok(report)
}

fn find_flag_value(args: &[String], flags: &[&str]) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        for flag in flags {
            if arg == flag {
                return iter.next().cloned();
            }
            if let Some(rest) = arg.strip_prefix(&format!("{flag}=")) {
                return Some(rest.to_string());
            }
        }
    }
    None
}

fn tokenize_command(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut quote_char = '"';

    for ch in line.chars() {
        if in_quotes {
            if ch == quote_char {
                in_quotes = false;
            } else {
                current.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            in_quotes = true;
            quote_char = ch;
        } else if ch.is_whitespace() {
            if !current.is_empty() {
                tokens.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }

    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_user_goproxy_batch_script() {
        let bat = r#"
@echo off
"C:\Program Files\goproxy\proxy.exe" socks -t tcp -p "0.0.0.0:7890" --udp-port 0 --udp --daemon --forever
"C:\Program Files\goproxy\proxy.exe" tcp -p ":12443" -T tcp -P "192.168.253.9:443" --daemon --forever
"C:\Program Files\goproxy\proxy.exe" tcp -p ":13389" -T tcp -P "172.8.1.3:3389" --daemon --forever
"#;
        let mut cfg = AppConfig::default();
        let report = import_goproxy_commands(&mut cfg, bat).unwrap();

        assert!(report.socks_updated);
        assert_eq!(report.forwards_added, 2);
        assert_eq!(cfg.bind_addr, "0.0.0.0");
        assert!(cfg.socks5_enabled);
        assert_eq!(cfg.socks5_port, 7890);
        assert!(cfg.socks5_udp_enabled);
        assert_eq!(cfg.forwards.len(), 2);
        assert_eq!(cfg.forwards[0].listen_addr, ":12443");
        assert_eq!(cfg.forwards[0].target_addr, "192.168.253.9:443");
        assert_eq!(cfg.forwards[1].listen_addr, ":13389");
        assert_eq!(cfg.forwards[1].target_addr, "172.8.1.3:3389");
        cfg.validate().unwrap();
    }
}
