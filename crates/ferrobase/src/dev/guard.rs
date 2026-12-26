//! The checks of a request to the dev server (spec 17, decision D29; spec 13 of 5e): a peer of the listener's list, a
//! `Host` of the listener's hosts with its port, no request of another site or origin, and no `Origin` but the dev
//! server's own; and the headers of each response. A file of `public/` and a file download answer as `serve` does
//! (G117): another site may load them, so they have no `Sec-Fetch-Site` check and no `Cross-Origin-Resource-Policy`.
use std::net::IpAddr;

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};

/// The host of the machine as the Android emulator sees it.
const EMULATOR_HOST: &str = "10.0.2.2";

/// What one listener accepts (spec 13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lists {
    /// The port of the listener.
    pub port: u16,
    /// The hosts of `Host` and `Origin`, lowercase, with no port: names, IPv4 literals, IPv6 literals in brackets.
    pub hosts: Vec<String>,
    /// `Some`: only these peer addresses pass (a LAN listener). `None`: only loopback peers pass, 127.0.0.0/8 and `::1`
    /// (the loopback listener; Review 14, item 4: the guard holds also with a wrong bind).
    pub peers: Option<Vec<IpAddr>>,
    /// True for the plain HTTP LAN listener, which serves phones only: no web `hello` and no web payload (review of
    /// Task 29). The device list guards it; the session secret does not stop a device that takes a listed address.
    /// Its TLS twin also serves a web client (a browser on a listed device, decision D4; ruling 1 into Task 33).
    pub phones_only: bool,
}

impl Lists {
    /// The loopback listener: `localhost`, `127.0.0.1`, `[::1]`, and `10.0.2.2` when `android` is true.
    #[must_use]
    pub fn loopback(port: u16, android: bool) -> Lists {
        let mut hosts = vec!["localhost".to_string(), "127.0.0.1".to_string(), "[::1]".to_string()];
        if android {
            hosts.push(EMULATOR_HOST.to_string());
        }
        Lists { port, hosts, peers: None, phones_only: false }
    }

    /// The origins that the sync upgrade accepts for this listener: `http://<host>:<port>` and `https://<host>:<port>`
    /// of each host.
    #[must_use]
    pub fn sync_origins(&self) -> Vec<String> {
        self.hosts.iter().flat_map(|host| ["http", "https"].map(|scheme| format!("{scheme}://{host}:{}", self.port))).collect()
    }

    /// Whether `peer` may connect: a loopback peer on a listener with no list; else a peer of the list. An IPv4-mapped
    /// IPv6 address (a dual-stack socket) is its IPv4 address, on both sides. The TLS listener applies it when it
    /// accepts a connection, before the handshake; [`check`] applies it to each request.
    #[must_use]
    pub fn admits(&self, peer: IpAddr) -> bool {
        match &self.peers {
            None => peer.to_canonical().is_loopback(),
            Some(peers) => peers.iter().any(|listed| listed.to_canonical() == peer.to_canonical()),
        }
    }

    /// Whether `host` (as an authority: a host and an optional port) names this listener: one of its hosts, in any
    /// case, and its port (`default` when there is no port).
    fn names(&self, authority: &str, default: u16) -> bool {
        // A user, path, query or fragment part would hide the real host of an authority.
        if authority.contains(['/', '@', '?', '#', '\\']) {
            return false;
        }
        let (host, rest) = match authority.strip_prefix('[') {
            Some(inner) => match inner.split_once(']') {
                Some((host, rest)) => (format!("[{host}]"), rest),
                None => return false,
            },
            None => match authority.find(':') {
                Some(index) => (authority[..index].to_string(), &authority[index..]),
                None => (authority.to_string(), ""),
            },
        };
        let port = if rest.is_empty() {
            Some(default)
        } else {
            // Digits with no sign and no leading zero, as a browser writes a port.
            rest.strip_prefix(':').and_then(|digits| digits.parse::<u16>().ok().filter(|port| port.to_string() == digits))
        };
        let host = host.to_ascii_lowercase();
        port == Some(self.port) && self.hosts.contains(&host)
    }

    /// Whether `origin` is an origin of this listener: `http` or `https` (in lower case, as a browser writes it), then a
    /// host of the list with the listener's port. The route router of the listener uses it too, for a browser start of a
    /// session (checklist 7).
    pub(crate) fn origin(&self, origin: &str) -> bool {
        if let Some(authority) = origin.strip_prefix("http://") {
            self.names(authority, 80)
        } else if let Some(authority) = origin.strip_prefix("https://") {
            self.names(authority, 443)
        } else {
            false
        }
    }
}

/// The origin list of the sync hub of a session (Task 17 of 5e): the sync hub has one list for all listeners, so it
/// gets the union of [`Lists::sync_origins`] of each listener, in the order of the listeners, each origin one time.
/// The guard of each listener runs before the hub and applies the list of its own listener, also to `/ws`.
#[must_use]
pub fn sync_origins_of(listeners: &[Lists]) -> Vec<String> {
    let mut origins: Vec<String> = Vec::new();
    for origin in listeners.iter().flat_map(Lists::sync_origins) {
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    origins
}

/// 403 for a peer that is not in the list of a LAN listener (first, before the headers are read), for a `Host` that is
/// not a host of the listener with its port (no port is port 80), for a `Sec-Fetch-Site` with a token that is not
/// `same-origin` or `none`, and for an `Origin` that is not the dev server's own: `http` or `https`, a host of the
/// listener and its port. The same rule for the dev socket and for each HTTP request (rulings of the reviews of Tasks
/// 19 and 20 of 5d). A page of another site or of another local port sends no `Origin` when it includes a file with no
/// CORS (a `<script>`), but a browser that sends `Sec-Fetch-Site` names it `cross-site` or `same-site`. A request with
/// no `Origin` and no `Sec-Fetch-Site` passes (a tool, an old browser, a phone); [`protect`] keeps the bytes of a
/// response from a page of another origin in a browser.
///
/// # Errors
///
/// `StatusCode::FORBIDDEN`.
pub fn check(headers: &HeaderMap, lists: &Lists, peer: IpAddr) -> Result<(), StatusCode> {
    check_with(headers, lists, peer, true)
}

/// [`check`] with no `Sec-Fetch-Site` step, for a path that answers as `serve` does (G117): a file of `public/`, and a
/// download or a thumbnail of `/api/files/` ([`is_file_route`]). Another site may load them, as from `serve`. A file
/// route admits a signed URL, a bearer or a public file, never a cookie, so a page of another site cannot read a file
/// of the signed-in developer. The peer, `Host` and `Origin` checks stay.
///
/// # Errors
///
/// `StatusCode::FORBIDDEN`.
pub fn check_open(headers: &HeaderMap, lists: &Lists, peer: IpAddr) -> Result<(), StatusCode> {
    check_with(headers, lists, peer, false)
}

fn check_with(headers: &HeaderMap, lists: &Lists, peer: IpAddr, sites: bool) -> Result<(), StatusCode> {
    if !lists.admits(peer) {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut hosts = headers.get_all(header::HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (Some(host), None) => host.to_str().map_err(|_| StatusCode::FORBIDDEN)?,
        _ => return Err(StatusCode::FORBIDDEN),
    };
    if !lists.names(host, 80) {
        return Err(StatusCode::FORBIDDEN);
    }
    let other_site = sites
        && headers.get_all("sec-fetch-site").iter().any(|value| {
            !value.to_str().is_ok_and(|value| {
                value.split(',').all(|token| ["same-origin", "none"].iter().any(|allowed| token.trim().eq_ignore_ascii_case(allowed)))
            })
        });
    if other_site {
        return Err(StatusCode::FORBIDDEN);
    }
    let foreign_origin = headers.get_all(header::ORIGIN).iter().any(|value| !value.to_str().is_ok_and(|origin| lists.origin(origin)));
    if foreign_origin {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}

/// The headers that each response of the dev server has (spec 17, rule 5): `Cross-Origin-Resource-Policy: same-origin`,
/// so that a browser gives no page of another origin the bytes of a file that it includes with no CORS (a `<script>`
/// of a chunk), and `X-Content-Type-Options: nosniff`.
pub fn protect(headers: &mut HeaderMap) {
    headers.insert(header::HeaderName::from_static("cross-origin-resource-policy"), HeaderValue::from_static("same-origin"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
}

/// The headers of a file of `public/` from the site (G117): those of [`protect_open`], and for an HTML file the frame
/// headers of `serve` (`X-Frame-Options: DENY`, `Content-Security-Policy: frame-ancestors 'none'`), so that a page of
/// another site cannot frame it. A frame header that the answer has already stays as it is.
pub fn protect_public(headers: &mut HeaderMap) {
    protect_open(headers);
    let html = headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.trim_start().to_ascii_lowercase().starts_with("text/html"));
    if html {
        headers.entry(header::X_FRAME_OPTIONS).or_insert(HeaderValue::from_static("DENY"));
        headers.entry(header::CONTENT_SECURITY_POLICY).or_insert(HeaderValue::from_static("frame-ancestors 'none'"));
    }
}

/// The mark of a response of the site with a file of `public/` (G117): the layer gives it the headers of
/// [`protect_public`].
#[derive(Debug, Clone, Copy)]
pub struct PublicFile;

/// The headers of an answer that another site may load (G117), as `serve` answers: `X-Content-Type-Options: nosniff`
/// and no `Cross-Origin-Resource-Policy` (the site's `respond` inserts one). Each other header stays: a file download
/// keeps its own policy (`sandbox; default-src 'none'`).
pub fn protect_open(headers: &mut HeaderMap) {
    headers.remove("cross-origin-resource-policy");
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
}

/// True for GET or HEAD of a download, `/api/files/{id}`, or of a thumbnail, `/api/files/{id}/thumb/{size}` (the
/// routes of `files_http::router`). `sign` and `limits` are no id: they keep both checks.
#[must_use]
pub fn is_file_route(method: &Method, path: &str) -> bool {
    if method != Method::GET && method != Method::HEAD {
        return false;
    }
    let Some(rest) = path.strip_prefix("/api/files/") else {
        return false;
    };
    let mut parts = rest.split('/');
    let id = parts.next().unwrap_or_default();
    if id.is_empty() || id == "sign" || id == "limits" {
        return false;
    }
    match (parts.next(), parts.next(), parts.next()) {
        (None, _, _) => true,
        (Some("thumb"), Some(size), None) => !size.is_empty(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};

    use super::*;

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.append(name.clone(), HeaderValue::from_str(value).unwrap());
        }
        map
    }

    fn with_host(host: &str) -> HeaderMap {
        headers(&[(header::HOST, host)])
    }

    /// The port of the listener in these tests.
    const PORT: u16 = 4320;

    /// The peer of a connection on the loopback listener.
    const LOOPBACK: IpAddr = IpAddr::V4(std::net::Ipv4Addr::LOCALHOST);

    /// The check of the loopback listener on `port` (no `--native android`), for a loopback peer: the rules of 5d.
    fn local(headers: &HeaderMap, port: u16) -> Result<(), StatusCode> {
        check(headers, &Lists::loopback(port, false), LOOPBACK)
    }

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    /// Spec 13: `10.0.2.2` (the host as the Android emulator sees it) is a `Host` and an `Origin` host of the loopback
    /// listener only with `--native android`, and only with the listener's port. A name or an address that only holds
    /// it is refused.
    #[test]
    fn the_emulator_host_is_only_for_android_on_loopback() {
        let android = Lists::loopback(PORT, true);
        let web = Lists::loopback(PORT, false);
        let emulator = with_host("10.0.2.2:4320");
        assert_eq!(check(&emulator, &android, LOOPBACK), Ok(()));
        assert_eq!(check(&emulator, &web, LOOPBACK), Err(StatusCode::FORBIDDEN));
        let origin = headers(&[(header::HOST, "localhost:4320"), (header::ORIGIN, "http://10.0.2.2:4320")]);
        assert_eq!(check(&origin, &android, LOOPBACK), Ok(()));
        assert_eq!(check(&origin, &web, LOOPBACK), Err(StatusCode::FORBIDDEN));
        for host in ["10.0.2.2:1", "10.0.2.20:4320", "x.10.0.2.2:4320", "10.0.2.2", "10.0.2.2.:4320", "010.0.2.2:4320"] {
            assert_eq!(check(&with_host(host), &android, LOOPBACK), Err(StatusCode::FORBIDDEN), "{host}");
        }
        for origin in ["http://10.0.2.2:1", "http://10.0.2.20:4320", "http://x.10.0.2.2:4320", "ftp://10.0.2.2:4320"] {
            let map = headers(&[(header::HOST, "10.0.2.2:4320"), (header::ORIGIN, origin)]);
            assert_eq!(check(&map, &android, LOOPBACK), Err(StatusCode::FORBIDDEN), "{origin}");
        }
        // The other hosts of the loopback listener stay with `--native android`.
        assert_eq!(check(&with_host("localhost:4320"), &android, LOOPBACK), Ok(()));
        assert_eq!(check(&with_host("[::1]:4320"), &android, LOOPBACK), Ok(()));
    }

    /// The lists of a LAN listener (spec 13).
    fn lan() -> Lists {
        Lists { port: PORT, hosts: vec!["192.168.1.2".into()], peers: Some(vec![ip("192.168.1.7"), ip("fd00::7")]), phones_only: true }
    }

    /// Spec 13: on a LAN listener the peer must be in the `--device` list, before any other check; then the checks of
    /// the headers with the listener's own hosts.
    #[test]
    fn a_listener_with_a_peer_list_refuses_other_peers_first() {
        let lists = lan();
        let good = with_host("192.168.1.2:4320");
        for peer in ["192.168.1.8", "127.0.0.1", "::1", "fd00::8", "10.0.2.2"] {
            assert_eq!(check(&good, &lists, ip(peer)), Err(StatusCode::FORBIDDEN), "peer {peer}");
        }
        // A request with no Host from a peer of the list is still refused; a peer outside the list is refused also with
        // the headers of a browser on the listener's own origin.
        let browser = headers(&[(header::HOST, "192.168.1.2:4320"), (header::ORIGIN, "http://192.168.1.2:4320")]);
        assert_eq!(check(&browser, &lists, ip("192.168.1.9")), Err(StatusCode::FORBIDDEN));
        for host in ["localhost:4320", "127.0.0.1:4320", "192.168.1.2:1", "192.168.1.7:4320", "evil.example:4320"] {
            assert_eq!(check(&with_host(host), &lists, ip("192.168.1.7")), Err(StatusCode::FORBIDDEN), "{host}");
        }
        assert_eq!(check(&HeaderMap::new(), &lists, ip("192.168.1.7")), Err(StatusCode::FORBIDDEN));
        assert_eq!(check(&good, &lists, ip("192.168.1.7")), Ok(()));
        assert_eq!(check(&good, &lists, ip("fd00::7")), Ok(()));
        assert_eq!(check(&browser, &lists, ip("192.168.1.7")), Ok(()));
        let foreign = headers(&[(header::HOST, "192.168.1.2:4320"), (header::ORIGIN, "http://localhost:4320")]);
        assert_eq!(check(&foreign, &lists, ip("192.168.1.7")), Err(StatusCode::FORBIDDEN));
        let site = headers(&[(header::HOST, "192.168.1.2:4320"), (header::HeaderName::from_static("sec-fetch-site"), "cross-site")]);
        assert_eq!(check(&site, &lists, ip("192.168.1.7")), Err(StatusCode::FORBIDDEN));
    }

    /// S2: a request of a listed peer to a LAN listener names the LAN address and the port of the listener in `Host`,
    /// and in `Origin`. The loopback names, the emulator host, another name and no `Host` are refused.
    #[test]
    fn the_lan_host_must_be_the_lan_address() {
        let lists = lan();
        let peer = ip("192.168.1.7");
        assert_eq!(check(&with_host("192.168.1.2:4320"), &lists, peer), Ok(()));
        for host in
            ["localhost:4320", "127.0.0.1:4320", "[::1]:4320", "10.0.2.2:4320", "evil.example:4320", "192.168.1.2:4321", "192.168.1.2"]
        {
            assert_eq!(check(&with_host(host), &lists, peer), Err(StatusCode::FORBIDDEN), "Host: {host}");
        }
        assert_eq!(check(&HeaderMap::new(), &lists, peer), Err(StatusCode::FORBIDDEN), "no Host");
        for origin in ["http://localhost:4320", "http://10.0.2.2:4320", "http://evil.example:4320", "http://192.168.1.2:4321"] {
            let map = headers(&[(header::HOST, "192.168.1.2:4320"), (header::ORIGIN, origin)]);
            assert_eq!(check(&map, &lists, peer), Err(StatusCode::FORBIDDEN), "Origin: {origin}");
        }
        // An IPv6 LAN address is a host in brackets.
        let v6 = Lists { port: PORT, hosts: vec!["[fd00::2]".into()], peers: Some(vec![ip("fd00::7")]), phones_only: true };
        assert_eq!(check(&with_host("[fd00::2]:4320"), &v6, ip("fd00::7")), Ok(()));
        assert_eq!(check(&with_host("[fd00::3]:4320"), &v6, ip("fd00::7")), Err(StatusCode::FORBIDDEN));
    }

    /// A dual-stack socket gives an IPv4 peer as an IPv4-mapped IPv6 address: it is the listed IPv4 address.
    #[test]
    fn an_ipv4_mapped_peer_is_compared_as_ipv4() {
        let lists = lan();
        let good = with_host("192.168.1.2:4320");
        assert_eq!(check(&good, &lists, ip("::ffff:192.168.1.7")), Ok(()));
        assert_eq!(check(&good, &lists, ip("::ffff:192.168.1.8")), Err(StatusCode::FORBIDDEN));
        // A listed mapped address is the IPv4 address too.
        let mapped = Lists { peers: Some(vec![ip("::ffff:192.168.1.7")]), ..lan() };
        assert_eq!(check(&good, &mapped, ip("192.168.1.7")), Ok(()));
        // An IPv4-compatible address (`::c0a8:107`) is no IPv4 address.
        assert_eq!(check(&good, &lists, ip("::192.168.1.7")), Err(StatusCode::FORBIDDEN));
    }

    /// Spec 13: the sync upgrade of `dev` accepts the origins of the listener's lists, both schemes, with its port.
    #[test]
    fn the_sync_origins_of_a_listener() {
        assert_eq!(
            Lists::loopback(PORT, false).sync_origins(),
            [
                "http://localhost:4320",
                "https://localhost:4320",
                "http://127.0.0.1:4320",
                "https://127.0.0.1:4320",
                "http://[::1]:4320",
                "https://[::1]:4320",
            ]
        );
        let android = Lists::loopback(PORT, true).sync_origins();
        assert_eq!(&android[6..], ["http://10.0.2.2:4320", "https://10.0.2.2:4320"]);
        assert_eq!(lan().sync_origins(), ["http://192.168.1.2:4320", "https://192.168.1.2:4320"]);
        // Each origin passes the guard of its own listener.
        for origin in Lists::loopback(PORT, true).sync_origins() {
            let map = headers(&[(header::HOST, "localhost:4320"), (header::ORIGIN, &origin)]);
            assert_eq!(check(&map, &Lists::loopback(PORT, true), LOOPBACK), Ok(()), "{origin}");
        }
    }

    /// Task 17: the sync hub gets the union of the sync origins of the listeners, each origin one time.
    #[test]
    fn the_sync_origins_of_a_session_are_the_union_of_its_listeners() {
        let loopback = Lists::loopback(PORT, true);
        assert_eq!(sync_origins_of(std::slice::from_ref(&loopback)), loopback.sync_origins());
        let mut expected = loopback.sync_origins();
        expected.extend(lan().sync_origins());
        assert_eq!(sync_origins_of(&[loopback.clone(), lan(), loopback.clone()]), expected);
        assert_eq!(sync_origins_of(&[]), Vec::<String>::new());
    }

    /// The hosts of the loopback listener (spec 13).
    #[test]
    fn the_loopback_lists() {
        assert_eq!(
            Lists::loopback(PORT, false),
            Lists { port: PORT, hosts: vec!["localhost".into(), "127.0.0.1".into(), "[::1]".into()], peers: None, phones_only: false }
        );
        assert_eq!(Lists::loopback(PORT, true).hosts, ["localhost", "127.0.0.1", "[::1]", "10.0.2.2"]);
    }

    /// Review 14, item 4: the loopback listener lets in only loopback peers (127.0.0.0/8, `::1`, and their IPv4-mapped
    /// forms), so the guard holds also when the listener is bound to another address by mistake.
    #[test]
    fn the_loopback_listener_lets_in_only_loopback_peers() {
        let map = headers(&[(header::HOST, "localhost:4320")]);
        for peer in ["127.0.0.1", "127.8.9.10", "::1", "::ffff:127.0.0.1"] {
            assert_eq!(check(&map, &Lists::loopback(PORT, false), ip(peer)), Ok(()), "{peer}");
        }
        for peer in ["192.168.1.7", "10.0.2.2", "fd00::7", "0.0.0.0", "::"] {
            assert_eq!(check(&map, &Lists::loopback(PORT, true), ip(peer)), Err(StatusCode::FORBIDDEN), "{peer}");
        }
    }

    #[test]
    fn the_host_must_be_local() {
        for host in ["localhost:4320", "LOCALHOST:4320", "127.0.0.1:4320", "[::1]:4320"] {
            assert_eq!(local(&with_host(host), PORT), Ok(()), "{host}");
        }
        // Review of Task 20 (item 7): the port of the Host is the listener's; no port is the port 80 of `http`.
        for host in ["localhost", "127.0.0.1", "[::1]", "localhost:80", "[::1]:80"] {
            assert_eq!(local(&with_host(host), 80), Ok(()), "{host} on port 80");
        }
        let refused = [
            "localhost",
            "[::1]",
            "LOCALHOST:1",
            "127.0.0.1:8080",
            "[::1]:8080",
            "localhost:99999999999999999999",
            "[::1]:04320",
            "localhost:04320",
            "localhost:+4320",
            "localhost.evil.com",
            "evil.com:8080",
            "127.0.0.1.nip.io",
            "127.0.0.2",
            "[::2]",
            "localhost:",
            "localhost:80a",
            "",
            "localhost/x",
            "user@localhost",
            "localhost?x",
            "localhost#x",
        ];
        for host in refused {
            assert_eq!(local(&with_host(host), PORT), Err(StatusCode::FORBIDDEN), "{host:?}");
        }
        assert_eq!(local(&HeaderMap::new(), PORT), Err(StatusCode::FORBIDDEN), "no Host");
        let two = headers(&[(header::HOST, "localhost:4320"), (header::HOST, "localhost:4320")]);
        assert_eq!(local(&two, PORT), Err(StatusCode::FORBIDDEN), "two Host headers");
    }

    /// Review of Task 20 (item 1, security ruling): only a request of the page itself (`same-origin`) or one that the
    /// developer made (`none`) passes, or a request with no `Sec-Fetch-Site` (a tool, an old browser). A `<script>` of a
    /// page of another local port is `same-site` with no `Origin` (a port does not make a site).
    #[test]
    fn only_a_same_origin_or_a_direct_request_passes_the_fetch_site_check() {
        let site = header::HeaderName::from_static("sec-fetch-site");
        let refused = [
            "cross-site",
            "Cross-Site",
            " cross-site ",
            "cross-site, same-origin",
            "cross-site\t",
            "same-site",
            "bogus",
            "",
            "none, same-site",
        ];
        for value in refused {
            let map = headers(&[(header::HOST, "localhost:4320"), (site.clone(), value)]);
            assert_eq!(local(&map, PORT), Err(StatusCode::FORBIDDEN), "{value:?}");
        }
        for value in ["same-origin", "none", "Same-Origin", " none ", "same-origin, none"] {
            assert_eq!(local(&headers(&[(header::HOST, "localhost:4320"), (site.clone(), value)]), PORT), Ok(()), "{value:?}");
        }
        let two = headers(&[(header::HOST, "localhost:4320"), (site.clone(), "same-origin"), (site.clone(), "same-site")]);
        assert_eq!(local(&two, PORT), Err(StatusCode::FORBIDDEN), "two values");
        assert_eq!(local(&with_host("localhost:4320"), PORT), Ok(()), "no Sec-Fetch-Site");
        // The probes of the review: a script include of a page of another local port, and of an old browser.
        let include = headers(&[
            (header::HOST, "localhost:4320"),
            (site.clone(), "same-site"),
            (header::HeaderName::from_static("sec-fetch-mode"), "no-cors"),
            (header::HeaderName::from_static("sec-fetch-dest"), "script"),
        ]);
        assert_eq!(local(&include, PORT), Err(StatusCode::FORBIDDEN), "a script of another local port");
        // A browser with no Sec-Fetch-* passes the check; `Cross-Origin-Resource-Policy` keeps the bytes from the page.
        let old = headers(&[(header::HOST, "localhost:4320"), (header::REFERER, "http://evil.com/")]);
        assert_eq!(local(&old, PORT), Ok(()), "an old browser");
    }

    /// Review of Task 20 (item 1): each dev response keeps its bytes from a page of another origin.
    #[test]
    fn protect_adds_the_resource_policy_and_nosniff() {
        let mut map = headers(&[(header::CACHE_CONTROL, "no-store"), (header::X_CONTENT_TYPE_OPTIONS, "x")]);
        protect(&mut map);
        assert_eq!(map.get_all("cross-origin-resource-policy").iter().collect::<Vec<_>>(), ["same-origin"]);
        assert_eq!(map.get_all(header::X_CONTENT_TYPE_OPTIONS).iter().collect::<Vec<_>>(), ["nosniff"]);
        assert_eq!(map.get(header::CACHE_CONTROL).map(HeaderValue::as_bytes), Some(&b"no-store"[..]));
    }

    /// G117: a file of `public/` and a file download answer as `serve` does. `check_open` skips only the
    /// `Sec-Fetch-Site` step: the peer, the `Host` and the `Origin` checks stay.
    #[test]
    fn check_open_skips_only_the_sec_fetch_site_check() {
        let site = header::HeaderName::from_static("sec-fetch-site");
        let lists = Lists::loopback(PORT, false);
        for value in ["cross-site", "same-site"] {
            let map = headers(&[(header::HOST, "localhost:4320"), (site.clone(), value)]);
            assert_eq!(check_open(&map, &lists, LOOPBACK), Ok(()), "{value}");
            assert_eq!(check(&map, &lists, LOOPBACK), Err(StatusCode::FORBIDDEN), "check with {value}");
        }
        let origin = headers(&[(header::HOST, "localhost:4320"), (header::ORIGIN, "http://evil.com")]);
        assert_eq!(check_open(&origin, &lists, LOOPBACK), Err(StatusCode::FORBIDDEN), "a foreign Origin");
        assert_eq!(check_open(&with_host("evil.com:4320"), &lists, LOOPBACK), Err(StatusCode::FORBIDDEN), "a foreign Host");
        assert_eq!(check_open(&HeaderMap::new(), &lists, LOOPBACK), Err(StatusCode::FORBIDDEN), "no Host");
        let good = with_host("192.168.1.2:4320");
        assert_eq!(check_open(&good, &lan(), ip("192.168.1.8")), Err(StatusCode::FORBIDDEN), "a peer outside the list");
        assert_eq!(check_open(&good, &lan(), ip("192.168.1.7")), Ok(()), "a listed peer");
    }

    /// G117: an open answer has no `Cross-Origin-Resource-Policy` (`respond` of the site inserts it) and keeps `nosniff`.
    #[test]
    fn protect_open_removes_the_resource_policy() {
        let mut map = headers(&[(header::CACHE_CONTROL, "no-store")]);
        protect(&mut map);
        protect_open(&mut map);
        assert!(map.get("cross-origin-resource-policy").is_none(), "{map:?}");
        assert_eq!(map.get_all(header::X_CONTENT_TYPE_OPTIONS).iter().collect::<Vec<_>>(), ["nosniff"]);
        assert_eq!(map.get(header::CACHE_CONTROL).map(HeaderValue::as_bytes), Some(&b"no-store"[..]));
        assert!(map.get(header::X_FRAME_OPTIONS).is_none(), "no frame headers on a file that is not HTML");
        // Review I3: a file download of the type `text/html` keeps its sandbox policy and gets no frame header.
        let mut download =
            headers(&[(header::CONTENT_TYPE, "text/html"), (header::CONTENT_SECURITY_POLICY, "sandbox; default-src 'none'")]);
        protect_open(&mut download);
        assert_eq!(
            download.get_all(header::CONTENT_SECURITY_POLICY).iter().collect::<Vec<_>>(),
            ["sandbox; default-src 'none'"],
            "{download:?}"
        );
        assert!(download.get(header::X_FRAME_OPTIONS).is_none(), "{download:?}");
    }

    /// G117: an HTML file of `public/` gets the frame headers of `serve`; a policy that the answer has stays as it is.
    #[test]
    fn protect_public_gives_html_the_frame_headers_and_keeps_a_policy() {
        let mut html = headers(&[(header::CONTENT_TYPE, "Text/HTML; charset=utf-8")]);
        protect(&mut html);
        protect_public(&mut html);
        assert!(html.get("cross-origin-resource-policy").is_none(), "{html:?}");
        assert_eq!(html.get(header::X_FRAME_OPTIONS).map(HeaderValue::as_bytes), Some(&b"DENY"[..]));
        assert_eq!(html.get(header::CONTENT_SECURITY_POLICY).map(HeaderValue::as_bytes), Some(&b"frame-ancestors 'none'"[..]));
        let mut text = headers(&[(header::CONTENT_TYPE, "text/plain")]);
        protect_public(&mut text);
        assert!(text.get(header::X_FRAME_OPTIONS).is_none() && text.get(header::CONTENT_SECURITY_POLICY).is_none(), "{text:?}");
        let mut kept = headers(&[(header::CONTENT_TYPE, "text/html"), (header::CONTENT_SECURITY_POLICY, "sandbox")]);
        protect_public(&mut kept);
        assert_eq!(kept.get_all(header::CONTENT_SECURITY_POLICY).iter().collect::<Vec<_>>(), ["sandbox"], "{kept:?}");
        assert_eq!(kept.get(header::X_FRAME_OPTIONS).map(HeaderValue::as_bytes), Some(&b"DENY"[..]));
    }

    /// G117: only GET or HEAD of a download or a thumbnail is a file route. `/api/files/limits` has the shape of a
    /// download path and stays guarded.
    #[test]
    fn only_download_and_thumb_are_file_routes() {
        for (method, path) in
            [(Method::GET, "/api/files/abc"), (Method::HEAD, "/api/files/abc"), (Method::GET, "/api/files/abc/thumb/100x100")]
        {
            assert!(is_file_route(&method, path), "{method} {path}");
        }
        let guarded = [
            (Method::GET, "/api/files/limits"),
            (Method::POST, "/api/files/sign"),
            (Method::GET, "/api/files/sign"),
            (Method::POST, "/api/files"),
            (Method::GET, "/api/files"),
            (Method::GET, "/api/files/"),
            (Method::GET, "/api/files/a/b"),
            (Method::GET, "/api/files/a/thumb"),
            (Method::GET, "/api/files/a/thumb/"),
            (Method::GET, "/api/files/a/thumb/1/x"),
            (Method::GET, "/api/files//thumb/1"),
            (Method::GET, "/api/files/limits/thumb/1"),
            (Method::DELETE, "/api/files/abc"),
            (Method::POST, "/api/files/abc/thumb/100x100"),
            (Method::GET, "/assets/entry.js"),
            (Method::GET, "/api/filesx/abc"),
        ];
        for (method, path) in guarded {
            assert!(!is_file_route(&method, path), "{method} {path}");
        }
    }

    /// Review of Task 19 (security ruling): an `Origin` is refused on every request (the dev socket and each HTTP
    /// request) unless it is local and has the listener's port. A request with no `Origin` passes (a browser sends
    /// none for a top-level GET of its own; a tool sends none).
    #[test]
    fn an_origin_must_be_local_with_the_listeners_port_on_every_request() {
        let refused = [
            "http://evil.com:8080",
            "http://localhost.evil.com",
            "null",
            "",
            "file://",
            "file:///Users/x/a.html",
            "chrome-extension://abcdef",
            "moz-extension://x",
            "safari-web-extension://x",
            "http://192.168.1.5:4320",
            "http://0.0.0.0:4320",
            "http://localhost.",
            "http://localhost:4320/path",
            "http://user@localhost",
            "http://localhost@evil.com",
            "http://localhost:4320@evil.com",
            "http://localhost:4320 ",
            // Local, with another port: another local server's page.
            "http://localhost:3000",
            "http://127.0.0.1:9999",
            "http://[::1]",
            "https://localhost",
            "http://localhost:04320",
            // A browser writes the scheme in lower case.
            "HTTP://LOCALHOST:4320",
        ];
        for origin in refused {
            let map = headers(&[(header::HOST, "localhost:4320"), (header::ORIGIN, origin)]);
            assert_eq!(local(&map, PORT), Err(StatusCode::FORBIDDEN), "{origin:?}");
        }
        for origin in
            ["http://localhost:4320", "http://127.0.0.1:4320", "http://[::1]:4320", "https://localhost:4320", "http://LOCALHOST:4320"]
        {
            let map = headers(&[(header::HOST, "localhost:4320"), (header::ORIGIN, origin)]);
            assert_eq!(local(&map, PORT), Ok(()), "{origin:?}");
        }
        // The default port of the scheme.
        let map = headers(&[(header::HOST, "localhost"), (header::ORIGIN, "http://localhost")]);
        assert_eq!(local(&map, 80), Ok(()));
        assert_eq!(local(&with_host("localhost:4320"), PORT), Ok(()), "no Origin");
        let two =
            headers(&[(header::HOST, "localhost:4320"), (header::ORIGIN, "http://localhost:4320"), (header::ORIGIN, "http://evil.com")]);
        assert_eq!(local(&two, PORT), Err(StatusCode::FORBIDDEN));
    }

    /// The Host forms of the review of Task 19: each is refused but the local names with a port.
    #[test]
    fn the_host_forms_of_the_review_are_refused() {
        let refused: &[&[u8]] = &[
            b"localhost.",
            b"LOCALHOST.",
            b"127.0.0.1.",
            b"[::ffff:127.0.0.1]",
            b"[0:0:0:0:0:0:0:1]",
            b"[::1%25lo]",
            b"127.1",
            b"2130706433",
            b"0x7f.0.0.1",
            b"localhost:4320:80",
            b"[::1]x",
            b"[::1]:",
            b" localhost",
            b"localhost ",
            b"localhost\t",
            b"[::1",
            b"::1",
            b"localhost\\evil.com",
            b"evil.com",
            b"attacker.example:4320",
            b"localhost%2eevil.com",
            b"l\xc3\xb6calhost",
            b"0.0.0.0:4320",
            b"192.168.1.5:4320",
        ];
        for host in refused {
            let mut map = HeaderMap::new();
            map.append(header::HOST, HeaderValue::from_bytes(host).unwrap());
            assert_eq!(local(&map, PORT), Err(StatusCode::FORBIDDEN), "{:?}", String::from_utf8_lossy(host));
        }
        for host in ["LocalHost:4320", "[::1]:4320"] {
            assert_eq!(local(&with_host(host), PORT), Ok(()), "{host}");
        }
    }
}
