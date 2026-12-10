//! Where the license website is (P4-21). The base URL is a COMPILED-IN constant, never a setting: a person (or a
//! malware edit of a settings file) must not be able to point the app at another server. HTTPS only; the
//! transport refuses anything else (`transport.rs`).
//!
//! OWNER TODO (decision D4, task W-xx): replace the placeholder with the real site once it exists. Until then
//! the online request fails with a network error and the offline paths (paste a key, import a key file, copy or
//! save a request) keep working.

/// Base URL, `https://`, no trailing slash.
pub const WEBSITE_BASE_URL: &str = "https://license.natra.example";
/// `POST` a request (machine code, restaurant, contact) -> `{request_id, status_token}`.
pub const REQUESTS_PATH: &str = "/api/license/requests";
/// `POST` `{request_id, status_token, machine_code}` -> `{status, license?, reason?}`.
pub const STATUS_PATH: &str = "/api/license/status";

/// `base` + `path`, with exactly one `/` between them.
pub fn endpoint(base: &str, path: &str) -> String {
    format!("{}/{}", base.trim_end_matches('/'), path.trim_start_matches('/'))
}

/// `true` only for an `https://` URL with something after the scheme. Byte-safe: a URL that starts with
/// multi-byte characters is simply "not https" (slicing `url[..8]` would panic inside a character).
pub fn is_https(url: &str) -> bool {
    const SCHEME: &str = "https://";
    url.len() > SCHEME.len()
        && url.as_bytes()[..SCHEME.len()].eq_ignore_ascii_case(SCHEME.as_bytes())
        && url.is_char_boundary(SCHEME.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_compiled_in_base_url_is_https_without_trailing_slash() {
        assert!(is_https(WEBSITE_BASE_URL));
        assert!(!WEBSITE_BASE_URL.ends_with('/'));
        assert!(!WEBSITE_BASE_URL.contains(char::is_whitespace));
    }

    #[test]
    fn endpoint_joins_with_one_slash() {
        assert_eq!(endpoint("https://a.test", "/api/x"), "https://a.test/api/x");
        assert_eq!(endpoint("https://a.test/", "/api/x"), "https://a.test/api/x");
        assert_eq!(endpoint("https://a.test", "api/x"), "https://a.test/api/x");
        assert_eq!(endpoint(WEBSITE_BASE_URL, REQUESTS_PATH), format!("{WEBSITE_BASE_URL}/api/license/requests"));
    }

    #[test]
    fn only_https_counts() {
        assert!(is_https("https://x"));
        assert!(is_https("HTTPS://x"));
        assert!(!is_https("http://x"));
        assert!(!is_https("https://"));
        assert!(!is_https("ftp://x"));
        assert!(!is_https(""));
    }

    #[test]
    fn odd_urls_are_not_https_and_never_panic() {
        for url in [
            "http://x", "HTTP://x", "https:/x", "https//x", "//x", "x", " https://x", "javascript:alert(1)",
            "httpsss://x", "\u{e9}\u{e9}\u{e9}\u{e9}\u{e9}", "http\u{e9}://x", "https:\u{e9}\u{e9}", "\u{1F600}\u{1F600}\u{1F600}",
        ] {
            assert!(!is_https(url), "{url}");
        }
        // the scheme is followed by a multi-byte character: still https, and still no panic
        assert!(is_https("https://\u{e9}.test"));
    }
}
