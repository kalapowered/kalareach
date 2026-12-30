// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Name lookup through the operating system only. iroh's own resolver falls back to public DNS
//! servers, and needs extra setup on phones.
//!
//! A system that gets no answer asks again after as much as five seconds, so one lost packet would
//! cost that much. We ask it a second time sooner.

use iroh::dns::{BoxIter, DnsError, Resolver, TxtRecordData};
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::time::timeout;

/// How long an answer may take before the system is asked a second time.
const LATE: Duration = Duration::from_secs(1);
/// How many names are asked for a second time at once. Where no name server answers at all, each
/// question holds a thread for many seconds.
static SECOND: Semaphore = Semaphore::const_new(8);

#[derive(Debug, Clone, Default)]
pub(crate) struct SystemResolver;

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

async fn addresses(host: String) -> Result<Vec<IpAddr>, DnsError> {
    lookup(&host).await.map_err(|error| DnsError::from(n0_error::AnyError::from_std(error)))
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
        Box::pin(async move {
            let found = addresses(host).await?.into_iter().filter_map(|ip| match ip {
                IpAddr::V4(ip) => Some(ip),
                IpAddr::V6(_) => None,
            });
            Ok(Box::new(found.collect::<Vec<_>>().into_iter()) as BoxIter<Ipv4Addr>)
        })
    }

    fn lookup_ipv6(&self, host: String) -> Lookup<Ipv6Addr> {
        Box::pin(async move {
            let found = addresses(host).await?.into_iter().filter_map(|ip| match ip {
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
        Box::new(Self)
    }
}
