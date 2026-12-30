// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Name lookup through the operating system only. iroh's own resolver falls back to public DNS
//! servers, and needs extra setup on phones.
//!
//! A system that gets no answer asks again after as much as five seconds, so one lost packet would
//! cost that much. We ask it a second time sooner. Android's holds a second question for the same
//! name back until it has an answer to the first, so there a lost packet still costs its own wait.

use iroh::dns::{BoxIter, DnsError, Resolver, TxtRecordData};
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::timeout;

/// How long an answer may take before the system is asked a second time.
const LATE: Duration = Duration::from_secs(1);
/// How many names are asked for a second time at once. Where no name server answers at all, each
/// question holds a thread for many seconds.
static SECOND: Semaphore = Semaphore::const_new(8);

#[derive(Debug, Clone, Default)]
pub(crate) struct SystemResolver(pub(crate) Retired);

/// Keeps an endpoint from its relays once a newer one with the same key has its place. The relay
/// knows only the one that came last, and an old one that has lost its connection would come back
/// after the new one and leave that without a word.
#[derive(Debug, Clone, Default)]
pub struct Retired(Arc<AtomicBool>);

impl Retired {
    pub fn retire(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn check(&self) -> io::Result<()> {
        if self.0.load(Ordering::SeqCst) { Err(io::ErrorKind::NotConnected.into()) } else { Ok(()) }
    }
}

type Lookup<T> = Pin<Box<dyn Future<Output = Result<BoxIter<T>, DnsError>> + Send>>;

async fn ask(host: &str) -> io::Result<Vec<IpAddr>> {
    Ok(tokio::net::lookup_host((host, 0)).await?.map(|address| address.ip()).collect())
}

async fn lookup(host: &str) -> io::Result<Vec<IpAddr>> {
    let host = host.trim_end_matches('.');
    let first = ask(host);
    tokio::pin!(first);
    if let Ok(answer) = timeout(LATE, &mut first).await {
        return answer;
    }
    let Ok(permit) = SECOND.try_acquire() else { return first.await };
    let host = host.to_owned();
    // On a task of its own, because the thread is taken until the system is done, however long
    // whoever asked waits.
    let second = tokio::spawn(async move {
        let _permit = permit;
        ask(&host).await
    });
    tokio::select! {
        Ok(found) = first => Ok(found),
        Ok(Ok(found)) = second => Ok(found),
        else => Err(io::ErrorKind::HostUnreachable.into()),
    }
}

async fn addresses(host: String, retired: Retired) -> Result<Vec<IpAddr>, DnsError> {
    let found = async {
        retired.check()?;
        let found = lookup(&host).await?;
        retired.check()?;
        Ok(found)
    };
    found.await.map_err(|error: io::Error| DnsError::from(n0_error::AnyError::from_std(error)))
}

/// The same for requests to our server.
impl reqwest::dns::Resolve for SystemResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let found = lookup(name.as_str()).await?;
            let found: Vec<SocketAddr> = found.into_iter().map(|ip| (ip, 0).into()).collect();
            Ok(Box::new(found.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

impl Resolver for SystemResolver {
    fn lookup_ipv4(&self, host: String) -> Lookup<Ipv4Addr> {
        let retired = self.0.clone();
        Box::pin(async move {
            let found = addresses(host, retired).await?.into_iter().filter_map(|ip| match ip {
                IpAddr::V4(ip) => Some(ip),
                IpAddr::V6(_) => None,
            });
            Ok(Box::new(found.collect::<Vec<_>>().into_iter()) as BoxIter<Ipv4Addr>)
        })
    }

    fn lookup_ipv6(&self, host: String) -> Lookup<Ipv6Addr> {
        let retired = self.0.clone();
        Box::pin(async move {
            let found = addresses(host, retired).await?.into_iter().filter_map(|ip| match ip {
                IpAddr::V6(ip) => Some(ip),
                IpAddr::V4(_) => None,
            });
            Ok(Box::new(found.collect::<Vec<_>>().into_iter()) as BoxIter<Ipv6Addr>)
        })
    }

    fn lookup_txt(&self, _host: String) -> Lookup<TxtRecordData> {
        Box::pin(async { Ok(Box::new(std::iter::empty()) as BoxIter<TxtRecordData>) })
    }

    fn clear_cache(&self) {}

    fn reset(&self) -> Box<dyn Resolver> {
        Box::new(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_retired_endpoint_finds_nothing() {
        let retired = Retired::default();
        let resolver = SystemResolver(retired.clone()).reset();
        assert!(resolver.lookup_ipv4("localhost".into()).await.is_ok());
        retired.retire();
        assert!(resolver.lookup_ipv4("localhost".into()).await.is_err());
    }
}
