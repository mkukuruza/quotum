//! Who is asked, when, and in what order.
//!
//! Different providers are asked at the same time (a few threads); the
//! accounts of one provider strictly one after another, in the configured
//! order, with a pause between live requests. Each account has its own
//! interval and its own cache, so a fresh answer costs no request at all.

use crate::cache;
use crate::config::Config;
use crate::http::Http;
use crate::model::{Entry, EntryStatus, Report, SCHEMA_VERSION, sanitize_display};
use crate::providers::{self, Account, Ctx, Failure, Fetched, Provider};
use crate::time::{format_rfc3339_utc, now_unix_ms};
use std::collections::VecDeque;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const WORKERS: usize = 4;

pub struct RunOptions<'a> {
    pub force: bool,
    pub only: Option<&'a str>,
}

fn skeleton(provider: &dyn Provider, account: &Account, accounts_total: usize) -> Entry {
    let id = provider.id();
    Entry {
        id: format!("{id}/{}", account.id),
        provider_id: id.clone(),
        provider_name: sanitize_display(&provider.name(), 32),
        account_id: account.id.clone(),
        account_label: sanitize_display(&account.label, 48),
        email: sanitize_display(&account.email, 96),
        plan: sanitize_display(&account.plan, 32),
        active: account.active,
        can_switch: provider.switchable() && accounts_total > 1 && !account.active,
        can_launch: provider.can_launch(),
        icon_id: provider.icon(),
        limits: Vec::new(),
        balance: None,
        status: EntryStatus::Ok,
        status_text: String::new(),
        help_text: String::new(),
        fetched_at_ms: 0,
        next_poll_ms: 0,
        stale: false,
    }
}

fn compose(mut entry: Entry, fetched: Fetched, now_ms: i64, interval_ms: i64) -> Entry {
    if !fetched.plan.is_empty() {
        entry.plan = sanitize_display(&fetched.plan, 32);
    }
    if !fetched.email.is_empty() {
        entry.email = sanitize_display(&fetched.email, 96);
    }
    entry.limits = fetched.limits;
    entry.balance = fetched.balance;
    entry.status_text = sanitize_display(&fetched.status_text, 64);
    entry.help_text = sanitize_display(&fetched.help_text, 200);
    entry.fetched_at_ms = now_ms;
    entry.next_poll_ms = now_ms + interval_ms;
    entry
}

/// A cached answer shown again: identity from today's discovery, numbers
/// from the cache, windows that have since reset back at zero.
fn revive(mut cached: Entry, fresh: &Entry, now_ms: i64) -> Entry {
    cache::reset_elapsed_windows(&mut cached, now_ms / 1000);
    cached.active = fresh.active;
    cached.can_switch = fresh.can_switch;
    cached.can_launch = fresh.can_launch;
    cached.account_label.clone_from(&fresh.account_label);
    if !fresh.email.is_empty() {
        cached.email.clone_from(&fresh.email);
    }
    cached
}

fn failed(
    mut base: Entry,
    failure: &Failure,
    last_good: Option<Entry>,
    now_ms: i64,
    interval_ms: i64,
) -> Entry {
    if let Some(good) = last_good {
        let mut kept = revive(good, &base, now_ms);
        kept.stale = true;
        kept.status = if failure.status == EntryStatus::Unavailable {
            EntryStatus::Stale
        } else {
            failure.status
        };
        kept.status_text = sanitize_display(&failure.text, 64);
        kept.help_text = sanitize_display(&failure.help, 200);
        kept.next_poll_ms = now_ms + interval_ms;
        return kept;
    }
    base.status = failure.status;
    base.status_text = sanitize_display(&failure.text, 64);
    base.help_text = sanitize_display(&failure.help, 200);
    base.next_poll_ms = now_ms + interval_ms;
    base
}

pub fn run_provider(
    provider: &dyn Provider,
    config: &Config,
    http: &Http,
    opts: &RunOptions,
) -> Vec<Entry> {
    let id = provider.id();
    let mut accounts = provider.accounts();
    let order = config.account_order(&id);
    accounts.sort_by_key(|a| {
        (
            order.iter().position(|o| *o == a.id).unwrap_or(usize::MAX),
            !a.primary,
        )
    });
    let total = accounts.len();
    let stagger = Duration::from_millis(config.stagger_ms(&id));
    let mut asked_live = false;
    let mut entries = Vec::new();
    for account in accounts
        .iter()
        .filter(|a| config.account_enabled(&id, &a.id))
    {
        let base = skeleton(provider, account, total);
        let interval_ms =
            i64::try_from(config.interval_sec(&id, &account.id)).unwrap_or(300) * 1000;
        let path = cache::path(&id, &account.id, &account.email);
        let stored = cache::load(&path).unwrap_or_default();
        let now_ms = now_unix_ms();
        let fresh = stored.entry.is_some() && now_ms - stored.fetched_at_ms < interval_ms;
        let cooling = now_ms < stored.cooldown_until_ms;
        if !opts.force && (fresh || cooling) {
            let shown = match (stored.entry, stored.cooldown_entry) {
                (Some(cached), held) if cooling => {
                    let mut e = revive(cached, &base, now_ms);
                    e.stale = true;
                    if let Some(h) = held {
                        e.status = if h.status == EntryStatus::Unavailable {
                            EntryStatus::Stale
                        } else {
                            h.status
                        };
                        e.status_text = h.status_text;
                        e.help_text = h.help_text;
                    }
                    e.next_poll_ms = stored.cooldown_until_ms;
                    e
                }
                (None, Some(held)) if cooling => {
                    let mut e = revive(held, &base, now_ms);
                    e.next_poll_ms = stored.cooldown_until_ms;
                    e
                }
                (Some(cached), _) => {
                    let mut e = revive(cached, &base, now_ms);
                    e.next_poll_ms = stored.fetched_at_ms + interval_ms;
                    e
                }
                (None, _) => base,
            };
            entries.push(shown);
            continue;
        }
        if asked_live {
            std::thread::sleep(stagger);
        }
        asked_live = true;
        let ctx = Ctx { http, now_ms };
        let now_ms = now_unix_ms();
        match provider.fetch(&ctx, account) {
            Ok(fetched) => {
                let entry = compose(base, fetched, now_ms, interval_ms);
                // korsai-ignore[silent-error]: a cache that cannot be written only costs one more request next time
                let _ = cache::store_ref(&path, Some(&entry), now_ms, 0, None);
                entries.push(entry);
            }
            Err(failure) => {
                let cooldown = i64::try_from(failure.cooldown_secs).unwrap_or(0) * 1000;
                let entry = failed(
                    base,
                    &failure,
                    stored.entry.clone(),
                    now_ms,
                    interval_ms.min(60_000),
                );
                if cooldown > 0 || stored.cooldown_until_ms != 0 {
                    let until = if cooldown > 0 { now_ms + cooldown } else { 0 };
                    let held = (cooldown > 0).then_some(&entry);
                    let _ = cache::store_ref(
                        &path,
                        stored.entry.as_ref(),
                        stored.fetched_at_ms,
                        until,
                        held,
                    );
                }
                entries.push(entry);
            }
        }
    }
    entries
}

pub fn run(config: &Config, http: &Http, opts: &RunOptions) -> Report {
    run_with(&providers::all(config), config, http, opts)
}

/// A worker that panicked must not take the others' results with it.
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn run_with(
    all: &[Box<dyn Provider>],
    config: &Config,
    http: &Http,
    opts: &RunOptions,
) -> Report {
    let jobs: Vec<&Box<dyn Provider>> = all
        .iter()
        .filter(|p| config.provider_enabled(&p.id()))
        .filter(|p| opts.only.is_none_or(|only| only == p.id()))
        .collect();
    let queue = Mutex::new(
        jobs.iter()
            .map(|p| p.as_ref())
            .enumerate()
            .collect::<VecDeque<_>>(),
    );
    let results = Mutex::new(Vec::<(usize, Vec<Entry>)>::new());
    std::thread::scope(|scope| {
        for _ in 0..WORKERS.min(jobs.len()) {
            scope.spawn(|| {
                loop {
                    let next = locked(&queue).pop_front();
                    let Some((index, provider)) = next else { break };
                    let entries = run_provider(provider, config, http, opts);
                    locked(&results).push((index, entries));
                }
            });
        }
    });
    let mut collected = results.into_inner().unwrap_or_else(PoisonError::into_inner);
    collected.sort_by_key(|(i, _)| *i);
    let mut entries: Vec<Entry> = collected.into_iter().flat_map(|(_, e)| e).collect();
    let rank = |e: &Entry| {
        config
            .order
            .iter()
            .position(|o| *o == e.id || *o == e.provider_id)
            .unwrap_or(usize::MAX)
    };
    entries.sort_by_key(rank); // stable: unlisted entries keep discovery order
    Report {
        schema_version: SCHEMA_VERSION,
        generated_at: format_rfc3339_utc(now_unix_ms() / 1000),
        entries,
    }
}
