use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, atomic::{AtomicBool, Ordering}},
};

use axum::{
    extract::{ConnectInfo, State},
    http::{Request, StatusCode},
    middleware::Next,
    response::Response,
};

/// IP allowlist matching today's Node server behavior: allow loopback and
/// Tailscale (100.64.0.0/10) addresses, refuse everything else.
///
/// Phase 1 deliberately ships no bearer-token UX (see the resolved-decisions
/// section of the plan). When auth lands in Phase 2 this middleware can be
/// extended or composed with a token-check middleware.
pub async fn ip_allowlist(
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    request: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    if is_allowed(addr.ip()) {
        Ok(next.run(request).await)
    } else {
        tracing::warn!("Rejected request from disallowed IP: {}", addr.ip());
        Err(StatusCode::FORBIDDEN)
    }
}

/// Turn away requests from web pages that aren't Alloy's own. Alloy has no
/// login: it trusts this machine and Tailscale addresses (`ip_allowlist`), so
/// any site open in a browser on one of them could otherwise call the API
/// (the CORS layer mirrors its origin) or open the watch socket, which CORS
/// doesn't cover at all.
///
/// Let through: requests with no origin (curl, the CLIs, Alloy's MCP
/// clients), the desktop app (`tauri://localhost`, `http://tauri.localhost`),
/// pages served on this machine's loopback (the dev servers), and the page
/// Alloy served itself, whose origin is the host the request was sent to,
/// directly or through a tunnel that keeps the host. Turned away: every other
/// site, and pages with no origin of their own (`Origin: null`), such as a VM
/// thread's page in the file viewer (`routes::vault_files`).
pub async fn refuse_foreign_origin(request: Request<axum::body::Body>, next: Next) -> Result<Response, StatusCode> {
    if let Some(origin) = request.headers().get(axum::http::header::ORIGIN) {
        if !trusted_origin(origin.to_str().unwrap_or(""), request.headers()) {
            tracing::warn!(
                "Rejected a request from the page {:?}: {}",
                String::from_utf8_lossy(origin.as_bytes()),
                request.uri().path()
            );
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(next.run(request).await)
}

fn trusted_origin(origin: &str, headers: &axum::http::HeaderMap) -> bool {
    // `null`, and anything else that isn't a URL, fails here.
    let Ok(url) = reqwest::Url::parse(origin) else { return false };
    if url.scheme() == "tauri" {
        return true;
    }
    let Some(host) = url.host_str() else { return false };
    if ["tauri.localhost", "localhost", "127.0.0.1", "[::1]"].contains(&host) {
        return true;
    }
    let authority = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    [axum::http::header::HOST.as_str(), "x-forwarded-host"]
        .iter()
        .filter_map(|name| headers.get(*name)?.to_str().ok())
        .any(|sent_to| sent_to.eq_ignore_ascii_case(&authority))
}

/// Gate requests that arrived via `tailscale serve`'s reverse proxy when the
/// "Share on Network" toggle is off.
///
/// Why this exists: the `ip_allowlist` and the listener's bind-interface both
/// look at the TCP-level source IP. `tailscale serve` proxies external HTTPS
/// to the embedded server over loopback, so its requests *look* like they
/// came from the same machine. Without a header-level check, the toggle
/// would silently let Tailscale-fronted devices through even when off.
///
/// `Tailscale-User-Login` is set by Tailscale's reverse proxy on every
/// request it forwards; the Tauri webview and direct loopback `curl`s never
/// set it, so this only rejects the proxy path.
pub async fn tailscale_share_gate(
    State(share_on): State<Arc<AtomicBool>>,
    request: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    let proxied_by_tailscale = request.headers().contains_key("tailscale-user-login");
    if proxied_by_tailscale && !share_on.load(Ordering::Relaxed) {
        tracing::warn!(
            "Rejected Tailscale-proxied request: share-on-network is off"
        );
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(next.run(request).await)
}

fn is_allowed(ip: IpAddr) -> bool {
    if ip.is_loopback() {
        return true;
    }
    match ip {
        // Tailscale CGNAT range: 100.64.0.0/10 (covers 100.64.0.0 - 100.127.255.255).
        // Node server allowed any "100." prefix — slightly broader. We mirror that
        // broader behavior so existing Tailscale setups keep working.
        IpAddr::V4(v4) => v4.octets()[0] == 100,
        IpAddr::V6(v6) => {
            // IPv4-mapped IPv6 (::ffff:100.x.x.x)
            if let Some(v4) = v6.to_ipv4_mapped() {
                v4.octets()[0] == 100
            } else {
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn allows_loopback_v4() {
        assert!(is_allowed(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1))));
    }

    #[test]
    fn allows_loopback_v6() {
        assert!(is_allowed(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    }

    #[test]
    fn allows_tailscale() {
        assert!(is_allowed(IpAddr::V4(Ipv4Addr::new(100, 64, 1, 2))));
        assert!(is_allowed(IpAddr::V4(Ipv4Addr::new(100, 127, 255, 255))));
    }

    #[test]
    fn allows_ipv4_mapped_tailscale() {
        let mapped = Ipv4Addr::new(100, 64, 1, 2).to_ipv6_mapped();
        assert!(is_allowed(IpAddr::V6(mapped)));
    }

    #[test]
    fn rejects_public_v4() {
        assert!(!is_allowed(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        assert!(!is_allowed(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1))));
    }

    mod foreign_origin {
        use axum::{
            Router,
            body::Body,
            http::{Request, StatusCode},
            routing::{get, post},
        };
        use tower::util::ServiceExt;

        /// The real router's layers, in its order, around stand-in routes.
        fn app() -> Router {
            Router::new()
                .route("/api/fs/readTextFile", post(|| async { "the vault" }))
                .route("/api/watch", get(|| async { "events" }))
                .layer(tower_http::cors::CorsLayer::very_permissive())
                .layer(axum::middleware::from_fn(super::super::refuse_foreign_origin))
        }

        /// A request to `path` sent to `host`, from a page at `origin`.
        async fn status(method: &str, path: &str, origin: Option<&str>, host: &str) -> StatusCode {
            let mut request = Request::builder().method(method).uri(path).header("host", host);
            if let Some(origin) = origin {
                request = request.header("origin", origin);
            }
            if method == "OPTIONS" {
                request = request.header("access-control-request-method", "POST");
            }
            app().oneshot(request.body(Body::empty()).unwrap()).await.unwrap().status()
        }

        const ROUTES: [(&str, &str); 3] =
            [("POST", "/api/fs/readTextFile"), ("OPTIONS", "/api/fs/readTextFile"), ("GET", "/api/watch")];

        #[tokio::test]
        async fn a_sandboxed_page_reaches_nothing() {
            for (method, path) in ROUTES {
                for origin in ["null", "Null"] {
                    assert_eq!(status(method, path, Some(origin), "127.0.0.1:3001").await, StatusCode::FORBIDDEN, "{method} {path}");
                }
            }
        }

        /// Any site open in a browser on this machine or the tailnet, which
        /// the address allowlist lets through, calling Alloy's port.
        #[tokio::test]
        async fn another_site_reaches_nothing_not_even_the_watch_socket() {
            for (method, path) in ROUTES {
                for (origin, host) in [
                    ("https://evil.example", "localhost:3001"),
                    ("https://evil.example", "100.101.102.103:3001"),
                    ("http://100.101.102.103:3001.evil.example", "100.101.102.103:3001"),
                    ("https://alloy.example:8443", "alloy.example"),
                    ("not a url", "localhost:3001"),
                ] {
                    assert_eq!(status(method, path, Some(origin), host).await, StatusCode::FORBIDDEN, "{origin} -> {host}: {method} {path}");
                }
            }
        }

        #[tokio::test]
        async fn the_app_and_requests_without_an_origin_get_through() {
            for (origin, host) in [
                (None, "127.0.0.1:3001"),
                // The desktop app, on macOS and elsewhere.
                (Some("tauri://localhost"), "127.0.0.1:53124"),
                (Some("http://tauri.localhost"), "127.0.0.1:53124"),
                // Dev servers on this machine.
                (Some("http://localhost:1420"), "127.0.0.1:3030"),
                (Some("http://127.0.0.1:1430"), "127.0.0.1:4330"),
                // The page Alloy served, over Tailscale and through a tunnel.
                (Some("http://100.101.102.103:3001"), "100.101.102.103:3001"),
                (Some("http://smusmini:3001"), "SMUSMINI:3001"),
                (Some("https://alloy.example"), "alloy.example"),
            ] {
                for (method, path) in ROUTES {
                    assert_eq!(status(method, path, origin, host).await, StatusCode::OK, "{origin:?} -> {host}: {method} {path}");
                }
            }
        }

        #[tokio::test]
        async fn a_proxy_that_rewrites_the_host_may_name_it_in_x_forwarded_host() {
            let request = Request::builder()
                .method("POST")
                .uri("/api/fs/readTextFile")
                .header("host", "127.0.0.1:3001")
                .header("x-forwarded-host", "alloy.example")
                .header("origin", "https://alloy.example")
                .body(Body::empty())
                .unwrap();
            assert_eq!(app().oneshot(request).await.unwrap().status(), StatusCode::OK);
        }
    }

    mod share_gate {
        use super::*;
        use axum::{
            Router,
            body::Body,
            http::{Request, StatusCode},
            middleware::from_fn_with_state,
            routing::get,
        };
        use tower::util::ServiceExt;

        fn app(share_on: bool) -> Router {
            let flag = Arc::new(AtomicBool::new(share_on));
            Router::new()
                .route("/api/models", get(|| async { "ok" }))
                .layer(from_fn_with_state(flag, tailscale_share_gate))
        }

        async fn status(router: Router, req: Request<Body>) -> StatusCode {
            router.oneshot(req).await.unwrap().status()
        }

        #[tokio::test]
        async fn allows_unproxied_request_when_share_off() {
            // No `Tailscale-User-Login` header → looks like the Tauri webview
            // or a direct loopback curl; let it through.
            let r = app(false);
            let req = Request::builder().uri("/api/models").body(Body::empty()).unwrap();
            assert_eq!(status(r, req).await, StatusCode::OK);
        }

        #[tokio::test]
        async fn rejects_tailscale_proxied_request_when_share_off() {
            let r = app(false);
            let req = Request::builder()
                .uri("/api/models")
                .header("Tailscale-User-Login", "boris@example.com")
                .body(Body::empty())
                .unwrap();
            assert_eq!(status(r, req).await, StatusCode::FORBIDDEN);
        }

        #[tokio::test]
        async fn allows_tailscale_proxied_request_when_share_on() {
            let r = app(true);
            let req = Request::builder()
                .uri("/api/models")
                .header("Tailscale-User-Login", "boris@example.com")
                .body(Body::empty())
                .unwrap();
            assert_eq!(status(r, req).await, StatusCode::OK);
        }
    }
}
