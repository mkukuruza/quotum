#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Boundary contracts: files, the network, secrets, parsers of each
//! provider's answer. Each test names a way the real world can hurt us.

use aes_gcm::AesGcm;
use aes_gcm::aead::consts::U16;
use aes_gcm::aead::generic_array::GenericArray;
use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::aes::Aes256;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use quotum::config::Config;
use quotum::creds::parse_secret_tool_lookup;
use quotum::error::QuotumError;
use quotum::fs_safe::{read_regular_bounded, write_atomic_private};
use quotum::http::{Http, Reach};
use quotum::model::sanitize_display;
use quotum::providers::commandcode::{assemble, parse_credits};
use quotum::providers::custom::Custom;
use quotum::providers::droid::{decrypt, login_from_plaintext, parse_limits};
use quotum::providers::opencode::parse_usage;
use quotum::providers::{Account, Ctx, Provider};
use quotum::time::{format_rfc3339_utc, parse_epoch_flexible, parse_rfc3339_to_epoch_secs};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

// ---------------------------------------------------------------- files

struct TempDir {
    path: std::path::PathBuf,
}

impl TempDir {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let base = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!("quotum-test-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[test]
fn a_planted_symlink_is_not_followed_on_read() {
    let dir = TempDir::new();
    let secret = dir.path().join("elsewhere");
    std::fs::write(&secret, b"{}").unwrap();
    let link = dir.path().join("config.json");
    std::os::unix::fs::symlink(&secret, &link).unwrap();
    assert!(read_regular_bounded(&link, 1024).is_err());
}

#[test]
fn a_fifo_is_refused_without_blocking() {
    let dir = TempDir::new();
    let fifo = dir.path().join("pipe");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let err = read_regular_bounded(&fifo, 1024).unwrap_err();
    assert!(matches!(err, QuotumError::UnsafePath { .. }), "got {err:?}");
}

#[test]
fn an_oversized_file_is_refused() {
    let dir = TempDir::new();
    let big = dir.path().join("big.json");
    std::fs::write(&big, vec![b'x'; 100]).unwrap();
    assert!(matches!(
        read_regular_bounded(&big, 10),
        Err(QuotumError::BodyTooLarge)
    ));
    assert_eq!(read_regular_bounded(&big, 100).unwrap().len(), 100);
}

#[test]
fn an_atomic_write_is_private_and_replaces_a_planted_symlink_instead_of_following_it() {
    let dir = TempDir::new();
    let victim = dir.path().join("victim");
    std::fs::write(&victim, b"keep me").unwrap();
    let target = dir.path().join("cache.json");
    std::os::unix::fs::symlink(&victim, &target).unwrap();

    write_atomic_private(&target, b"{\"ok\":true}").unwrap();

    assert_eq!(std::fs::read(&victim).unwrap(), b"keep me");
    let meta = std::fs::symlink_metadata(&target).unwrap();
    assert!(meta.file_type().is_file());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read(&target).unwrap(), b"{\"ok\":true}");
}

// -------------------------------------------------------------- network

/// One canned answer per connection; returns the address and a hit counter.
fn serve(response: Vec<u8>, connections: usize) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for _ in 0..connections {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap_or(0);
            requests.push(String::from_utf8_lossy(&buf[..n]).to_string());
            let _ = stream.write_all(&response);
        }
        requests
    });
    (format!("http://{addr}"), handle)
}

fn json_response(body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn redirect_to(target: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
    .into_bytes()
}

fn untouched(listener: &TcpListener) -> bool {
    listener.set_nonblocking(true).unwrap();
    // korsai-ignore[time-in-test]: proves a connection did NOT happen, which only waiting can show
    std::thread::sleep(Duration::from_millis(250));
    matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

#[test]
fn a_redirect_is_refused_and_the_token_never_reaches_its_target() {
    let bystander = TcpListener::bind("127.0.0.1:0").unwrap();
    let target = format!("http://{}/steal", bystander.local_addr().unwrap());
    let (url, server) = serve(redirect_to(&target), 1);

    let result = Http::new(Reach::PublicAndLoopback).get(
        &url,
        &["127.0.0.1"],
        &[("Authorization", "Bearer TOKEN-1234")],
    );

    assert!(
        matches!(result, Err(QuotumError::RedirectBlocked)),
        "got {:?}",
        result.map(|r| r.status)
    );
    assert!(untouched(&bystander), "the redirect target was contacted");
    let requests = server.join().unwrap();
    assert!(
        requests[0].contains("TOKEN-1234"),
        "the first hop is the intended host"
    );
}

#[test]
fn an_oversized_body_is_refused() {
    let mut response = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2097152\r\nConnection: close\r\n\r\n".to_vec();
    response.extend(std::iter::repeat_n(b' ', 2 * 1024 * 1024));
    let (url, server) = serve(response, 1);
    let result = Http::new(Reach::PublicAndLoopback).get(&url, &["127.0.0.1"], &[]);
    assert!(
        matches!(result, Err(QuotumError::BodyTooLarge)),
        "got {:?}",
        result.map(|r| r.status)
    );
    let _ = server.join();
}

#[test]
fn plain_http_is_only_for_loopback_and_only_in_tests() {
    assert!(matches!(
        Http::new(Reach::PublicAndLoopback).get("http://example.com/", &["example.com"], &[]),
        Err(QuotumError::InvalidUrl(_))
    ));
    assert!(matches!(
        Http::new(Reach::PublicOnly).get("http://127.0.0.1:9/", &["127.0.0.1"], &[]),
        Err(QuotumError::InvalidUrl(_))
    ));
    assert!(matches!(
        Http::new(Reach::PublicOnly).get("https://evil.example/", &["api.factory.ai"], &[]),
        Err(QuotumError::InvalidUrl(_))
    ));
}

#[test]
fn a_custom_provider_reads_its_values_by_json_pointer_and_refuses_redirects() {
    let cfg = Config::parse(
        br#"{"custom":[{"id":"myapi","name":"My API","url":"URL","plan_pointer":"/plan",
        "windows":[{"label":"Monthly","percent_pointer":"/usage/used","resets_pointer":"/usage/reset"}]}]}"#,
    )
    .unwrap();
    let http = Http::new(Reach::PublicAndLoopback);
    let ctx = Ctx {
        http: &http,
        now_ms: 0,
    };

    let (url, server) = serve(
        json_response(r#"{"plan":"Pro","usage":{"used":0.42,"reset":"2026-12-27T00:00:00Z"}}"#),
        1,
    );
    let mut custom = cfg.custom[0].clone();
    custom.url = format!("{url}/quota");
    let fetched = Custom::new(&custom)
        .fetch(&ctx, &Account::single())
        .unwrap();
    assert_eq!(fetched.plan, "Pro");
    assert!((fetched.limits[0].percent - 0.42).abs() < 1e-9);
    assert_eq!(fetched.limits[0].resets_at, "2026-12-27T00:00:00Z");
    server.join().unwrap();

    let bystander = TcpListener::bind("127.0.0.1:0").unwrap();
    let (url, server) = serve(
        redirect_to(&format!("http://{}/", bystander.local_addr().unwrap())),
        1,
    );
    custom.url = format!("{url}/quota");
    assert!(
        Custom::new(&custom)
            .fetch(&ctx, &Account::single())
            .is_err()
    );
    assert!(untouched(&bystander));
    server.join().unwrap();
}

// ----------------------------------------------------------------- time

#[test]
fn rfc3339_offsets_fractions_and_calendar_edges() {
    let z = parse_rfc3339_to_epoch_secs("2026-12-26T19:02:02Z").unwrap();
    assert_eq!(
        parse_rfc3339_to_epoch_secs("2026-12-26T23:02:02+04:00"),
        Some(z)
    );
    assert_eq!(
        parse_rfc3339_to_epoch_secs("2026-12-26T12:02:02-07:00"),
        Some(z)
    );
    assert_eq!(
        parse_rfc3339_to_epoch_secs("2026-12-26T19:02:02.987Z"),
        Some(z)
    );
    assert!(parse_rfc3339_to_epoch_secs("2024-02-29T00:00:00Z").is_some());
    assert!(parse_rfc3339_to_epoch_secs("2025-02-29T00:00:00Z").is_none());
    assert!(parse_rfc3339_to_epoch_secs("2026-13-01T00:00:00Z").is_none());
    assert!(parse_rfc3339_to_epoch_secs("2026-12-26T24:00:00Z").is_none());
    assert!(
        parse_rfc3339_to_epoch_secs("1999-12-31T23:59:59Z").is_none(),
        "damaged stamps are no time"
    );
    assert!(parse_rfc3339_to_epoch_secs("2026-12-26 19:02:02Z").is_none());
    assert_eq!(format_rfc3339_utc(z), "2026-12-26T19:02:02Z");
}

#[test]
fn epochs_in_seconds_or_milliseconds_are_told_apart_and_junk_is_no_time() {
    let secs = parse_epoch_flexible(&json!(1_798_314_632)).unwrap();
    assert_eq!(
        parse_epoch_flexible(&json!(1_798_314_632_000_i64)),
        Some(secs)
    );
    assert_eq!(parse_epoch_flexible(&json!("1798314632")), Some(secs));
    assert_eq!(parse_epoch_flexible(&json!(true)), None);
    assert_eq!(parse_epoch_flexible(&json!(0)), None);
    assert_eq!(parse_epoch_flexible(&json!(-5)), None);
    assert_eq!(parse_epoch_flexible(&Value::Null), None);
}

// -------------------------------------------------------------- secrets

#[test]
fn only_the_plain_secret_tool_lookup_form_is_understood() {
    let ok =
        parse_secret_tool_lookup("!secret-tool lookup service pi account commandcode").unwrap();
    assert_eq!(ok, ["service", "pi", "account", "commandcode"]);

    for bad in [
        "!sh -c id",
        "!curl https://evil.example",
        "!secret-tool store service pi account x",
        "!secret-tool lookup",
        "!secret-tool lookup service",
        "!secret-tool lookup service pi account",
        "!secret-tool lookup --all service pi",
        "!secret-tool lookup service pi account '$(id)'",
        "!secret-tool lookup service pi account a;b",
        "!secret-tool lookup service pi account a|b",
        "!secret-tool lookup service pi account `id`",
        "!secret-tool lookup a 1 b 2 c 3 d 4 e 5",
        "secret-tool lookup service pi",
    ] {
        assert!(parse_secret_tool_lookup(bad).is_none(), "accepted: {bad}");
    }
    let long = format!("!secret-tool lookup service {}", "x".repeat(600));
    assert!(parse_secret_tool_lookup(&long).is_none());
}

// ---------------------------------------------------------------- Droid

type DroidGcm = AesGcm<Aes256, U16>;

fn seal(key: &[u8; 32], iv: &[u8; 16], plain: &[u8]) -> String {
    let sealed = DroidGcm::new(GenericArray::from_slice(key))
        .encrypt(GenericArray::from_slice(iv), plain)
        .unwrap();
    let (ct, tag) = sealed.split_at(sealed.len() - 16);
    format!(
        "{}:{}:{}",
        STANDARD.encode(iv),
        STANDARD.encode(tag),
        STANDARD.encode(ct)
    )
}

#[test]
fn the_droid_login_opens_with_its_key_and_not_with_a_damaged_envelope() {
    let key = [7u8; 32];
    let envelope = seal(&key, &[3u8; 16], b"{\"access_token\":\"abc.def.ghi\"}");
    assert_eq!(
        decrypt(&key, &envelope).unwrap(),
        b"{\"access_token\":\"abc.def.ghi\"}"
    );

    let mut parts: Vec<String> = envelope.split(':').map(str::to_string).collect();
    let mut tag = STANDARD.decode(&parts[1]).unwrap();
    tag[0] ^= 1;
    parts[1] = STANDARD.encode(tag);
    assert!(matches!(
        decrypt(&key, &parts.join(":")),
        Err(QuotumError::Crypto)
    ));
    assert!(matches!(
        decrypt(&[8u8; 32], &envelope),
        Err(QuotumError::Crypto)
    ));
    assert!(matches!(
        decrypt(&key, "only:two"),
        Err(QuotumError::Crypto)
    ));
    let short_iv = format!(
        "{}:{}",
        STANDARD.encode([1u8; 12]),
        envelope.split_once(':').unwrap().1
    );
    assert!(matches!(decrypt(&key, &short_iv), Err(QuotumError::Crypto)));
}

#[test]
fn only_the_access_token_and_organisation_leave_the_droid_login() {
    let plain = br#"{"access_token":"aaa.bbb.ccc","refresh_token":"REFRESH-SECRET","active_organization_id":"org_1"}"#;
    let login = login_from_plaintext(plain, 1_798_314_632).unwrap();
    assert_eq!(login.access_token, "aaa.bbb.ccc");
    assert_eq!(login.org_id, "org_1");
    assert!(login_from_plaintext(br#"{"access_token":"has space"}"#, 0).is_err());
    assert!(login_from_plaintext(br#"{"refresh_token":"x"}"#, 0).is_err());
}

#[test]
fn droid_limits_put_core_on_the_standard_window_and_skip_an_idle_pool() {
    let body = json!({
        "limits": {
            "standard": {
                "fiveHour": {"usedPercent": 10, "windowEnd": "2026-12-27T00:00:00Z"},
                "weekly": {"usedPercent": 37, "windowEnd": "2026-12-28T21:21:10Z"},
                "monthly": {"usedPercent": 11, "windowEnd": "2027-01-20T21:21:10Z"}
            },
            "core": {
                "fiveHour": {"usedPercent": 0},
                "weekly": {"usedPercent": 55, "windowEnd": "2026-12-28T21:21:10Z"}
            }
        },
        "extraUsageBalanceCents": 1250,
        "extraUsageAllowed": true
    });
    let (rows, balance) = parse_limits(&body).unwrap();
    assert_eq!(rows.len(), 3);
    assert!(rows[0].ticks.is_empty(), "an idle Core pool adds nothing");
    assert_eq!(rows[1].ticks.len(), 1);
    assert!((rows[1].ticks[0].percent - 0.55).abs() < 1e-9);
    assert!((balance.unwrap().remaining - 12.5).abs() < 1e-9);

    let mut off = body.clone();
    off["extraUsageAllowed"] = json!(false);
    assert!(parse_limits(&off).unwrap().1.is_none());
    assert!(parse_limits(&json!({"limits": {}})).is_err());
    assert!(parse_limits(&json!({})).is_err());
}

// ---------------------------------------------------------- Command Code

#[test]
fn command_code_shows_the_windows_the_month_and_skips_an_uncapped_one() {
    let credits = json!({
        "credits": {"monthlyCredits": 40.2, "purchasedCredits": 0, "freeCredits": 0},
        "windowLimits": {
            "fiveHour": {"used": 0.9, "cap": 14, "resetAt": "2026-12-27T00:00:00Z"},
            "weekly": {"used": 0, "cap": 0}
        }
    });
    let ledger = parse_credits(&credits).unwrap();
    let sub =
        json!({"data": {"planId": "individual-goat", "currentPeriodEnd": "2027-01-01T00:00:00Z"}});
    let fetched = assemble(ledger, Some(&sub), 1_798_314_632);
    assert_eq!(fetched.plan, "GOAT");
    assert_eq!(
        fetched.limits.len(),
        2,
        "the uncapped weekly window is hidden"
    );
    assert_eq!(fetched.limits[0].used_label, "$0.90 / $14");
    let month = &fetched.limits[1];
    assert_eq!(month.label, "Monthly");
    assert!((month.percent - 29.8 / 70.0).abs() < 1e-9);
    assert!(fetched.balance.is_none());
}

#[test]
fn command_code_reads_the_nested_shape_and_an_error_body_is_not_a_ledger() {
    let nested = json!({"credits": {"monthlyCredits": 5.0, "purchasedCredits": 3.0,
        "monthlyAllocation": 10.0, "windowLimits": {"weekly": {"used": 7, "cap": 35, "resetAt": "2026-12-28T00:00:00Z"}}}});
    let fetched = assemble(parse_credits(&nested).unwrap(), None, 1_798_314_632);
    assert_eq!(fetched.limits.len(), 2);
    assert!((fetched.balance.unwrap().remaining - 8.0).abs() < 1e-9);
    assert!(parse_credits(&json!({"error": "nope"})).is_none());
    assert!(parse_credits(&json!([1, 2])).is_none());
}

// -------------------------------------------------------------- OpenCode

#[test]
fn opencode_clamps_a_rate_limited_window_and_derives_a_reset_from_seconds() {
    let root = json!({"usage": {
        "rolling": {"percent": 50, "resetInSec": 3600},
        "weekly": {"percent": 10, "status": "rate-limited"},
        "monthly": {"usagePercent": 250}
    }});
    let rows = parse_usage(&root);
    assert_eq!(rows.len(), 3);
    assert!((rows[0].percent - 0.5).abs() < 1e-9);
    assert!(!rows[0].resets_at.is_empty());
    assert!((rows[1].percent - 1.0).abs() < 1e-9);
    assert!((rows[2].percent - 1.0).abs() < 1e-9);
}

// ---------------------------------------------------------------- model

#[test]
fn markup_control_and_bidi_text_is_stripped_before_it_reaches_the_panel() {
    let hostile = "<img src=\"https://evil.example/t\">Plan\u{202E}\u{0007}\nB";
    let clean = sanitize_display(hostile, 64);
    assert!(!clean.contains('<') && !clean.contains('>'));
    assert!(!clean.contains('\u{202E}') && !clean.contains('\u{0007}') && !clean.contains('\n'));
    assert_eq!(sanitize_display(&"x".repeat(500), 32).chars().count(), 32);
}

// ------------------------------------------------- boundaries of the above

#[test]
fn a_droid_token_expires_exactly_at_its_exp() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let payload = URL_SAFE_NO_PAD.encode(br#"{"exp":1000}"#);
    let plain = format!(r#"{{"access_token":"h.{payload}.s","active_organization_id":"o"}}"#);
    assert!(
        login_from_plaintext(plain.as_bytes(), 1000)
            .unwrap()
            .expired
    );
    assert!(
        login_from_plaintext(plain.as_bytes(), 1001)
            .unwrap()
            .expired
    );
    assert!(!login_from_plaintext(plain.as_bytes(), 999).unwrap().expired);
}

#[test]
fn droid_core_pools_and_balances_at_their_edges() {
    // A Core-only account still shows its windows, named as Core.
    let core_only = json!({"limits": {"core": {"weekly": {"usedPercent": 20, "windowEnd": "2026-12-28T00:00:00Z"}}}});
    let (rows, _) = parse_limits(&core_only).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].label, "Core Weekly (7-day)");
    // Core with no use but a running clock is shown; used with no clock too.
    let both = json!({"limits": {
        "standard": {"fiveHour": {"usedPercent": 1}, "weekly": {"usedPercent": 1}},
        "core": {"fiveHour": {"usedPercent": 0, "windowEnd": "2026-12-27T00:00:00Z"}, "weekly": {"usedPercent": 3}}
    }});
    let (rows, _) = parse_limits(&both).unwrap();
    assert_eq!(rows[0].ticks.len(), 1);
    assert_eq!(rows[1].ticks.len(), 1);
    // Zero cents is no balance; one cent is.
    let zero = json!({"limits": {"standard": {}}, "extraUsageBalanceCents": 0});
    assert!(parse_limits(&zero).unwrap().1.is_none());
    let one = json!({"limits": {"standard": {}}, "extraUsageBalanceCents": 1});
    assert!((parse_limits(&one).unwrap().1.unwrap().remaining - 0.01).abs() < 1e-9);
    // Allowed unspecified still shows the balance.
    let unspecified = json!({"limits": {"standard": {}}, "extraUsageBalanceCents": 500});
    assert!(parse_limits(&unspecified).unwrap().1.is_some());
}

#[test]
fn command_code_credit_pools_add_up_and_a_past_period_end_is_dropped() {
    let credits =
        json!({"credits": {"monthlyCredits": 10.0, "purchasedCredits": 3.0, "freeCredits": 2.0}});
    let ledger = parse_credits(&credits).unwrap();
    let sub =
        json!({"data": {"planId": "individual-goat", "currentPeriodEnd": "2026-01-01T00:00:00Z"}});
    let fetched = assemble(ledger, Some(&sub), 1_798_314_632);
    assert!(
        (fetched.balance.unwrap().remaining - 15.0).abs() < 1e-9,
        "monthly 10 + purchased 3 + free 2"
    );
    assert!(
        fetched.limits.iter().all(|l| l.resets_at.is_empty()),
        "a period end in the past is no reset"
    );
    // Windows alone, with no ledger, are still a usable answer; nothing at all is not.
    let only_windows = json!({"windowLimits": {"fiveHour": {"used": 1, "cap": 10, "resetAt": "2026-12-27T00:00:00Z"}}});
    assert!(parse_credits(&only_windows).is_some());
    assert!(parse_credits(&json!({})).is_none());
    // A period end exactly now is already over.
    let ledger = parse_credits(&credits).unwrap();
    let now = 1_798_314_632;
    let at_now = json!({"data": {"planId": "individual-goat", "currentPeriodEnd": now}});
    let fetched = assemble(ledger, Some(&at_now), now);
    assert!(fetched.limits.iter().all(|l| l.resets_at.is_empty()));
}
