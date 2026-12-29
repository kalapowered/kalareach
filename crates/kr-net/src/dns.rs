// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! Name lookup through the operating system only. iroh's own resolver falls back to public DNS
//! servers, and needs extra setup on phones.

use iroh::dns::{BoxIter, DnsError, Resolver, TxtRecordData};
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::pin::Pin;

#[derive(Debug, Clone, Default)]
pub(crate) struct SystemResolver;

type Lookup<T> = Pin<Box<dyn Future<Output = Result<BoxIter<T>, DnsError>> + Send>>;

async fn lookup(host: String) -> Result<Vec<IpAddr>, DnsError> {
    let host = host.trim_end_matches('.');
    let found = tokio::net::lookup_host((host, 0))
        .await
        .map_err(|error| DnsError::from(n0_error::AnyError::from_std(error)))?;
    Ok(found.map(|address| address.ip()).collect())
}

impl Resolver for SystemResolver {
    fn lookup_ipv4(&self, host: String) -> Lookup<Ipv4Addr> {
        Box::pin(async move {
            let found = lookup(host).await?.into_iter().filter_map(|ip| match ip {
                IpAddr::V4(ip) => Some(ip),
                IpAddr::V6(_) => None,
            });
            Ok(Box::new(found.collect::<Vec<_>>().into_iter()) as BoxIter<Ipv4Addr>)
        })
    }

    fn lookup_ipv6(&self, host: String) -> Lookup<Ipv6Addr> {
        Box::pin(async move {
            let found = lookup(host).await?.into_iter().filter_map(|ip| match ip {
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
