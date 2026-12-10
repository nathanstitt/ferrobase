//! The checks of a request to the dev server (spec 17, decision D29): a local `Host`, no cross-site request, and no
//! `Origin` but the dev server's own.
use axum::http::{HeaderMap, StatusCode, header};
use ferrobase_sync::server::origin_allowed;

/// 403 for a `Host` that is not `localhost`, `127.0.0.1` or `[::1]` (any port), for `Sec-Fetch-Site: cross-site`, and
/// for an `Origin` that is not the dev server's own: a local name with the listener's `port`. The same rule for the dev
/// socket and for each HTTP request (ruling of the review of Task 19): a page of another site, or of another local
/// server, sends its own `Origin` on a request that it makes, also with no `Sec-Fetch-Site`. A request with no `Origin`
/// passes: a browser sends none for its own top-level GET, and a tool sends none.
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
    if host.contains(['/', '@', '?', '#']) || !origin_allowed(&format!("http://{host}")) {
        return Err(StatusCode::FORBIDDEN);
    }
    let cross_site = headers
        .get_all("sec-fetch-site")
        .iter()
        .any(|value| value.to_str().is_ok_and(|value| value.split(',').any(|token| token.trim().eq_ignore_ascii_case("cross-site"))));
    if cross_site {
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
        for host in ["localhost", "localhost:4320", "LOCALHOST:1", "127.0.0.1:8080", "[::1]", "[::1]:8080"] {
            assert_eq!(check(&with_host(host), PORT), Ok(()), "{host}");
        }
        let refused = [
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
        let two = headers(&[(header::HOST, "localhost"), (header::HOST, "localhost")]);
        assert_eq!(check(&two, PORT), Err(StatusCode::FORBIDDEN), "two Host headers");
    }

    #[test]
    fn a_cross_site_request_is_refused_and_the_other_values_are_not() {
        let site = header::HeaderName::from_static("sec-fetch-site");
        for value in ["cross-site", "Cross-Site", " cross-site ", "cross-site, same-origin"] {
            assert_eq!(check(&headers(&[(header::HOST, "localhost"), (site.clone(), value)]), PORT), Err(StatusCode::FORBIDDEN), "{value}");
        }
        for value in ["same-origin", "same-site", "none", "bogus"] {
            assert_eq!(check(&headers(&[(header::HOST, "localhost"), (site.clone(), value)]), PORT), Ok(()), "{value}");
        }
        assert_eq!(check(&with_host("localhost"), PORT), Ok(()));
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
