//! The checks of a request to the dev server (spec 17, decision D29): a local `Host` with the listener's port, no
//! request of another site or origin, and no `Origin` but the dev server's own; and the headers of each response.
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use ferrobase_sync::server::origin_allowed;

/// 403 for a `Host` that is not `localhost`, `127.0.0.1` or `[::1]` with the listener's `port` (no port is port 80),
/// for a `Sec-Fetch-Site` with a token that is not `same-origin` or `none`, and for an `Origin` that is not the dev
/// server's own: a local name with the listener's `port`. The same rule for the dev socket and for each HTTP request
/// (rulings of the reviews of Tasks 19 and 20). A page of another site or of another local port sends no `Origin`
/// when it includes a file with no CORS (a `<script>`), but a browser that sends `Sec-Fetch-Site` names it
/// `cross-site` or `same-site`. A request with no `Origin` and no `Sec-Fetch-Site` passes (a tool, an old browser);
/// [`protect`] keeps the bytes of a response from a page of another origin in a browser.
///
/// # Errors
///
/// `StatusCode::FORBIDDEN`.
pub fn check(headers: &HeaderMap, port: u16) -> Result<(), StatusCode> {
    let mut hosts = headers.get_all(header::HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (Some(host), None) => host.to_str().map_err(|_| StatusCode::FORBIDDEN)?,
        _ => return Err(StatusCode::FORBIDDEN),
    };
    // `origin_allowed` parses an origin: a host with a path, user or query part would hide its real host there.
    let as_origin = format!("http://{host}");
    if host.contains(['/', '@', '?', '#']) || !origin_allowed(&as_origin) || origin_port(&as_origin) != Some(port) {
        return Err(StatusCode::FORBIDDEN);
    }
    let other_site = headers.get_all("sec-fetch-site").iter().any(|value| {
        !value.to_str().is_ok_and(|value| {
            value.split(',').all(|token| ["same-origin", "none"].iter().any(|allowed| token.trim().eq_ignore_ascii_case(allowed)))
        })
    });
    if other_site {
        return Err(StatusCode::FORBIDDEN);
    }
    let foreign_origin = headers
        .get_all(header::ORIGIN)
        .iter()
        .any(|value| !value.to_str().is_ok_and(|origin| origin_allowed(origin) && origin_port(origin) == Some(port)));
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

/// The port of an `http` or `https` origin (the scheme's default when it has none), as a browser writes it: digits
/// with no leading zero.
fn origin_port(origin: &str) -> Option<u16> {
    let (scheme, authority) = origin.split_once("://")?;
    let default = match scheme {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let rest = match authority.strip_prefix('[') {
        Some(inner) => inner.split_once(']')?.1,
        None => authority.find(':').map_or("", |index| &authority[index..]),
    };
    if rest.is_empty() {
        return Some(default);
    }
    let digits = rest.strip_prefix(':')?;
    let port: u16 = digits.parse().ok()?;
    (port.to_string() == digits).then_some(port)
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

    #[test]
    fn the_host_must_be_local() {
        for host in ["localhost:4320", "LOCALHOST:4320", "127.0.0.1:4320", "[::1]:4320"] {
            assert_eq!(check(&with_host(host), PORT), Ok(()), "{host}");
        }
        // Review of Task 20 (item 7): the port of the Host is the listener's; no port is the port 80 of `http`.
        for host in ["localhost", "127.0.0.1", "[::1]", "localhost:80", "[::1]:80"] {
            assert_eq!(check(&with_host(host), 80), Ok(()), "{host} on port 80");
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
            assert_eq!(check(&with_host(host), PORT), Err(StatusCode::FORBIDDEN), "{host:?}");
        }
        assert_eq!(check(&HeaderMap::new(), PORT), Err(StatusCode::FORBIDDEN), "no Host");
        let two = headers(&[(header::HOST, "localhost:4320"), (header::HOST, "localhost:4320")]);
        assert_eq!(check(&two, PORT), Err(StatusCode::FORBIDDEN), "two Host headers");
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
            assert_eq!(check(&map, PORT), Err(StatusCode::FORBIDDEN), "{value:?}");
        }
        for value in ["same-origin", "none", "Same-Origin", " none ", "same-origin, none"] {
            assert_eq!(check(&headers(&[(header::HOST, "localhost:4320"), (site.clone(), value)]), PORT), Ok(()), "{value:?}");
        }
        let two = headers(&[(header::HOST, "localhost:4320"), (site.clone(), "same-origin"), (site.clone(), "same-site")]);
        assert_eq!(check(&two, PORT), Err(StatusCode::FORBIDDEN), "two values");
        assert_eq!(check(&with_host("localhost:4320"), PORT), Ok(()), "no Sec-Fetch-Site");
        // The probes of the review: a script include of a page of another local port, and of an old browser.
        let include = headers(&[
            (header::HOST, "localhost:4320"),
            (site.clone(), "same-site"),
            (header::HeaderName::from_static("sec-fetch-mode"), "no-cors"),
            (header::HeaderName::from_static("sec-fetch-dest"), "script"),
        ]);
        assert_eq!(check(&include, PORT), Err(StatusCode::FORBIDDEN), "a script of another local port");
        // A browser with no Sec-Fetch-* passes the check; `Cross-Origin-Resource-Policy` keeps the bytes from the page.
        let old = headers(&[(header::HOST, "localhost:4320"), (header::REFERER, "http://evil.com/")]);
        assert_eq!(check(&old, PORT), Ok(()), "an old browser");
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
            assert_eq!(check(&map, PORT), Err(StatusCode::FORBIDDEN), "{origin:?}");
        }
        for origin in
            ["http://localhost:4320", "http://127.0.0.1:4320", "http://[::1]:4320", "https://localhost:4320", "http://LOCALHOST:4320"]
        {
            let map = headers(&[(header::HOST, "localhost:4320"), (header::ORIGIN, origin)]);
            assert_eq!(check(&map, PORT), Ok(()), "{origin:?}");
        }
        // The default port of the scheme.
        let map = headers(&[(header::HOST, "localhost"), (header::ORIGIN, "http://localhost")]);
        assert_eq!(check(&map, 80), Ok(()));
        assert_eq!(check(&with_host("localhost:4320"), PORT), Ok(()), "no Origin");
        let two =
            headers(&[(header::HOST, "localhost:4320"), (header::ORIGIN, "http://localhost:4320"), (header::ORIGIN, "http://evil.com")]);
        assert_eq!(check(&two, PORT), Err(StatusCode::FORBIDDEN));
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
            assert_eq!(check(&map, PORT), Err(StatusCode::FORBIDDEN), "{:?}", String::from_utf8_lossy(host));
        }
        for host in ["LocalHost:4320", "[::1]:4320"] {
            assert_eq!(check(&with_host(host), PORT), Ok(()), "{host}");
        }
    }
}
