// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) The Warble Contributors

//! Keeps an endpoint without direct paths from measuring its relays over and over.
//!
//! Such an endpoint can't ask a relay with single packets how far away it is, so iroh opens new connections to every
//! relay for it, about twice a minute for as long as the endpoint exists. That is worth it once, to choose a relay. From
//! then on the one that was chosen is as good as any, so its name and those of the others aren't looked up until the
//! connection to it is lost.

use std::collections::HashSet;
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use iroh::dns::{BoxIter, DnsError, DnsResolver, Resolver, TxtRecordData};
use iroh::{Endpoint, Watcher};

/// How long a name server may take. The usual limits of iroh are shorter, so this only ends what nobody waits for.
const WAIT: Duration = Duration::from_secs(10);

type Asks = Mutex<Option<Box<dyn FnMut() -> bool + Send>>>;
type Answer<T> = Pin<Box<dyn Future<Output = Result<BoxIter<T>, DnsError>> + Send>>;

/// Looks up names, except those of the relays while the endpoint is connected to one of them.
#[derive(Clone)]
pub(crate) struct Quiet {
    all: DnsResolver,
    relays: Arc<HashSet<String>>,
    home: Arc<Asks>,
}

impl fmt::Debug for Quiet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Quiet").field("relays", &self.relays).finish_non_exhaustive()
    }
}

impl Quiet {
    pub fn new(relays: impl IntoIterator<Item = String>) -> Self {
        Self { all: DnsResolver::new(), relays: Arc::new(relays.into_iter().collect()), home: Arc::default() }
    }

    /// The endpoint that this is for. Until this is called, every name is looked up.
    pub fn watch(&self, ep: &Endpoint) {
        let mut home = ep.home_relay_status();
        let asks = move || home.get().iter().any(iroh::endpoint::RelayStatus::is_connected);
        *self.home.lock().expect("nobody panics here") = Some(Box::new(asks));
    }

    fn is_needless(&self, host: &str) -> bool {
        self.relays.contains(host.trim_end_matches('.'))
            && self.home.lock().expect("nobody panics here").as_mut().is_some_and(|is_home| is_home())
    }
}

impl Resolver for Quiet {
    fn lookup_ipv4(&self, host: String) -> Answer<Ipv4Addr> {
        let this = self.clone();
        Box::pin(async move {
            if this.is_needless(&host) {
                return Ok(Box::new(std::iter::empty()) as BoxIter<_>);
            }
            let found: Vec<IpAddr> = this.all.lookup_ipv4(host, WAIT).await?.collect();
            Ok(Box::new(found.into_iter().filter_map(|ip| match ip {
                IpAddr::V4(ip) => Some(ip),
                IpAddr::V6(_) => None,
            })) as BoxIter<_>)
        })
    }

    fn lookup_ipv6(&self, host: String) -> Answer<Ipv6Addr> {
        let this = self.clone();
        Box::pin(async move {
            if this.is_needless(&host) {
                return Ok(Box::new(std::iter::empty()) as BoxIter<_>);
            }
            let found: Vec<IpAddr> = this.all.lookup_ipv6(host, WAIT).await?.collect();
            Ok(Box::new(found.into_iter().filter_map(|ip| match ip {
                IpAddr::V6(ip) => Some(ip),
                IpAddr::V4(_) => None,
            })) as BoxIter<_>)
        })
    }

    fn lookup_txt(&self, host: String) -> Answer<TxtRecordData> {
        let all = self.all.clone();
        Box::pin(async move {
            let found: Vec<TxtRecordData> = all.lookup_txt(host, WAIT).await?.collect();
            Ok(Box::new(found.into_iter()) as BoxIter<_>)
        })
    }

    fn clear_cache(&self) {
        self.all.clear_cache();
    }

    fn reset(&self) -> Box<dyn Resolver> {
        self.all.reset();
        Box::new(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_relay_is_looked_up_only_until_there_is_one() {
        let q = Quiet::new(["localhost".to_string()]);
        let mut home = Vec::new();
        for is_home in [None, Some(false), Some(true), Some(false)] {
            if let Some(yes) = is_home {
                *q.home.lock().unwrap() = Some(Box::new(move || yes));
            }
            home.push(q.is_needless("localhost.") || q.is_needless("localhost"));
            assert!(!q.is_needless("dns.iroh.link"));
        }
        assert_eq!(home, [false, false, true, false]);
        *q.home.lock().unwrap() = Some(Box::new(|| true));
        assert_eq!(q.lookup_ipv4("localhost".into()).await.unwrap().count(), 0);
        assert_eq!(q.lookup_ipv6("localhost".into()).await.unwrap().count(), 0);
    }
}
