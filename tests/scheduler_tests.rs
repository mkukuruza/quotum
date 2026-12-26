#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Scheduling contract: who is asked when, in what order, and what stays on
//! screen when an answer fails. Providers here are doubles; the cache is a
//! private temporary directory.

use quotum::config::Config;
use quotum::http::{Http, Reach};
use quotum::model::{EntryStatus, LimitWindow};
use quotum::providers::{Account, Ctx, Failure, FetchResult, Fetched, Provider};
use quotum::scheduler::{RunOptions, run_provider, run_with};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::{Duration, Instant};

static INIT: Once = Once::new();

fn private_cache() {
    INIT.call_once(|| {
        let base = std::env::var_os("CARGO_TARGET_TMPDIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!("quotum-sched-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        // Safe here: set once, before any test thread reads it.
        unsafe { std::env::set_var("XDG_CACHE_HOME", path) };
    });
}

type Log = Arc<Mutex<Vec<(String, Instant, Instant)>>>;

struct Mock {
    id: &'static str,
    accounts: Vec<&'static str>,
    work: Duration,
    log: Log,
    calls: AtomicUsize,
    /// 0 answers, 1 fails with a cooldown, 2 fails plainly.
    mode: AtomicU8,
}

impl Mock {
    fn new(id: &'static str, accounts: &[&'static str], work_ms: u64) -> Self {
        Self {
            id,
            accounts: accounts.to_vec(),
            work: Duration::from_millis(work_ms),
            log: Arc::new(Mutex::new(Vec::new())),
            calls: AtomicUsize::new(0),
            mode: AtomicU8::new(0),
        }
    }
}

impl Provider for Mock {
    fn id(&self) -> String {
        self.id.into()
    }
    fn name(&self) -> String {
        self.id.into()
    }
    fn accounts(&self) -> Vec<Account> {
        self.accounts
            .iter()
            .enumerate()
            .map(|(i, id)| Account {
                id: (*id).into(),
                label: (*id).into(),
                primary: i == 0,
                ..Account::default()
            })
            .collect()
    }
    fn fetch(&self, _ctx: &Ctx, account: &Account) -> FetchResult {
        let start = Instant::now();
        // korsai-ignore[time-in-test]: the double must take real time for ordering and overlap to be observable
        std::thread::sleep(self.work);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.log
            .lock()
            .unwrap()
            .push((account.id.clone(), start, Instant::now()));
        match self.mode.load(Ordering::SeqCst) {
            0 => Ok(Fetched {
                limits: vec![LimitWindow::new("Monthly", 0.5, String::new())],
                ..Fetched::default()
            }),
            1 => {
                Err(Failure::new(EntryStatus::Paused, "Limits paused", "rate limited").cooldown(60))
            }
            _ => Err(Failure::unavailable("Mock", "down")),
        }
    }
}

fn config(json: &str) -> Config {
    Config::parse(json.as_bytes()).unwrap()
}

fn opts(force: bool) -> RunOptions<'static> {
    RunOptions { force, only: None }
}

#[test]
fn accounts_of_one_provider_are_asked_one_by_one_in_the_configured_order() {
    private_cache();
    let mock = Mock::new("mock-order", &["a", "b", "c"], 30);
    let cfg =
        config(r#"{"providers":{"mock-order":{"stagger_ms":100,"account_order":["c","a","b"]}}}"#);
    let http = Http::new(Reach::PublicAndLoopback);
    let entries = run_provider(&mock, &cfg, &http, &opts(true));

    let log = mock.log.lock().unwrap();
    let order: Vec<&str> = log.iter().map(|(id, _, _)| id.as_str()).collect();
    assert_eq!(order, ["c", "a", "b"]);
    for pair in log.windows(2) {
        let gap = pair[1].1.duration_since(pair[0].2);
        assert!(
            gap >= Duration::from_millis(90),
            "next account asked after only {gap:?}"
        );
    }
    let shown: Vec<&str> = entries.iter().map(|e| e.account_id.as_str()).collect();
    assert_eq!(shown, ["c", "a", "b"]);
}

#[test]
fn different_providers_are_asked_at_the_same_time() {
    private_cache();
    let one = Mock::new("mock-par-one", &["main"], 300);
    let two = Mock::new("mock-par-two", &["main"], 300);
    let all: Vec<Box<dyn Provider>> = vec![Box::new(one), Box::new(two)];
    // korsai-ignore[time-in-test]: asserts real wall-clock overlap of two providers
    let started = Instant::now();
    let report = run_with(
        &all,
        &Config::default(),
        &Http::new(Reach::PublicAndLoopback),
        &opts(true),
    );
    assert_eq!(report.entries.len(), 2);
    assert!(
        started.elapsed() < Duration::from_millis(560),
        "providers ran one after another"
    );
}

#[test]
fn a_fresh_answer_costs_no_request_and_force_asks_again() {
    private_cache();
    let mock = Mock::new("mock-cache", &["main"], 0);
    let cfg = Config::default();
    let http = Http::new(Reach::PublicAndLoopback);
    run_provider(&mock, &cfg, &http, &opts(false));
    let again = run_provider(&mock, &cfg, &http, &opts(false));
    assert_eq!(
        mock.calls.load(Ordering::SeqCst),
        1,
        "the second look must come from the cache"
    );
    assert_eq!(again[0].limits.len(), 1);
    run_provider(&mock, &cfg, &http, &opts(true));
    assert_eq!(mock.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn a_cooldown_holds_until_forced_and_keeps_the_reason_on_screen() {
    private_cache();
    let mock = Mock::new("mock-cooldown", &["main"], 0);
    mock.mode.store(1, Ordering::SeqCst);
    let cfg = Config::default();
    let http = Http::new(Reach::PublicAndLoopback);

    let first = run_provider(&mock, &cfg, &http, &opts(false));
    assert_eq!(first[0].status, EntryStatus::Paused);
    let second = run_provider(&mock, &cfg, &http, &opts(false));
    assert_eq!(
        mock.calls.load(Ordering::SeqCst),
        1,
        "a cooldown must not be asked through"
    );
    assert_eq!(second[0].status, EntryStatus::Paused);
    assert_eq!(second[0].status_text, "Limits paused");

    run_provider(&mock, &cfg, &http, &opts(true));
    assert_eq!(
        mock.calls.load(Ordering::SeqCst),
        2,
        "--force goes through a cooldown"
    );

    mock.mode.store(0, Ordering::SeqCst);
    let healed = run_provider(&mock, &cfg, &http, &opts(true));
    assert_eq!(healed[0].status, EntryStatus::Ok);
    let after = run_provider(&mock, &cfg, &http, &opts(false));
    assert_eq!(
        mock.calls.load(Ordering::SeqCst),
        3,
        "a good answer ends the cooldown"
    );
    assert_eq!(after[0].status, EntryStatus::Ok);
}

#[test]
fn a_failure_keeps_the_last_good_numbers_and_marks_them_stale() {
    private_cache();
    let mock = Mock::new("mock-stale", &["main"], 0);
    let cfg = Config::default();
    let http = Http::new(Reach::PublicAndLoopback);
    run_provider(&mock, &cfg, &http, &opts(true));
    mock.mode.store(2, Ordering::SeqCst);
    let shown = run_provider(&mock, &cfg, &http, &opts(true));
    assert!(shown[0].stale);
    assert_eq!(shown[0].status, EntryStatus::Stale);
    assert_eq!(shown[0].limits.len(), 1, "the last good numbers stay");
}

#[test]
fn an_account_switched_off_in_the_config_is_never_asked() {
    private_cache();
    let mock = Mock::new("mock-off", &["a", "b"], 0);
    let cfg = config(r#"{"providers":{"mock-off":{"accounts":{"b":{"enabled":false}}}}}"#);
    let entries = run_provider(
        &mock,
        &cfg,
        &Http::new(Reach::PublicAndLoopback),
        &opts(true),
    );
    assert_eq!(entries.len(), 1);
    assert_eq!(mock.calls.load(Ordering::SeqCst), 1);
}
