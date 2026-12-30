//! Property tests for `web_fetch::validate_url` (BUG-126): URL scheme,
//! embedded credentials and the private/loopback address decision table,
//! including the 198.18.0.0/15 fake-IP proxy range that must stay allowed.
//! (DNS pinning / redirect hops require live sockets and stay covered by the
//! existing local-server integration tests.)

use proptest::prelude::*;
use std::net::{Ipv4Addr, Ipv6Addr};
use tea_tools::web_fetch::validate_url;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Documented private-range decision table for IPv4 (note: 198.18.0.0/15 is
/// deliberately NOT private — fake-IP proxies use it for public hosts).
fn ipv4_private_ref(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_unspecified()
        || v4.is_broadcast()
        || v4.is_multicast()
        || o[0] == 0
        || (o[0] == 100 && (o[1] & 0xc0) == 64) // 100.64.0.0/10 CGNAT
        || (o[0] == 192 && o[1] == 0 && o[2] == 0) // 192.0.0.0/24 IETF
        || o[0] >= 240 // reserved
}

fn ipv6_private_ref(v6: Ipv6Addr) -> bool {
    let seg = v6.segments();
    if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
        return true;
    }
    if seg[0] & 0xfe00 == 0xfc00 || seg[0] & 0xffc0 == 0xfe80 {
        return true;
    }
    if seg[0..5] == [0, 0, 0, 0, 0] && (seg[5] == 0xffff || seg[5] == 0) {
        let v4 = Ipv4Addr::new((seg[6] >> 8) as u8, seg[6] as u8, (seg[7] >> 8) as u8, seg[7] as u8);
        if ipv4_private_ref(v4) {
            return true;
        }
    }
    seg[0] == 0x0064 && seg[1] == 0xff9b
}

fn host_private_ref(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") || h.ends_with(".local") || h.ends_with(".internal") || h.ends_with(".home.arpa") {
        return true;
    }
    let literal = h.trim_start_matches('[').trim_end_matches(']');
    if let Ok(v4) = literal.parse::<Ipv4Addr>() {
        return ipv4_private_ref(v4);
    }
    if let Ok(v6) = literal.parse::<Ipv6Addr>() {
        return ipv6_private_ref(v6);
    }
    false
}

const CURATED_IPV4: &[&str] = &[
    "127.0.0.1",
    "127.255.255.255",
    "127.1.2.3",
    "0.0.0.0",
    "0.1.2.3",
    "10.0.0.1",
    "10.255.255.255",
    "172.16.0.1",
    "172.31.255.255",
    "172.32.0.1",
    "192.168.0.1",
    "192.168.255.255",
    "169.254.169.254",
    "169.254.0.1",
    "100.64.0.1",
    "100.127.255.255",
    "100.128.0.1",
    "100.63.255.255",
    "192.0.0.1",
    "192.0.1.1",
    "198.18.0.1",
    "198.18.255.254",
    "198.19.0.0",
    "198.19.255.255",
    "198.17.255.255",
    "198.20.0.1",
    "224.0.0.1",
    "239.255.255.255",
    "240.0.0.1",
    "255.255.255.255",
    "8.8.8.8",
    "1.1.1.1",
    "93.184.216.34",
    "192.0.2.1",
];

const CURATED_IPV6: &[&str] = &[
    "::1",
    "::",
    "fc00::1",
    "fd12:3456:789a::1",
    "fe80::1",
    "febf::1",
    "fec0::1",
    "ff02::1",
    "2001:db8::1",
    "2606:4700::1111",
    "::ffff:127.0.0.1",
    "::ffff:10.0.0.1",
    "::ffff:192.168.1.1",
    "::ffff:8.8.8.8",
    "::127.0.0.1",
    "::8.8.8.8",
    "64:ff9b::7f00:1",
    "64:ff9b::0a00:1",
    "64:ff9b::0808:0808",
];

const CURATED_HOSTNAMES: &[&str] = &[
    "localhost",
    "LOCALHOST",
    "localhost.",
    "foo.localhost",
    "a.b.localhost",
    "a.local",
    "svc.internal",
    "x.home.arpa",
    "host.docker.internal",
    "gateway.docker.internal",
    "localhost.evil.com",
    "127.0.0.1.evil.com",
    "foo.local.evil.com",
    "evil-localhost.com",
    "local",
    "internal",
    "example.com",
    "api.example.com",
    "sub.domain.example.org",
    "xn--fsqu00a.example",
];

fn label() -> impl Strategy<Value = String> {
    prop::sample::select(vec!["a", "b", "x", "foo", "bar", "localhost", "local", "internal", "evil", "com", "cn", "example", "127", "home", "arpa", "svc"])
        .prop_map(str::to_string)
}

fn hostname() -> impl Strategy<Value = String> {
    prop::collection::vec(label(), 1..=4).prop_map(|parts| parts.join("."))
}

fn raw_host() -> impl Strategy<Value = String> {
    prop_oneof![
        3 => prop::sample::select(CURATED_HOSTNAMES.to_vec()).prop_map(str::to_string),
        2 => prop::sample::select(CURATED_IPV4.to_vec()).prop_map(str::to_string),
        1 => prop::sample::select(CURATED_IPV6.to_vec()).prop_map(|s| format!("[{s}]")),
        3 => hostname(),
        2 => (any::<u8>(), any::<u8>(), any::<u8>(), any::<u8>()).prop_map(|(a, b, c, d)| format!("{a}.{b}.{c}.{d}")),
        1 => prop::collection::vec(any::<u16>(), 8..=8).prop_map(|segs| format!("[{}]", segs.iter().map(|s| format!("{s:x}")).collect::<Vec<_>>().join(":"))),
        1 => Just("2130706433".to_string()), // decimal 127.0.0.1
        1 => Just("0x7f000001".to_string()), // hex 127.0.0.1
        1 => Just("0177.0.0.1".to_string()), // octal 127.0.0.1
    ]
}

fn url_strategy() -> impl Strategy<Value = String> {
    (
        prop::sample::select(vec!["http", "https", "HTTP", "HTTPS", "ftp", "file", "javascript", "ws", "data", "gopher"]),
        prop::sample::select(vec!["", "", "", "user@", "user:pass@", ":@"]),
        raw_host(),
        prop::sample::select(vec!["", "", ":80", ":443", ":8080", ":0", ":65535", ":65536", ":abc"]),
        prop::sample::select(vec!["", "/", "/path", "/a/b?x=1", "/#frag", "/%20x"]),
    )
        .prop_map(|(scheme, userinfo, host, port, path)| format!("{scheme}://{userinfo}{host}{port}{path}"))
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_126_validate_url_private_host_decision_table(url in url_strategy(), allow_private in any::<bool>()) {
        let parsed = reqwest::Url::parse(url.trim());
        let got = validate_url(&url, allow_private);
        match parsed {
            Err(_) => {
                prop_assert!(got.is_err(), "unparsable url {:?} must be rejected, got {:?}", url, got);
            }
            Ok(u) => {
                let scheme = u.scheme();
                if scheme != "http" && scheme != "https" {
                    let err = got.expect_err("non-http(s) scheme must be rejected");
                    prop_assert!(err.contains("unsupported URL scheme"), "url={:?} err={:?}", url, err);
                } else if !u.username().is_empty() || u.password().is_some() {
                    let err = got.expect_err("embedded credentials must be rejected");
                    prop_assert!(err.contains("credentials"), "url={:?} err={:?}", url, err);
                } else if let Some(host) = u.host_str() {
                    let private = host_private_ref(host);
                    if !allow_private && private {
                        let err = got.expect_err("private host must be rejected");
                        prop_assert!(err.contains("blocked private"), "url={:?} host={:?} err={:?}", url, host, err);
                    } else {
                        let ok = got.unwrap_or_else(|e| panic!("url={url:?} host={host:?} private={private} allow={allow_private} should be allowed, got {e:?}"));
                        prop_assert_eq!(ok, u, "returned URL must equal the parsed URL for {:?}", url);
                    }
                } else {
                    let err = got.expect_err("URL without host must be rejected");
                    prop_assert!(err.contains("no host"), "url={:?} err={:?}", url, err);
                }
            }
        }
    }

    #[test]
    fn prop_bug_126_198_18_range_is_not_treated_as_private(
        a in prop::sample::select(vec![18u8, 19]),
        b in any::<u8>(),
        c in any::<u8>(),
    ) {
        let url = format!("http://198.{a}.{b}.{c}/");
        let ok = validate_url(&url, false).unwrap_or_else(|e| panic!("198.{a}.0.0/15 must be allowed over http (fake-IP proxies): {e}"));
        let expected = format!("198.{a}.{b}.{c}");
        prop_assert_eq!(ok.host_str(), Some(expected.as_str()));
    }

    #[test]
    fn prop_bug_126_neighbors_of_198_18_default_to_public(a in prop::sample::select(vec![0u8, 1, 17, 20, 21, 100, 255]), b in any::<u8>(), c in any::<u8>()) {
        // Outside 198.18.0.0/15 there is no private block in 198/8.
        let ip = Ipv4Addr::new(198, a, b, c);
        prop_assert!(!ipv4_private_ref(ip));
        let url = format!("http://{ip}/");
        prop_assert!(validate_url(&url, false).is_ok(), "{url} must be allowed over http");
    }

    #[test]
    fn prop_bug_126_lookalike_hosts_follow_the_local_suffix_table(
        prefix in prop::sample::select(vec!["localhost", "127.0.0.1", "foo.localhost", ".local", "x.internal", "host.docker.internal"]),
        suffix in prop::sample::select(vec![".evil.com", ".example.com", "x.com", "2", ".org", "-evil.com"]),
    ) {
        // A local-looking name with an adversarial suffix is NOT local unless
        // the suffix itself is part of the documented local set; numeric
        // look-alikes (e.g. 127.0.0.12) are still parsed as IPs.
        let host = format!("{prefix}{suffix}");
        let url = format!("http://{host}/");
        let got = validate_url(&url, false);
        if host_private_ref(&host) {
            let err = got.expect_err("local-looking host must be blocked");
            prop_assert!(err.contains("blocked private"), "host={host} err={err}");
        } else {
            prop_assert!(got.is_ok(), "host={host} is public per the table and should be allowed over http, got {:?}", got);
        }
        // allow_private relaxes only the host rule, never the scheme.
        prop_assert!(validate_url(&url, true).is_ok(), "allow_private must accept {url}");
    }

    #[test]
    fn prop_bug_126_embedded_credentials_always_rejected(
        user in prop::sample::select(vec!["user", "localhost", "good", "a"]),
        pass in prop::sample::select(vec!["", ":pass", ":", ":x:y"]),
        host in prop::sample::select(vec!["localhost", "127.0.0.1", "example.com", "10.0.0.1", "[::1]"]),
        allow_private in any::<bool>(),
    ) {
        let url = format!("http://{user}{pass}@{host}/");
        let err = validate_url(&url, allow_private).expect_err("URLs with embedded credentials must be rejected");
        prop_assert!(err.contains("credentials"), "url={url} err={err}");
    }
}

#[test]
fn prop_bug_126_explicit_decision_table_examples() {
    for allowed in
        ["https://example.com/docs", "http://8.8.8.8/", "http://198.18.0.1/", "http://198.19.255.1/", "http://[::ffff:8.8.8.8]/", "http://127.0.0.1.nip.io/"]
    {
        assert!(validate_url(allowed, false).is_ok(), "{allowed} must be allowed");
    }
    for blocked in [
        "http://127.0.0.1:8080/",
        "http://localhost:3000/",
        "http://foo.localhost/",
        "http://a.local/",
        "http://svc.internal/",
        "http://x.home.arpa/",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.0.0.5/",
        "http://172.16.0.1/",
        "http://172.31.255.255/",
        "http://192.168.1.1/",
        "http://100.64.0.1/",
        "http://100.127.255.255/",
        "http://192.0.0.1/",
        "http://0.0.0.0/",
        "http://224.0.0.1/",
        "http://255.255.255.255/",
        "http://[::1]/",
        "http://[::]/",
        "http://[fe80::1]/",
        "http://[fc00::1]/",
        "http://[fd00::1]/",
        "http://[ff02::1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://[::ffff:10.0.0.1]/",
        "http://[64:ff9b::7f00:1]/",
        "http://2130706433/",
        "http://0x7f000001/",
        "file:///etc/passwd",
        "ftp://example.com/a",
        "javascript:alert(1)",
        "data:text/html,<h1>x</h1>",
        "https://user:pass@example.com/",
    ] {
        assert!(validate_url(blocked, false).is_err(), "{blocked} must be blocked");
    }
    // allow_private relaxes only the private-host rule.
    assert!(validate_url("http://127.0.0.1:1/", true).is_ok());
    assert!(validate_url("http://localhost/", true).is_ok());
    assert!(validate_url("http://10.0.0.1/", true).is_ok());
    assert!(validate_url("ftp://example.com/", true).is_err());
    assert!(validate_url("http://user:pass@127.0.0.1/", true).is_err());
}
