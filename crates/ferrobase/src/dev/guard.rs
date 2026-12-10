//! The checks of a request to the dev server (spec 17, decision D29): a local `Host`, no cross-site request, and a
//! local `Origin` for the dev socket.
use axum::http::{HeaderMap, StatusCode, header};
use ferrobase_sync::server::origin_allowed;

/// 403 for a `Host` that is not `localhost`, `127.0.0.1` or `[::1]` (any port), for `Sec-Fetch-Site: cross-site`,
/// and, when `dev_socket`, for an `Origin` that is not local.
///
/// # Errors
///
/// `StatusCode::FORBIDDEN`.
pub fn check(headers: &HeaderMap, dev_socket: bool) -> Result<(), StatusCode> {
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
        .any(|value| value.to_str().is_ok_and(|value| value.trim().eq_ignore_ascii_case("cross-site")));
    if cross_site {
        return Err(StatusCode::FORBIDDEN);
    }
    let foreign_origin = headers.get_all(header::ORIGIN).iter().any(|value| !value.to_str().is_ok_and(origin_allowed));
    if dev_socket && foreign_origin {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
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

    #[test]
    fn the_host_must_be_local() {
        for host in ["localhost", "localhost:4320", "LOCALHOST:1", "127.0.0.1:8080", "[::1]", "[::1]:8080"] {
            assert_eq!(check(&with_host(host), false), Ok(()), "{host}");
            assert_eq!(check(&with_host(host), true), Ok(()), "{host}");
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
            assert_eq!(check(&with_host(host), false), Err(StatusCode::FORBIDDEN), "{host:?}");
        }
        assert_eq!(check(&HeaderMap::new(), false), Err(StatusCode::FORBIDDEN), "no Host");
        let two = headers(&[(header::HOST, "localhost"), (header::HOST, "localhost")]);
        assert_eq!(check(&two, false), Err(StatusCode::FORBIDDEN), "two Host headers");
    }

    #[test]
    fn a_cross_site_request_is_refused_and_the_other_values_are_not() {
        let site = header::HeaderName::from_static("sec-fetch-site");
        assert_eq!(check(&headers(&[(header::HOST, "localhost"), (site.clone(), "cross-site")]), false), Err(StatusCode::FORBIDDEN));
        assert_eq!(check(&headers(&[(header::HOST, "localhost"), (site.clone(), "Cross-Site")]), false), Err(StatusCode::FORBIDDEN));
        for value in ["same-origin", "same-site", "none"] {
            assert_eq!(check(&headers(&[(header::HOST, "localhost"), (site.clone(), value)]), false), Ok(()), "{value}");
        }
        assert_eq!(check(&with_host("localhost"), false), Ok(()));
    }

    #[test]
    fn the_dev_socket_needs_a_local_origin_when_it_has_one() {
        for origin in ["http://evil.com:8080", "http://localhost.evil.com", "null"] {
            let map = headers(&[(header::HOST, "localhost:4320"), (header::ORIGIN, origin)]);
            assert_eq!(check(&map, true), Err(StatusCode::FORBIDDEN), "{origin}");
            assert_eq!(check(&map, false), Ok(()), "{origin}");
        }
        assert_eq!(check(&with_host("localhost:4320"), true), Ok(()));
        let local = headers(&[(header::HOST, "localhost:4320"), (header::ORIGIN, "http://localhost:4320")]);
        assert_eq!(check(&local, true), Ok(()));
        let two =
            headers(&[(header::HOST, "localhost:4320"), (header::ORIGIN, "http://localhost:4320"), (header::ORIGIN, "http://evil.com")]);
        assert_eq!(check(&two, true), Err(StatusCode::FORBIDDEN));
    }
}
