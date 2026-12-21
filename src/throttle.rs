//! Limits on password checks per client address.
//!
//! libunftp has a ban of its own, but it applies it only after the password has been checked. A
//! banned client could still keep the server busy, and could tell the right password from the
//! wrong ones by how long the refusal took. Here a banned client is refused before any check.

use crate::config::AutoBan;
use ipnet::IpNet;
use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    net::{IpAddr, Ipv6Addr},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{sync::OwnedMutexGuard, time::Instant};

/// Logins that one address may have in progress or waiting. A client can send passwords without waiting for the
/// answers, so without a limit it could pile up any number of them.
const MAX_WAITING: usize = 100;
/// Addresses to remember, which takes tens of megabytes at most.
const MAX_ADDRESSES: usize = 100_000;
const PRUNE_INTERVAL: Duration = Duration::from_secs(60);

#[derive(Default)]
struct Address {
    /// Held during a check. Clones of the `Arc` count the logins in progress or waiting.
    turn: Arc<tokio::sync::Mutex<()>>,
    /// The account of each failure, as a hash because a client can send names of any length.
    failures: Vec<u64>,
    last_failure: Option<Instant>,
}

struct State {
    addresses: HashMap<IpAddr, Address>,
    pruned: Instant,
}

pub struct Throttle {
    /// Zero turns bans off.
    max_failures: u32,
    ban: Duration,
    names: RandomState,
    state: Mutex<State>,
}

/// Permission to check one password. The address's next login waits until this is dropped.
pub struct Turn<'a> {
    throttle: &'a Throttle,
    address: IpAddr,
    _guard: OwnedMutexGuard<()>,
}

impl Throttle {
    pub fn new(config: &AutoBan) -> Throttle {
        Throttle {
            max_failures: if config.enabled {
                config.max_failed_logins
            } else {
                0
            },
            ban: Duration::from_secs(config.minutes.saturating_mul(60)),
            names: RandomState::new(),
            state: Mutex::new(State {
                addresses: HashMap::new(),
                pruned: Instant::now(),
            }),
        }
    }

    /// Waits for the address's turn. `None` if it is banned or has too many logins waiting.
    pub async fn turn(&self, ip: IpAddr) -> Option<Turn<'_>> {
        let address = group(ip);
        let turn = {
            let mut state = self.state();
            if state.pruned.elapsed() > PRUNE_INTERVAL {
                state.pruned = Instant::now();
                state.addresses.retain(|_, entry| {
                    Arc::strong_count(&entry.turn) > 1 || self.recent_failures(entry) > 0
                });
            }
            // Forgets everyone, since refusing new addresses would lock out real clients. Whoever
            // has this many addresses gains nothing from it: each already has its own guesses.
            if state.addresses.len() >= MAX_ADDRESSES && !state.addresses.contains_key(&address) {
                state
                    .addresses
                    .retain(|_, entry| Arc::strong_count(&entry.turn) > 1);
            }
            let entry = state.addresses.entry(address).or_default();
            if self.banned(entry) || Arc::strong_count(&entry.turn) > MAX_WAITING {
                return None;
            }
            Arc::clone(&entry.turn)
        };
        let guard = turn.lock_owned().await;
        // The logins ahead of this one may have led to a ban.
        let banned = self
            .state()
            .addresses
            .get(&address)
            .is_some_and(|entry| self.banned(entry));
        (!banned).then_some(Turn {
            throttle: self,
            address,
            _guard: guard,
        })
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn recent_failures(&self, entry: &Address) -> usize {
        match entry.last_failure {
            Some(at) if at.elapsed() < self.ban => entry.failures.len(),
            _ => 0,
        }
    }

    fn banned(&self, entry: &Address) -> bool {
        self.max_failures > 0 && self.recent_failures(entry) >= self.max_failures as usize
    }
}

impl Turn<'_> {
    /// Forgets the failures of this account only. Otherwise a client with one working account could
    /// guess at the others for ever, by logging in to its own before each ban.
    pub fn succeeded(self, account: &str) {
        let account = self.throttle.names.hash_one(account);
        let mut state = self.throttle.state();
        let entry = state.addresses.entry(self.address).or_default();
        entry.failures.retain(|failed| *failed != account);
    }

    /// Returns the addresses that are now banned, if any.
    pub fn failed(self, account: &str) -> Option<IpNet> {
        if self.throttle.max_failures == 0 {
            return None;
        }
        let mut state = self.throttle.state();
        let entry = state.addresses.entry(self.address).or_default();
        if self.throttle.recent_failures(entry) == 0 {
            entry.failures.clear();
        }
        entry.failures.push(self.throttle.names.hash_one(account));
        entry.last_failure = Some(Instant::now());
        let prefix = if self.address.is_ipv6() { 64 } else { 32 };
        self.throttle
            .banned(entry)
            .then(|| IpNet::new_assert(self.address, prefix))
    }
}

/// One IPv6 customer usually has a whole /64, so its addresses count as one.
fn group(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => Ipv6Addr::from_bits(ip.to_bits() & !u128::from(u64::MAX)).into(),
        ip => ip,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn throttle(max_failures: u32, ban: Duration) -> Throttle {
        let mut throttle = Throttle::new(&AutoBan::default());
        throttle.max_failures = max_failures;
        throttle.ban = ban;
        throttle
    }

    async fn fail(throttle: &Throttle, ip: &str) -> bool {
        throttle
            .turn(ip.parse().unwrap())
            .await
            .unwrap()
            .failed("app")
            .is_some()
    }

    async fn refused(throttle: &Throttle, ip: &str) -> bool {
        throttle.turn(ip.parse().unwrap()).await.is_none()
    }

    #[tokio::test(start_paused = true)]
    async fn bans_one_address_until_the_time_is_up() {
        let throttle = throttle(2, Duration::from_secs(60));
        assert!(!fail(&throttle, "192.0.2.1").await);
        assert!(fail(&throttle, "::ffff:192.0.2.1").await);
        assert!(refused(&throttle, "192.0.2.1").await);
        assert!(!refused(&throttle, "192.0.2.2").await);
        tokio::time::advance(Duration::from_secs(59)).await;
        assert!(refused(&throttle, "192.0.2.1").await);
        tokio::time::advance(Duration::from_secs(2)).await;
        assert!(!fail(&throttle, "192.0.2.1").await);
    }

    #[tokio::test]
    async fn success_starts_the_count_again() {
        let throttle = throttle(2, Duration::from_secs(60));
        assert!(!fail(&throttle, "192.0.2.1").await);
        let turn = throttle.turn("192.0.2.1".parse().unwrap()).await;
        turn.unwrap().succeeded("app");
        assert!(!fail(&throttle, "192.0.2.1").await);
        // Another account's success does not.
        let turn = throttle.turn("192.0.2.1".parse().unwrap()).await;
        turn.unwrap().succeeded("other");
        assert!(fail(&throttle, "192.0.2.1").await);
    }

    #[tokio::test]
    async fn an_ipv6_network_counts_as_one_address() {
        let throttle = throttle(1, Duration::from_secs(60));
        let turn = throttle.turn("2001:db8::1".parse().unwrap()).await;
        let banned = turn.unwrap().failed("app").unwrap();
        assert_eq!(banned.to_string(), "2001:db8::/64");
        assert!(refused(&throttle, "2001:db8::ffff:0:0:2").await);
        assert!(!refused(&throttle, "2001:db8:0:1::1").await);
    }

    #[tokio::test]
    async fn waiting_logins_are_limited_and_see_a_new_ban() {
        let throttle = throttle(1, Duration::from_secs(60));
        let ip = "192.0.2.1".parse().unwrap();
        let first = throttle.turn(ip).await.unwrap();
        let waiting =
            futures_util::future::join_all((0..MAX_WAITING + 50).map(|_| throttle.turn(ip)));
        let (_, turns) = tokio::join!(
            async {
                tokio::task::yield_now().await;
                // The first login holds one of the places.
                let entries = throttle.state();
                assert_eq!(
                    Arc::strong_count(&entries.addresses[&ip].turn),
                    MAX_WAITING + 1
                );
                drop(entries);
                assert!(first.failed("app").is_some());
            },
            waiting
        );
        assert!(turns.iter().all(Option::is_none));
    }

    #[tokio::test]
    async fn a_full_table_keeps_only_logins_in_progress() {
        let throttle = throttle(1, Duration::from_secs(60));
        let busy = throttle.turn("192.0.2.1".parse().unwrap()).await.unwrap();
        for n in 1..MAX_ADDRESSES as u32 {
            let ip = std::net::Ipv4Addr::from_bits(0x0a00_0000 + n);
            throttle.turn(ip.into()).await.unwrap().failed("app");
        }
        assert_eq!(throttle.state().addresses.len(), MAX_ADDRESSES);
        assert!(refused(&throttle, "10.0.0.1").await);
        assert!(!refused(&throttle, "192.0.2.2").await);
        assert_eq!(throttle.state().addresses.len(), 2);
        assert!(busy.failed("app").is_some());
        assert!(refused(&throttle, "192.0.2.1").await);
    }

    #[tokio::test]
    async fn without_bans_failures_do_not_refuse() {
        let throttle = throttle(0, Duration::from_secs(60));
        for _ in 0..20 {
            assert!(!fail(&throttle, "192.0.2.1").await);
        }
    }
}
