//! The YAML configuration file.

use crate::{
    access::{AccessMap, Rights},
    paths,
};
use anyhow::{Context, Result, bail, ensure};
use argon2::password_hash::phc::PasswordHash;
use ipnet::IpNet;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    ops::RangeInclusive,
    path::{Path, PathBuf},
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default_welcome")]
    pub welcome_message: String,
    pub ports: Vec<Port>,
    pub tls: Option<Tls>,
    #[serde(default)]
    pub passive: Passive,
    /// Also accept active mode (`PORT`), where the server connects back to the client.
    #[serde(default)]
    pub active_mode: bool,
    #[serde(default = "default_idle_timeout")]
    pub idle_timeout_seconds: u64,
    /// Ends a transfer when the client neither sends nor accepts data for this long.
    #[serde(default = "default_transfer_timeout")]
    pub transfer_timeout_seconds: u64,
    #[serde(default)]
    pub ip_ranges: Vec<IpRange>,
    #[serde(default)]
    pub auto_ban: AutoBan,
    pub storage: Storage,
    pub accounts: Vec<Account>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Port {
    #[serde(default = "default_address")]
    pub address: IpAddr,
    pub port: u16,
    #[serde(default)]
    pub security: Security,
}

impl Port {
    pub fn socket_addr(&self) -> SocketAddr {
        SocketAddr::new(self.address, self.port)
    }
}

/// Connection security of a port.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    /// Plain FTP only.
    None,
    /// Plain FTP, with an upgrade to FTPS on request (`AUTH TLS`).
    StarttlsOptional,
    /// Explicit FTPS for both the control and data connections.
    #[default]
    StarttlsRequired,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tls {
    pub certificate_file: PathBuf,
    pub private_key_file: PathBuf,
    /// Require data connections to resume the control connection's TLS session. Safer, but many
    /// older clients cannot do it.
    #[serde(default)]
    pub require_session_reuse: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Passive {
    /// Public IPv4 address or DNS name to advertise. Needed behind NAT.
    pub host: Option<String>,
    #[serde(default = "default_passive_ports")]
    pub ports: String,
}

impl Default for Passive {
    fn default() -> Self {
        Passive {
            host: None,
            ports: default_passive_ports(),
        }
    }
}

impl Passive {
    pub fn port_range(&self) -> Result<RangeInclusive<u16>> {
        let parsed = self
            .ports
            .split_once('-')
            .and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?)));
        match parsed {
            Some((first, last)) if first >= 1024 && first <= last => Ok(first..=last),
            _ => bail!(
                "passive.ports must look like 50000-50050 and start at 1024 or above, not '{}'",
                self.ports
            ),
        }
    }
}

/// Login policy for a block of client addresses. The most specific matching range applies.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IpRange {
    pub name: String,
    #[serde(deserialize_with = "networks")]
    pub addresses: Vec<IpNet>,
    #[serde(default = "yes")]
    pub allow: bool,
    #[serde(default = "yes")]
    pub require_tls: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AutoBan {
    pub enabled: bool,
    pub max_failed_logins: u32,
    pub minutes: u64,
}

impl Default for AutoBan {
    fn default() -> Self {
        AutoBan {
            enabled: true,
            max_failed_logins: 5,
            minutes: 15,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Storage {
    /// A directory owned by the server process.
    Local { path: PathBuf },
    /// A bucket in any S3-compatible service.
    S3 {
        endpoint: String,
        region: String,
        bucket: String,
        access_key_id: Secret,
        secret_access_key: Secret,
    },
}

/// A value kept out of logs. `${NAME}` is read from that environment variable.
#[derive(Deserialize)]
#[serde(try_from = "String")]
pub struct Secret(pub String);

impl TryFrom<String> for Secret {
    type Error = String;

    fn try_from(value: String) -> Result<Self, String> {
        match value.strip_prefix("${").and_then(|v| v.strip_suffix('}')) {
            Some(name) => std::env::var(name)
                .map(Secret)
                .map_err(|err| format!("{name}: {err}")),
            None => Ok(Secret(value)),
        }
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[hidden]")
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    pub name: String,
    pub password_hash: String,
    #[serde(default = "yes")]
    pub active: bool,
    /// Refuse plain FTP logins to this account, even where `ip_ranges` permits them.
    #[serde(default = "yes")]
    pub require_tls: bool,
    /// Directory in the storage that this account sees as `/`. Homes may be shared or nested.
    pub home: String,
    /// Rights on the home directory, inherited by everything below it.
    pub access: Rights,
    /// Overrides for directories below the home, keyed by path relative to the home.
    #[serde(default)]
    pub rules: BTreeMap<String, Rights>,
    /// Addresses this account may log in from. Empty means anywhere `ip_ranges` permits.
    #[serde(default, deserialize_with = "networks")]
    pub allowed_ips: Vec<IpNet>,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("name", &self.name)
            .field("active", &self.active)
            .field("home", &self.home)
            .field("access", &self.access)
            .field("rules", &self.rules)
            .finish_non_exhaustive()
    }
}

impl Account {
    /// The home as an object key prefix, without leading or trailing slashes.
    pub fn home_key(&self) -> Result<String> {
        clean_path(&self.home)
            .with_context(|| format!("account '{}': bad home '{}'", self.name, self.home))
    }

    pub fn access_map(&self) -> Result<AccessMap> {
        let mut rules = BTreeMap::new();
        for (path, rights) in &self.rules {
            let clean = clean_path(path)
                .with_context(|| format!("account '{}': bad rule path '{path}'", self.name))?;
            ensure!(
                !clean.is_empty(),
                "account '{}': use 'access' instead of a rule for '/'",
                self.name
            );
            ensure!(
                rules.insert(clean, *rights).is_none(),
                "account '{}': more than one rule for '{path}'",
                self.name
            );
        }
        Ok(AccessMap::new(self.access, rules))
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        Self::parse(&text).with_context(|| format!("in {}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Config> {
        let config: Config = serde_saphyr::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    /// Whether some account can log in without TLS from some address.
    fn allows_plaintext(&self) -> bool {
        self.ip_ranges.iter().any(|r| r.allow && !r.require_tls)
            && self.accounts.iter().any(|a| !a.require_tls)
    }

    fn validate(&self) -> Result<()> {
        ensure!(!self.ports.is_empty(), "ports: add at least one");
        ensure!(!self.accounts.is_empty(), "accounts: add at least one");
        ensure!(
            !self.welcome_message.chars().any(char::is_control),
            "welcome_message must be a single line"
        );
        ensure!(
            self.idle_timeout_seconds > 0 && self.transfer_timeout_seconds > 0,
            "timeouts must be above zero"
        );
        let passive = self.passive.port_range()?;
        for port in &self.ports {
            ensure!(
                port.security == Security::None || self.tls.is_some(),
                "port {}: security {:?} needs a tls section",
                port.port,
                port.security
            );
            ensure!(
                port.security != Security::None || self.allows_plaintext(),
                "port {}: without TLS nobody could log in; set require_tls: false on an ip_ranges entry and on an account",
                port.port
            );
            ensure!(
                !passive.contains(&port.port),
                "port {} is inside passive.ports",
                port.port
            );
        }
        ensure!(
            !self.auto_ban.enabled
                || (self.auto_ban.max_failed_logins > 0 && self.auto_ban.minutes > 0),
            "auto_ban: max_failed_logins and minutes must be above zero"
        );

        let mut networks = HashSet::new();
        for range in &self.ip_ranges {
            for net in &range.addresses {
                ensure!(
                    networks.insert(net.trunc()),
                    "ip_ranges '{}': {net} is listed twice",
                    range.name
                );
            }
        }

        let mut names = HashSet::new();
        for account in &self.accounts {
            ensure!(!account.name.is_empty(), "accounts: a name is empty");
            ensure!(
                names.insert(&account.name),
                "account '{}' is listed twice",
                account.name
            );
            ensure!(
                PasswordHash::new(&account.password_hash)
                    .is_ok_and(|hash| hash.algorithm.as_str().starts_with("argon2")),
                "account '{}': password_hash must come from `ftpserver hash-password`",
                account.name
            );
            account.home_key()?;
            account.access_map()?;
        }
        Ok(())
    }
}

fn clean_path(path: &str) -> Result<String> {
    ensure!(
        !path.split('/').any(|part| part == ".." || part == "."),
        "'.' and '..' are not allowed"
    );
    paths::normalize(path).context("control characters are not allowed")
}

/// Accepts one or more networks; a bare address means just that host.
fn networks<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<IpNet>, D::Error> {
    Vec::<String>::deserialize(deserializer)?
        .iter()
        .map(|text| {
            text.parse::<IpNet>()
                .or_else(|_| text.parse::<IpAddr>().map(IpNet::from))
                .map_err(|_| {
                    serde::de::Error::custom(format!("'{text}' is not an IP address or CIDR block"))
                })
        })
        .collect()
}

/// The networks covering every client, used when no `ip_ranges` are configured.
pub fn anywhere() -> [IpNet; 2] {
    [
        IpNet::new_assert(Ipv4Addr::UNSPECIFIED.into(), 0),
        IpNet::new_assert(Ipv6Addr::UNSPECIFIED.into(), 0),
    ]
}

fn default_welcome() -> String {
    "FTP server ready".into()
}
fn default_address() -> IpAddr {
    Ipv4Addr::UNSPECIFIED.into()
}
fn default_idle_timeout() -> u64 {
    600
}
fn default_transfer_timeout() -> u64 {
    300
}
fn default_passive_ports() -> String {
    "50000-50100".into()
}
fn yes() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$c29tZXNhbHRzb21lc2FsdA$UxqB3sbhGSyFPMnCAhGMPHsZ0nU7Bz3Qx1hzcLq0JqE";

    fn config(extra: &str, account: &str) -> Result<Config> {
        Config::parse(&format!(
            "{extra}\nstorage: {{type: local, path: /srv/ftp}}\naccounts:\n  - {{name: a, password_hash: '{HASH}', {account}}}\n"
        ))
    }

    const PLAIN: &str = "ports: [{port: 21, security: none}]\nip_ranges: [{name: lan, addresses: [10.0.0.0/8], require_tls: false}]";

    fn error(result: Result<Config>) -> String {
        format!("{:#}", result.unwrap_err())
    }

    #[test]
    fn example_file_is_valid() {
        Config::parse(include_str!("../ftpserver.example.yaml")).unwrap();
    }

    #[test]
    fn s3_secrets_come_from_the_environment_and_stay_out_of_debug_output() {
        let parse = |secret: &str| {
            serde_saphyr::from_str::<Storage>(&format!(
                "{{type: s3, endpoint: e, region: r, bucket: b, access_key_id: k, secret_access_key: '{secret}'}}"
            ))
        };
        assert!(!format!("{:?}", parse("hunter2").unwrap()).contains("hunter2"));
        assert!(parse("${FTPSERVER_TEST_UNSET_VARIABLE}").is_err());
        // Cargo sets this one.
        let Storage::S3 {
            secret_access_key, ..
        } = parse("${CARGO_PKG_NAME}").unwrap()
        else {
            panic!("expected s3");
        };
        assert_eq!(secret_access_key.0, "ftpserver");
        assert!(serde_saphyr::from_str::<Storage>("{type: local, path: /a, bucket: b}").is_err());
    }

    #[test]
    fn tls_is_the_default_and_plaintext_must_be_asked_for() {
        let missing_cert = error(config("ports: [{port: 21}]", "home: /, access: full"));
        assert!(
            missing_cert.contains("needs a tls section"),
            "{missing_cert}"
        );
        let locked_out = error(config(
            "ports: [{port: 21, security: none}]",
            "home: /, access: full",
        ));
        assert!(locked_out.contains("require_tls: false"), "{locked_out}");
        // Both the address and the account have to permit it.
        assert!(config(PLAIN, "home: /, access: full").is_err());
        config(PLAIN, "home: /, access: full, require_tls: false").unwrap();
    }

    #[test]
    fn rejects_ambiguous_or_escaping_paths() {
        for account in [
            "home: /a/../b, access: full",
            "home: /, access: full, rules: {/: none}",
            "home: /, access: full, rules: {/x/../y: none}",
            "home: /, access: full, rules: {/x: none, x/: full}",
        ] {
            let message = error(config(PLAIN, &format!("{account}, require_tls: false")));
            assert!(message.contains("account 'a'"), "{message}");
        }
    }

    #[test]
    fn rejects_unknown_keys_and_missing_access() {
        let unknown = error(config(PLAIN, "home: /, access: full, acces: none"));
        assert!(unknown.contains("acces"), "{unknown}");
        let missing = error(config(PLAIN, "home: /, require_tls: false"));
        assert!(missing.contains("access"), "{missing}");
    }
}
