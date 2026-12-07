use crate::config::AuthConfig;
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use subtle::ConstantTimeEq;

/// Constant-time credential verifier shared by SOCKS5 and HTTP proxies.
#[derive(Debug, Clone)]
pub struct Authenticator {
    config: AuthConfig,
}

impl Authenticator {
    pub fn new(config: AuthConfig) -> Self {
        Self { config }
    }

    pub fn is_enabled(&self) -> bool {
        self.config.enabled
    }

    /// Verify username and password using constant-time byte comparison.
    pub fn verify(&self, username: &str, password: &str) -> bool {
        if !self.config.enabled {
            return true;
        }
        let user_ok = constant_time_str_eq(username, &self.config.username);
        let pass_ok = constant_time_str_eq(password, &self.config.password);
        user_ok && pass_ok
    }

    /// Verify an HTTP `Proxy-Authorization` header value (`Basic <base64>`).
    pub fn verify_basic_header(&self, header_value: &str) -> bool {
        if !self.config.enabled {
            return true;
        }
        let trimmed = header_value.trim();
        let Some((scheme, encoded)) = trimmed.split_once(' ') else {
            return false;
        };
        if !scheme.eq_ignore_ascii_case("basic") {
            return false;
        }
        let Ok(decoded) = STANDARD.decode(encoded.trim()) else {
            return false;
        };
        let Ok(cred) = std::str::from_utf8(&decoded) else {
            return false;
        };
        let Some((user, pass)) = cred.split_once(':') else {
            return false;
        };
        self.verify(user, pass)
    }
}

fn constant_time_str_eq(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    if a_bytes.len() != b_bytes.len() {
        return false;
    }
    bool::from(a_bytes.ct_eq(b_bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_auth_allows_all() {
        let auth = Authenticator::new(AuthConfig {
            enabled: false,
            username: "admin".into(),
            password: "secret".into(),
        });
        assert!(auth.verify("wrong", "pass"));
        assert!(auth.verify_basic_header("invalid"));
    }

    #[test]
    fn enabled_auth_checks_credentials() {
        let auth = Authenticator::new(AuthConfig {
            enabled: true,
            username: "alice".into(),
            password: "p@ss:word".into(),
        });
        assert!(auth.verify("alice", "p@ss:word"));
        assert!(!auth.verify("alice", "wrong"));
        assert!(!auth.verify("bob", "p@ss:word"));

        let token = STANDARD.encode("alice:p@ss:word");
        assert!(auth.verify_basic_header(&format!("Basic {token}")));
        assert!(auth.verify_basic_header(&format!("basic {token}")));
        assert!(!auth.verify_basic_header("Bearer foo"));
        assert!(!auth.verify_basic_header("Basic d3Jvbmc6cGFzcw=="));
    }
}
