//! Logins: passwords, client address policy and account details.

use crate::{
    access::AccessMap,
    config::{self, Config},
    throttle::Throttle,
};
use anyhow::{Result, anyhow};
use argon2::{Argon2, PasswordHasher, PasswordVerifier, password_hash::phc::PasswordHash};
use async_trait::async_trait;
use ipnet::IpNet;
use std::{collections::HashMap, fmt, net::IpAddr, sync::Arc};
use tokio::sync::Semaphore;
use tracing::warn;
use unftp_core::auth::{
    AuthenticationError, Authenticator, ChannelEncryptionState, Credentials, Principal, UserDetail,
    UserDetailError, UserDetailProvider,
};

/// Each check needs about 19 MiB, so this bounds what a password-guessing flood can use. An
/// address has only one check at a time, so a single client cannot take every place. Many
/// addresses together can still make other logins wait.
const CONCURRENT_PASSWORD_CHECKS: usize = 2;

pub fn hash_password(password: &str) -> Result<String> {
    Argon2::default()
        .hash_password(password.as_bytes())
        .map(|hash| hash.to_string())
        .map_err(|err| anyhow!("cannot hash password: {err}"))
}

/// A logged-in account.
#[derive(Debug, Clone)]
pub struct User {
    pub name: String,
    pub home: String,
    pub access: AccessMap,
}

impl fmt::Display for User {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.name)
    }
}

impl UserDetail for User {}

struct Login {
    user: User,
    password_hash: String,
    active: bool,
    require_tls: bool,
    allowed_ips: Vec<IpNet>,
}

struct Range {
    net: IpNet,
    allow: bool,
    require_tls: bool,
}

pub struct Accounts {
    logins: HashMap<String, Login>,
    ranges: Vec<Range>,
    /// Checked for unknown names so that they take as long as a wrong password.
    decoy_hash: String,
    checks: Arc<Semaphore>,
    throttle: Throttle,
}

impl fmt::Debug for Accounts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Accounts").finish_non_exhaustive()
    }
}

impl Accounts {
    pub fn new(config: &Config) -> Result<Accounts> {
        let mut logins = HashMap::new();
        for account in &config.accounts {
            logins.insert(
                account.name.clone(),
                Login {
                    user: User {
                        name: account.name.clone(),
                        home: account.home_key()?,
                        access: account.access_map()?,
                    },
                    password_hash: account.password_hash.clone(),
                    active: account.active,
                    require_tls: account.require_tls,
                    allowed_ips: account.allowed_ips.clone(),
                },
            );
        }
        let mut ranges: Vec<Range> = config
            .ip_ranges
            .iter()
            .flat_map(|range| {
                range.addresses.iter().map(|net| Range {
                    net: *net,
                    allow: range.allow,
                    require_tls: range.require_tls,
                })
            })
            .collect();
        if ranges.is_empty() {
            ranges.extend(config::anywhere().map(|net| Range {
                net,
                allow: true,
                require_tls: true,
            }));
        }
        Ok(Accounts {
            logins,
            ranges,
            decoy_hash: hash_password("decoy")?,
            checks: Arc::new(Semaphore::new(CONCURRENT_PASSWORD_CHECKS)),
            throttle: Throttle::new(&config.auto_ban),
        })
    }

    pub fn users(&self) -> impl Iterator<Item = &User> {
        self.logins.values().map(|login| &login.user)
    }

    /// Applies the most specific matching range. Addresses in no range are refused.
    fn address_permitted(&self, ip: IpAddr, encrypted: bool) -> bool {
        self.ranges
            .iter()
            .filter(|range| range.net.contains(&ip))
            .max_by_key(|range| range.net.prefix_len())
            .is_some_and(|range| range.allow && (encrypted || !range.require_tls))
    }
}

#[async_trait]
impl Authenticator for Accounts {
    async fn authenticate(
        &self,
        username: &str,
        creds: &Credentials,
    ) -> Result<Principal, AuthenticationError> {
        let ip = creds.source_ip.to_canonical();
        let encrypted = creds.command_channel_security == ChannelEncryptionState::Tls;
        // Not logged, so that a client that keeps trying cannot flood the log.
        let Some(turn) = self.throttle.turn(ip).await else {
            return Err(AuthenticationError::BadPassword);
        };
        let result = self.check(username, creds, ip, encrypted).await;
        match result {
            Ok(_) => turn.succeeded(username),
            // Counts every refusal, even with the right password: a client that is never banned
            // would otherwise learn that the password was right.
            Err(_) => {
                if let Some(banned) = turn.failed(username) {
                    warn!(%ip, %banned, "address banned after repeated failed logins");
                }
            }
        }
        result
    }
}

impl Accounts {
    async fn check(
        &self,
        username: &str,
        creds: &Credentials,
        ip: IpAddr,
        encrypted: bool,
    ) -> Result<Principal, AuthenticationError> {
        if !self.address_permitted(ip, encrypted) {
            warn!(user = ?username, %ip, encrypted, "login refused by ip_ranges");
            return Err(AuthenticationError::IpDisallowed);
        }

        let login = self.logins.get(username);
        let hash = login.map_or(&self.decoy_hash, |login| &login.password_hash);
        let matches = self
            .password_matches(hash.clone(), creds.password.clone().unwrap_or_default())
            .await?;

        match login {
            Some(login) if matches && login.active => {
                if !login.allowed_ips.is_empty()
                    && !login.allowed_ips.iter().any(|net| net.contains(&ip))
                {
                    warn!(user = ?username, %ip, "login refused by the account's allowed_ips");
                    return Err(AuthenticationError::IpDisallowed);
                }
                if login.require_tls && !encrypted {
                    warn!(user = ?username, %ip, "login refused: the account requires TLS");
                    return Err(AuthenticationError::new("TLS required"));
                }
                Ok(Principal {
                    username: username.to_string(),
                })
            }
            _ => {
                warn!(user = ?username, %ip, "login failed");
                // Unknown and disabled accounts look the same as a wrong password.
                Err(AuthenticationError::BadPassword)
            }
        }
    }

    async fn password_matches(
        &self,
        hash: String,
        password: String,
    ) -> Result<bool, AuthenticationError> {
        let permit = Arc::clone(&self.checks)
            .acquire_owned()
            .await
            .map_err(|err| AuthenticationError::with_source("password check", err))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            PasswordHash::new(&hash).is_ok_and(|hash| {
                Argon2::default()
                    .verify_password(password.as_bytes(), &hash)
                    .is_ok()
            })
        })
        .await
        .map_err(|err| AuthenticationError::with_source("password check", err))
    }
}

#[async_trait]
impl UserDetailProvider for Accounts {
    type User = User;

    async fn provide_user_detail(&self, principal: &Principal) -> Result<User, UserDetailError> {
        self.logins
            .get(&principal.username)
            .map(|login| login.user.clone())
            .ok_or_else(|| UserDetailError::UserNotFound {
                username: principal.username.clone(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accounts(ranges: &str, allowed_ips: &str) -> Accounts {
        let hash = hash_password("right").unwrap();
        let config = Config::parse(&format!(
            "ports: [{{port: 21, security: none}}]
ip_ranges: {ranges}
storage: {{type: local, path: /srv/ftp}}
accounts:
  - {{name: on, password_hash: '{hash}', home: /, access: full, require_tls: false, allowed_ips: {allowed_ips}}}
  - {{name: tls, password_hash: '{hash}', home: /, access: full}}
  - {{name: off, password_hash: '{hash}', home: /, access: full, active: false}}
"
        ))
        .unwrap();
        Accounts::new(&config).unwrap()
    }

    async fn login(accounts: &Accounts, name: &str, password: &str, ip: &str, tls: bool) -> bool {
        let creds = Credentials {
            password: Some(password.into()),
            certificate_chain: None,
            source_ip: ip.parse().unwrap(),
            command_channel_security: if tls {
                ChannelEncryptionState::Tls
            } else {
                ChannelEncryptionState::Plaintext
            },
        };
        accounts.authenticate(name, &creds).await.is_ok()
    }

    #[tokio::test]
    async fn most_specific_range_decides() {
        let accounts = accounts(
            "[{name: any, addresses: [0.0.0.0/0]}, {name: lan, addresses: [10.0.0.0/8], require_tls: false}, {name: bad, addresses: [10.0.0.66], allow: false}]",
            "[]",
        );
        assert!(login(&accounts, "on", "right", "10.0.0.1", false).await);
        assert!(login(&accounts, "on", "right", "::ffff:10.0.0.1", false).await);
        assert!(!login(&accounts, "on", "right", "10.0.0.66", true).await);
        assert!(!login(&accounts, "on", "right", "192.0.2.1", false).await);
        assert!(login(&accounts, "on", "right", "192.0.2.1", true).await);
        // IPv6 matches no range here, so it is refused rather than allowed by default.
        assert!(!login(&accounts, "on", "right", "2001:db8::1", true).await);
    }

    #[tokio::test]
    async fn credentials_and_account_state() {
        let accounts = accounts(
            "[{name: any, addresses: [0.0.0.0/0], require_tls: false}]",
            "[192.0.2.1]",
        );
        assert!(login(&accounts, "on", "right", "192.0.2.1", false).await);
        assert!(!login(&accounts, "on", "right", "192.0.2.2", false).await);
        assert!(!login(&accounts, "on", "wrong", "192.0.2.1", false).await);
        assert!(!login(&accounts, "tls", "right", "192.0.2.1", false).await);
        assert!(login(&accounts, "tls", "right", "192.0.2.1", true).await);
        assert!(!login(&accounts, "off", "right", "192.0.2.1", false).await);
        assert!(!login(&accounts, "nobody", "decoy", "192.0.2.1", false).await);
    }
}
