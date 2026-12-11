//! The rules an address meets before this phone offers to open it.
//!
//! One function, [`read_link`], reads an address once. It accepts `https` in the bytes of RFC 3986,
//! component by component, with no user part, a host of labels made of letters, digits and hyphens,
//! no trailing dot, no IP address, no punycode label, a known public suffix (the list's private
//! section in use) with a registrable domain before it, and not this application's own callback
//! address. What it returns is the one parse that both the display and the opening use, so the
//! address the person sees is the address that is handed over.

use std::fmt;
use std::ops::Range;

use kr_protocol::question::MAX_ITEM_ADDRESS_BYTES;
use tauri::Url;

use super::LinkRefusalKind;

/// The host of this application's own callback address, which an installed application claims.
const OWN_CALLBACK_HOST: &str = "reach.kala.to";

/// The path the application claims on that host, as the platform's own filter reads it: the path
/// with its percent escapes decoded once. An address with this path would return to this
/// application and not to a browser. Slashes at the end of the path do not make another path of
/// it, so the path is also refused with them. A different path that only begins with the same
/// letters, or that goes on with another segment, is not claimed, so it is not refused.
const OWN_CALLBACK_PATH: &str = "/app/oauth/callback";

/// The most bytes of a path the page draws before the path is cut and the cut is marked.
const PATH_SHOWN_BYTES: usize = 48;

/// The longest host, in bytes.
const MAX_HOST_BYTES: usize = 253;

/// The longest label of a host, in bytes.
const MAX_LABEL_BYTES: usize = 63;

/// The mark that ends a path that was cut, or that has a query or a fragment after it.
const CUT: char = '\u{2026}';

/// One address, read once: the value that is opened and the pieces that are drawn.
///
/// `Debug` prints no address.
#[derive(Clone, PartialEq, Eq)]
pub struct ParsedLink {
    url: Url,
    host: String,
    domain: Range<usize>,
    port: Option<u16>,
    path: String,
}

impl fmt::Debug for ParsedLink {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ParsedLink(<address>)")
    }
}

impl ParsedLink {
    /// The address as it is handed to the platform.
    #[must_use]
    pub fn href(&self) -> &str {
        self.url.as_str()
    }

    /// The whole host, lower case ASCII.
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// The span of the host that is its registrable domain.
    #[must_use]
    pub fn domain(&self) -> Range<usize> {
        self.domain.clone()
    }

    /// The port, when it is not the default one for `https`.
    #[must_use]
    pub const fn port(&self) -> Option<u16> {
        self.port
    }

    /// The path's shortened form.
    #[must_use]
    pub fn path(&self) -> &str {
        &self.path
    }

    /// The address line the page draws: the host, the port when there is one, and the path's
    /// shortened form.
    #[must_use]
    pub fn drawn(&self) -> String {
        match self.port {
            Some(port) => format!("{}:{port}{}", self.host, self.path),
            None => format!("{}{}", self.host, self.path),
        }
    }
}

/// Reads one address.
///
/// # Errors
///
/// Returns the kind of the first rule the address breaks: the scheme, then the bytes, the parse, the
/// user part, the host's labels, the application's own address, and the suffix.
pub fn read_link(address: &str) -> Result<ParsedLink, LinkRefusalKind> {
    use LinkRefusalKind as Kind;

    if address.len() > MAX_ITEM_ADDRESS_BYTES {
        return Err(Kind::Unparsable);
    }
    let Some((scheme, rest)) = address.split_once(':') else {
        return Err(Kind::NotHttps);
    };
    if !scheme.eq_ignore_ascii_case("https") {
        return Err(Kind::NotHttps);
    }
    let Some(rest) = rest.strip_prefix("//") else {
        return Err(Kind::Unparsable);
    };
    if !in_rfc_3986(rest) {
        return Err(Kind::BytesOutsideTheSet);
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(Kind::Credentials);
    }
    let url = Url::parse(address).map_err(|_| Kind::Unparsable)?;
    if url.scheme() != "https" {
        return Err(Kind::NotHttps);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(Kind::Credentials);
    }
    // A host that is not a domain is an IP address, which the parse writes in one form whatever the
    // address spelled.
    let Some(host) = url.domain().map(str::to_owned) else {
        return Err(if url.host_str().is_some() {
            Kind::IpAddress
        } else {
            Kind::Unparsable
        });
    };
    check_labels(&host)?;
    if host == OWN_CALLBACK_HOST && is_the_callbacks_path(&decoded_path(&url)) {
        return Err(Kind::OwnCallback);
    }
    let domain = registrable_domain(&host)?;
    // What the parse made of the address is held to the same grammar, so the platform is given
    // bytes that no component of it will encode again.
    if !in_rfc_3986(url.as_str().strip_prefix("https://").unwrap_or_default()) {
        return Err(Kind::BytesOutsideTheSet);
    }
    let path = shown_path(&url);
    Ok(ParsedLink {
        port: url.port(),
        url,
        host,
        domain,
        path,
    })
}

/// The path of `url` with each percent escape decoded once, as the platform reads the path of the
/// link it is given: an escaped letter and an escaped slash are the letter and the slash. The parse
/// has already removed dot segments, and every escape is whole, as the grammar's check asked.
fn decoded_path(url: &Url) -> Vec<u8> {
    let mut rest = url.path().as_bytes();
    let mut decoded = Vec::with_capacity(rest.len());
    while let Some((&byte, after)) = rest.split_first() {
        rest = after;
        if byte == b'%'
            && let Some((&[high, low], tail)) = rest.split_first_chunk::<2>()
            && let (Some(high), Some(low)) = (hex_value(high), hex_value(low))
        {
            decoded.push(high * 16 + low);
            rest = tail;
        } else {
            decoded.push(byte);
        }
    }
    decoded
}

/// Whether `decoded`, a path with its escapes decoded, is the callback's: the same bytes once the
/// slashes at its end are taken off. A slash that an escape wrote is one of them.
fn is_the_callbacks_path(decoded: &[u8]) -> bool {
    let mut path = decoded;
    while let Some(shorter) = path.strip_suffix(b"/") {
        path = shorter;
    }
    path == OWN_CALLBACK_PATH.as_bytes()
}

/// The value of one hexadecimal digit, in either case.
const fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Whether `rest`, the address after `https://`, is in RFC 3986's grammar: its authority, then its
/// path, query and fragment, each from the characters that component allows.
fn in_rfc_3986(rest: &str) -> bool {
    let (before_fragment, fragment) = match rest.split_once('#') {
        Some((before, fragment)) => (before, Some(fragment)),
        None => (rest, None),
    };
    let (before_query, query) = match before_fragment.split_once('?') {
        Some((before, query)) => (before, Some(query)),
        None => (before_fragment, None),
    };
    let (authority, path) = match before_query.find('/') {
        Some(at) => before_query.split_at(at),
        None => (before_query, ""),
    };
    let authority_is_whole = authority.bytes().all(|byte| {
        unreserved(byte) || sub_delim(byte) || matches!(byte, b':' | b'[' | b']' | b'%' | b'@')
    }) && percent_is_whole(authority);
    authority_is_whole
        && component(path, |byte| byte == b'/')
        && query.is_none_or(|query| component(query, |byte| matches!(byte, b'/' | b'?')))
        && fragment.is_none_or(|fragment| component(fragment, |byte| matches!(byte, b'/' | b'?')))
}

/// Whether every byte of `text` is a path character (`pchar` of RFC 3986) or one that `extra`
/// allows, and every percent sign starts two hexadecimal digits.
fn component(text: &str, extra: impl Fn(u8) -> bool) -> bool {
    text.bytes().all(|byte| {
        unreserved(byte) || sub_delim(byte) || matches!(byte, b':' | b'@' | b'%') || extra(byte)
    }) && percent_is_whole(text)
}

/// Whether every percent sign in `text` is followed by two hexadecimal digits.
fn percent_is_whole(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.iter().enumerate().all(|(at, byte)| {
        *byte != b'%'
            || bytes
                .get(at + 1..at + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
    })
}

const fn unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

const fn sub_delim(byte: u8) -> bool {
    matches!(
        byte,
        b'!' | b'$' | b'&' | b'\'' | b'(' | b')' | b'*' | b'+' | b',' | b';' | b'='
    )
}

/// Checks the labels of a host: no trailing dot; each label of letters, digits and hyphens, one to
/// 63 bytes; no punycode label.
fn check_labels(host: &str) -> Result<(), LinkRefusalKind> {
    use LinkRefusalKind as Kind;

    if host.ends_with('.') {
        return Err(Kind::TrailingDot);
    }
    if host.len() > MAX_HOST_BYTES {
        return Err(Kind::BadLabel);
    }
    for label in host.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty()
            || bytes.len() > MAX_LABEL_BYTES
            || !bytes
                .iter()
                .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        {
            return Err(Kind::BadLabel);
        }
        if bytes
            .get(..4)
            .is_some_and(|start| start.eq_ignore_ascii_case(b"xn--"))
        {
            return Err(Kind::Punycode);
        }
    }
    Ok(())
}

/// The span of `host` that is its registrable domain, under a suffix the compiled list knows,
/// private section included.
fn registrable_domain(host: &str) -> Result<Range<usize>, LinkRefusalKind> {
    let bytes = host.as_bytes();
    if !psl::suffix(bytes).is_some_and(|suffix| suffix.is_known()) {
        return Err(LinkRefusalKind::UnknownSuffix);
    }
    let domain = psl::domain(bytes).ok_or(LinkRefusalKind::NoRegistrableDomain)?;
    Ok(host.len() - domain.as_bytes().len()..host.len())
}

/// The path's shortened form: the first bytes of the path, cut before a percent escape that the cut
/// would split, and marked where it is cut or where a query or a fragment follows.
fn shown_path(url: &Url) -> String {
    let path = url.path();
    let mut shown = path.get(..PATH_SHOWN_BYTES).unwrap_or(path).to_owned();
    if let Some(at) = shown.rfind('%')
        && shown.len() - at < 3
        && shown.len() < path.len()
    {
        shown.truncate(at);
    }
    if shown.len() < path.len() || url.query().is_some() || url.fragment().is_some() {
        shown.push(CUT);
    }
    shown
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(address: &str) -> LinkRefusalKind {
        read_link(address).expect_err("the address is refused")
    }

    fn read(address: &str) -> ParsedLink {
        read_link(address).expect("the address is read")
    }

    /// Each rule has its own kind and an accepted control beside it, so a rule that is removed shows
    /// as another kind or as an accepted address.
    #[test]
    fn an_address_that_is_not_https_is_refused_by_its_scheme() {
        assert_eq!(kind("http://example.com/"), LinkRefusalKind::NotHttps);
        assert_eq!(kind("ftp://example.com/"), LinkRefusalKind::NotHttps);
        assert_eq!(kind("javascript:alert(1)"), LinkRefusalKind::NotHttps);
        assert_eq!(kind("example.com/a"), LinkRefusalKind::NotHttps);
        assert_eq!(read("https://example.com/").href(), "https://example.com/");
        assert_eq!(read("HTTPS://EXAMPLE.com/").href(), "https://example.com/");
    }

    #[test]
    fn a_byte_outside_the_set_of_rfc_3986_is_refused() {
        for address in [
            "https://example.com/a b",
            "https://example.com/a\\b",
            "https://example.com/a|b",
            "https://example.com/a^b",
            "https://example.com/a{b}",
            "https://example.com/a`b",
            "https://example.com/a\"b",
            "https://example.com/a<b>",
            "https://example.com/caf\u{e9}",
            "https://example.com/a\tb",
            "https://exa\u{202e}mple.com/",
            "https://example.com/?q=a[1]",
            "https://example.com/#a#b",
            "https://example.com/%",
            "https://example.com/%4",
            "https://example.com/%zz",
            "https://example.com/?%",
            "https://example.com\\.good.com/",
        ] {
            assert_eq!(
                kind(address),
                LinkRefusalKind::BytesOutsideTheSet,
                "{address}"
            );
        }
        for address in [
            "https://example.com/a%20b",
            "https://example.com/a-b_c.d~e!$&'()*+,;=:@/x?y=/?z#f/?g",
        ] {
            let parsed = read(address);
            assert!(
                parsed.href().starts_with("https://example.com/"),
                "{address}"
            );
        }
    }

    #[test]
    fn every_address_that_is_read_has_only_the_characters_of_rfc_3986() {
        for address in [
            "https://EXAMPLE.com:443/a/%2e/b#f",
            "https://example.com/a'b?c'd#e'f",
            "https://good.com%E3%80%82evil.com/",
            "https://example.com:8443/p?q=1&r=2#s",
            "https://example.com",
        ] {
            let parsed = read(address);
            let rest = parsed.href().strip_prefix("https://").expect("the scheme");
            assert!(in_rfc_3986(rest), "{address} gave {}", parsed.href());
        }
    }

    #[test]
    fn credentials_are_refused_in_every_spelling() {
        for address in [
            "https://user@example.com/",
            "https://user:secret@example.com/",
            "https://good.com@evil.com/",
            "https://@evil.com/",
            "https://:@evil.com/",
            "https://example.com@/",
        ] {
            assert_eq!(kind(address), LinkRefusalKind::Credentials, "{address}");
        }
        assert_eq!(
            read("https://example.com/a@b?c=d@e#f@g").host(),
            "example.com"
        );
    }

    #[test]
    fn a_label_is_letters_digits_and_hyphens_one_to_sixty_three_long() {
        let long = "a".repeat(64);
        let longest = "a".repeat(63);
        for address in [
            "https://a_b.example.com/".to_owned(),
            "https://a..example.com/".to_owned(),
            "https://.example.com/".to_owned(),
            "https://a;b.example.com/".to_owned(),
            format!("https://{long}.com/"),
        ] {
            assert_eq!(kind(&address), LinkRefusalKind::BadLabel, "{address}");
        }
        let kept = read(&format!("https://{longest}.com/"));
        assert_eq!(kept.host(), format!("{longest}.com"));
        assert_eq!(&kept.host()[kept.domain()], kept.host());
        assert_eq!(read("https://a-b.example.com/").host(), "a-b.example.com");
        assert_eq!(read("https://1a.example.com/").host(), "1a.example.com");
    }

    #[test]
    fn a_host_that_ends_in_a_dot_is_refused() {
        assert_eq!(kind("https://example.com./"), LinkRefusalKind::TrailingDot);
        assert_eq!(
            kind("https://example.com.:443/a"),
            LinkRefusalKind::TrailingDot
        );
        assert_eq!(read("https://example.com/").host(), "example.com");
    }

    #[test]
    fn an_ip_address_is_refused_in_every_spelling() {
        for address in [
            "https://127.0.0.1/",
            "https://0x7f.1/",
            "https://2130706433/",
            "https://1.1/",
            "https://[::1]/",
            "https://[2001:db8::1]:8443/",
            "https://0177.0.0.1/",
        ] {
            assert_eq!(kind(address), LinkRefusalKind::IpAddress, "{address}");
        }
    }

    #[test]
    fn a_punycode_label_is_refused() {
        for address in [
            "https://xn--80ak6aa92e.com/",
            "https://XN--80AK6AA92E.com/",
            "https://%78n--80ak6aa92e.com/",
            "https://www.xn--80ak6aa92e.com/",
        ] {
            assert_eq!(kind(address), LinkRefusalKind::Punycode, "{address}");
        }
        assert_eq!(read("https://xn-a.example.com/").host(), "xn-a.example.com");
    }

    #[test]
    fn a_suffix_that_the_list_does_not_know_is_refused() {
        for address in [
            "https://a.test/",
            "https://a.example/",
            "https://foo.localhost/",
            "https://localhost/",
            "https://printer.local/",
            "https://a.invalid/",
            "https://a.zzzzzz/",
        ] {
            assert_eq!(kind(address), LinkRefusalKind::UnknownSuffix, "{address}");
        }
        assert_eq!(read("https://a.com/").host(), "a.com");
    }

    #[test]
    fn a_host_that_is_a_suffix_has_no_registrable_domain() {
        for address in [
            "https://com/",
            "https://co.uk/",
            "https://github.io/",
            "https://blogspot.com/",
        ] {
            assert_eq!(
                kind(address),
                LinkRefusalKind::NoRegistrableDomain,
                "{address}"
            );
        }
        assert_eq!(read("https://example.co.uk/").host(), "example.co.uk");
    }

    #[test]
    fn a_tenant_of_a_hosting_domain_shows_as_its_own_domain() {
        for (address, domain) in [
            ("https://alice.github.io/", "alice.github.io"),
            ("https://bob.github.io/page", "bob.github.io"),
            ("https://www.alice.github.io/", "alice.github.io"),
            ("https://shop.blogspot.com/", "shop.blogspot.com"),
        ] {
            let parsed = read(address);
            assert_eq!(&parsed.host()[parsed.domain()], domain, "{address}");
        }
        let plain = read("https://www.example.co.uk/");
        assert_eq!(plain.domain(), 4..plain.host().len());
        assert_eq!(&plain.host()[plain.domain()], "example.co.uk");
    }

    #[test]
    fn the_applications_own_callback_address_is_refused() {
        for address in [
            "https://reach.kala.to/app/oauth/callback",
            "https://reach.kala.to/app/oauth/callback?code=x&state=y",
            "https://REACH.kala.to/app/oauth/callback#f",
            "https://reach.kala.to:443/app/oauth/callback#f",
            "https://reach.kala.to:8443/app/oauth/callback",
        ] {
            assert_eq!(kind(address), LinkRefusalKind::OwnCallback, "{address}");
        }
        assert_eq!(
            read("https://reach.kala.to/app/other").host(),
            "reach.kala.to"
        );
        assert_eq!(
            read("https://docs.kala.to/app/oauth/callback").host(),
            "docs.kala.to"
        );
    }

    /// The platform reads the path of a link with its escapes decoded, so an escaped letter, an
    /// escaped slash in either case, and a path that the parse brings back to the callback's are the
    /// callback.
    #[test]
    fn the_callback_address_is_refused_in_every_spelling_of_its_path() {
        for address in [
            "https://reach.kala.to/app/oauth/%63allback",
            "https://reach.kala.to/app/oauth/%63allback?code=x&state=y",
            "https://reach.kala.to/app/oauth/call%62ack",
            "https://reach.kala.to/%61pp/%6Fauth/callback",
            "https://reach.kala.to/app%2Foauth%2Fcallback",
            "https://reach.kala.to/app%2foauth%2fcallback",
            "https://reach.kala.to/app%2Foauth/%63allback",
            "https://reach.kala.to/app/oauth/./callback",
            "https://reach.kala.to/app/oauth/other/../callback",
        ] {
            assert_eq!(kind(address), LinkRefusalKind::OwnCallback, "{address}");
        }
    }

    /// Slashes at the end of the callback's path make no other path of it: the address is the
    /// callback in every spelling of the path and of the slashes.
    #[test]
    fn the_callback_address_is_refused_with_slashes_at_the_end_of_its_path() {
        for address in [
            "https://reach.kala.to/app/oauth/callback/",
            "https://reach.kala.to/app/oauth/callback//",
            "https://reach.kala.to/app/oauth/callback///?code=x&state=y",
            "https://reach.kala.to/app/oauth/callback/#f",
            "https://reach.kala.to:8443/app/oauth/callback/",
            "https://reach.kala.to/app/oauth/%63allback/",
            "https://reach.kala.to/app/oauth/callback%2F",
            "https://reach.kala.to/app/oauth/callback%2f%2F",
            "https://reach.kala.to/app/oauth/callback/%2F",
            "https://reach.kala.to/app%2Foauth%2Fcallback%2F",
            "https://reach.kala.to/app/oauth/./callback/",
        ] {
            assert_eq!(kind(address), LinkRefusalKind::OwnCallback, "{address}");
        }
    }

    /// Only the callback's own path is refused, with or without slashes at its end: a path that
    /// begins with the same letters, that goes on after them with other letters or with another
    /// segment, that differs in case, or that is escaped twice is another path, which the platform's
    /// filter does not claim, so the address is read as any other.
    #[test]
    fn a_path_that_is_not_the_callbacks_is_not_refused() {
        for address in [
            "https://reach.kala.to/app/oauth/callback-help",
            "https://reach.kala.to/app/oauth/callbacks",
            "https://reach.kala.to/app/oauth/callback/more",
            "https://reach.kala.to/app/oauth/callback/more/",
            "https://reach.kala.to/app/oauth/callback//more",
            "https://reach.kala.to/app/oauth/callback/%2Fmore",
            "https://reach.kala.to/app/oauth/callbacks/",
            "https://reach.kala.to/app/oauth/Callback",
            "https://reach.kala.to/app/oauth/%2563allback",
            "https://reach.kala.to/app/oauth",
            "https://reach.kala.to/app/oauth/",
            "https://reach.kala.to/app/oauth/%63allback-help",
            "https://reach.kala.to/app%2Foauth%2Fcallback%2Fmore",
        ] {
            assert_eq!(read(address).host(), "reach.kala.to", "{address}");
        }
    }

    /// What the page draws and what the platform is given come from the one parse: the spellings
    /// below read as the host and the address they mean, and the one that a browser would read
    /// differently from its text is refused.
    #[test]
    fn one_parse_gives_the_host_that_is_drawn_and_the_address_that_is_opened() {
        let wide_dot = read("https://good.com%E3%80%82evil.com/");
        assert_eq!(wide_dot.host(), "good.com.evil.com");
        assert_eq!(&wide_dot.host()[wide_dot.domain()], "evil.com");
        assert_eq!(wide_dot.href(), "https://good.com.evil.com/");
        assert_eq!(
            kind("https://evil.com\\.good.com/"),
            LinkRefusalKind::BytesOutsideTheSet
        );
        let spelled = read("https://EXAMPLE.com:443/a/%2e/b#f");
        assert_eq!(spelled.href(), "https://example.com/a/b#f");
        assert_eq!(spelled.host(), "example.com");
        assert_eq!(spelled.port(), None);
        assert_eq!(spelled.drawn(), "example.com/a/b\u{2026}");
    }

    #[test]
    fn a_port_other_than_the_default_is_drawn_with_the_host() {
        let parsed = read("https://example.com:8443/p");
        assert_eq!(parsed.port(), Some(8443));
        assert_eq!(parsed.drawn(), "example.com:8443/p");
        assert_eq!(read("https://example.com:443/p").drawn(), "example.com/p");
    }

    #[test]
    fn a_long_path_is_cut_at_a_whole_escape_and_marked() {
        let long = format!("https://example.com/{}", "a".repeat(200));
        let shown = read(&long).path().to_owned();
        assert_eq!(shown.chars().count(), PATH_SHOWN_BYTES + 1);
        assert!(shown.ends_with(CUT), "{shown}");
        // A cut inside a percent escape backs off to before the escape.
        let split = format!(
            "https://example.com/{}%41{}",
            "a".repeat(46),
            "b".repeat(20)
        );
        let backed = read(&split).path().to_owned();
        assert_eq!(backed, format!("/{}{CUT}", "a".repeat(46)));
        // A short path is whole; a query or a fragment after it is marked.
        assert_eq!(read("https://example.com/a/b").path(), "/a/b");
        assert_eq!(read("https://example.com/a/b?c=d").path(), "/a/b\u{2026}");
        assert_eq!(read("https://example.com/a/b#c").path(), "/a/b\u{2026}");
        assert_eq!(read("https://example.com").path(), "/");
    }

    #[test]
    fn a_parsed_address_never_prints_in_debug() {
        let parsed = read("https://secret-host.example.com/private-path?token=abc");
        let printed = format!("{parsed:?}");
        assert!(!printed.contains("secret-host"), "{printed}");
        assert!(!printed.contains("private-path"), "{printed}");
        assert!(!printed.contains("abc"), "{printed}");
    }
}
