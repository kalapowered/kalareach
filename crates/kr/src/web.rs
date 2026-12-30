// SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception

//! One way to talk to our server over HTTPS, through the proxy that the person has set. It trusts
//! what the system trusts, so a company's own certificate works, and the public ones built in, so
//! a system without a certificate store can still update. And plain HTTP to what runs here.

use kr_net::hides;
use std::time::Duration;

/// A request that gets no bytes for this long is over: the network went away or the laptop slept.
const SILENCE: Duration = Duration::from_secs(30);

/// For a server of ours on this machine: plain HTTP, so no certificates, and no proxy of the
/// person's in between.
pub fn local() -> anyhow::Result<reqwest::Client> {
    Ok(here()?
        // What is on this machine stays on it.
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let here =
                matches!(attempt.url().host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
            if here && attempt.previous().len() <= 3 { attempt.follow() } else { attempt.stop() }
        }))
        .build()?)
}

/// For a plugin that speaks to its own program. It follows nothing, because the next server may be
/// somebody else's.
pub fn to_program() -> anyhow::Result<reqwest::Client> {
    Ok(here()?.redirect(reqwest::redirect::Policy::none()).build()?)
}

fn here() -> anyhow::Result<reqwest::ClientBuilder> {
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls(rustls::RootCertStore::empty())?)
        .no_proxy()
        .connect_timeout(Duration::from_secs(5)))
}

/// The title of the page that a web app on this machine serves, if it serves a page that has one.
/// Only its front page is asked for: a longer address from a program's output may act when opened.
pub async fn page_title(port: u16) -> Option<String> {
    let page = local().ok()?.get(format!("http://localhost:{port}/"));
    let mut page = page.timeout(Duration::from_secs(5)).send().await.ok()?;
    let kind = page.headers().get(reqwest::header::CONTENT_TYPE)?.to_str().ok()?;
    if !kind.contains("text/html") {
        return None;
    }
    // A title is near the top.
    let mut start = Vec::new();
    while start.len() < 64 * 1024
        && let Some(piece) = page.chunk().await.ok()?
    {
        start.extend_from_slice(&piece);
    }
    title_of(&String::from_utf8_lossy(&start))
}

/// The words between `<title>` and `</title>`, as a person reads them.
fn title_of(html: &str) -> Option<String> {
    // The same length as `html`, so a place in one is the same place in the other.
    let lower = html.to_ascii_lowercase();
    let tag = lower
        .match_indices("<title")
        .map(|(at, tag)| at + tag.len())
        .find(|&after| lower[after..].starts_with(|c: char| c == '>' || c.is_ascii_whitespace()))?;
    let from = tag + lower[tag..].find('>')? + 1;
    let to = from + lower[from..].find("</title")?;
    let words = unescaped(&html[from..to]);
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    let shown: String = words.chars().filter(|c| !c.is_control() && !hides(*c)).take(80).collect();
    Some(shown).filter(|title| !title.is_empty())
}

/// The text with the characters that HTML writes as `&amp;` or `&#39;` put back.
fn unescaped(text: &str) -> String {
    let mut out = String::new();
    let mut pieces = text.split('&');
    out.push_str(pieces.next().unwrap_or_default());
    for piece in pieces {
        let found = piece.split_once(';').and_then(|(name, rest)| {
            let code = match name {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => ' ',
                _ => {
                    let number = name.strip_prefix('#')?;
                    let number = match number.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16),
                        None => number.parse(),
                    };
                    char::from_u32(number.ok()?)?
                }
            };
            Some((code, rest))
        });
        match found {
            Some((code, rest)) => {
                out.push(code);
                out.push_str(rest);
            }
            None => {
                out.push('&');
                out.push_str(piece);
            }
        }
    }
    out
}

fn tls(roots: rustls::RootCertStore) -> anyhow::Result<rustls::ClientConfig> {
    // Ring is in the program already, for iroh. Rustls would rather have aws-lc-rs, which is a
    // second crypto library of megabytes.
    #[allow(deprecated)]
    let ring = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    Ok(rustls::ClientConfig::builder_with_provider(ring)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth())
}

pub fn client() -> anyhow::Result<reqwest::Client> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    // One that can't be read is left out. The others still work.
    roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls(roots)?)
        .user_agent(format!("kr/{}", crate::update::VERSION))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(SILENCE)
        .build()?)
}

#[cfg(test)]
mod tests {
    use super::title_of;

    #[test]
    fn reads_the_title_of_a_page() {
        let page = "<!DOCTYPE html><HEAD><titlebar></titlebar>\n<Title data-x=\"1\">\n  Riley&#39;s \
                    shop &amp; co &copy;\u{202e}\n</TITLE></head>";
        assert_eq!(title_of(page).as_deref(), Some("Riley's shop & co &copy;"));
        assert_eq!(title_of("<title></title>"), None);
        assert_eq!(title_of("{\"title\": \"not a page\"}"), None);
        assert_eq!(title_of("<title>cut off"), None);
    }
}
