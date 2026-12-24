//! Slows down someone guessing the API token or the metrics token.
//!
//! Rationale (row 7.7): the token gate answered every guess at once, so the
//! network was the only limit on how fast a token could be tried. This table
//! remembers, per client address, the wrong tokens it has presented. After
//! `MAX_WRONG_TOKENS` different ones inside `WINDOW`, every token from that
//! address is refused for `REFUSAL`, the correct one included: a guesser who
//! could still get a correct guess through would lose nothing by being
//! refused.
//!
//! What is counted, and why:
//!
//! - **Distinct wrong tokens, not failed requests.** A guesser never repeats
//!   a token, so they are slowed exactly as much either way. A dashboard
//!   holding one stale token sends several requests per page load, and a
//!   scraper with a wrong token repeats it for ever; counting requests would
//!   lock those operators out for a single mistake. So each entry keeps a
//!   fingerprint of every wrong token it has counted: 64 bits from
//!   `RandomState`, keyed at random per process. The token itself is never
//!   kept, and a fingerprint is never logged or returned.
//! - **A correct token does not clear the count.** Behind a shared address
//!   the operator's dashboard succeeds every few seconds; clearing on
//!   success would hand a guesser at that address a fresh allowance each
//!   time.
//! - **A refused request is not counted and does not extend the refusal.**
//!   A dashboard keeps polling with its token. If refused requests counted,
//!   a refusal would never end while a tab was open.
//! - **One lock for the check and the count.** Otherwise a burst of parallel
//!   guesses would all pass the "refused?" check before any was counted.
//! - **IPv6 by /64.** One IPv6 customer usually holds a whole /64; counting
//!   single addresses would give them 2^64 allowances.
//!
//! The table lives in memory only, so a restart clears it. It holds at most
//! `CAPACITY` addresses: when full it drops the entries that have run out,
//! then the one whose window started earliest, so rotating addresses cannot
//! grow it. Time comes from an injected clock, so tests move it instead of
//! sleeping.

use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How many different wrong tokens one client may present in a `WINDOW`.
/// The one that reaches this number starts the refusal. A person retyping a
/// token makes a few mistakes, not ten in a minute.
pub const MAX_WRONG_TOKENS: usize = 10;
/// How long wrong tokens are remembered, from the first one.
pub const WINDOW: Duration = Duration::from_secs(60);
/// How long a client is refused. Short on purpose: clients behind one
/// address share a count, so this is how long an operator is locked out by
/// one burst of someone else's guesses. It is not a ceiling: the entry is
/// dropped when the refusal ends, so a guesser who keeps going starts the
/// next refusal ten wrong tokens later.
pub const REFUSAL: Duration = Duration::from_secs(60);
/// The most clients remembered at once. Far more than a self-hosted
/// instance sees in a minute, and under 1 MB when full.
pub const CAPACITY: usize = 4096;

/// The time source, injected so tests move it instead of sleeping.
pub type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// What wrong tokens are counted against.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClientKey {
    V4(Ipv4Addr),
    /// The upper 64 bits of an IPv6 address: its /64.
    V6Net(u64),
    /// No peer address reached the router. One shared count, so losing the
    /// address makes the back-off stricter, never absent.
    Unknown,
}

impl ClientKey {
    /// IPv4-mapped IPv6 becomes `V4`; other IPv6 becomes its /64; `None` is `Unknown`.
    pub fn of(peer: Option<IpAddr>) -> Self {
        match peer {
            None => Self::Unknown,
            Some(IpAddr::V4(v4)) => Self::V4(v4),
            // `::ffff:a.b.c.d` is what a `[::]` listener reports for an
            // IPv4 client: the same client as `a.b.c.d`.
            Some(IpAddr::V6(v6)) => match v6.to_ipv4_mapped() {
                Some(v4) => Self::V4(v4),
                None => {
                    let [a, b, c, d, e, f, g, h, ..] = v6.octets();
                    Self::V6Net(u64::from_be_bytes([a, b, c, d, e, f, g, h]))
                }
            },
        }
    }
}

/// What to do with one request that presented a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Not refused, and the token was correct.
    Allow,
    /// A wrong token: answer 401. `first` is false when this window already
    /// counted this token. `refusing` is true when this one started a refusal.
    Wrong { first: bool, refusing: bool },
    /// The client is refused for `secs` more seconds (rounded up, at least 1).
    Refused { secs: u64 },
}

/// One client's wrong tokens in the current window.
struct Entry {
    /// When the first wrong token of this window arrived.
    window_start: Instant,
    /// Fingerprints of the wrong tokens counted, at most `MAX_WRONG_TOKENS`.
    wrong: Vec<u64>,
    /// Set by the token that filled `wrong`: refuse until then.
    refused_until: Option<Instant>,
}

impl Entry {
    /// True once nothing in the entry matters any more: its refusal has
    /// ended, or it never refused and its window has passed.
    fn has_run_out(&self, now: Instant) -> bool {
        match self.refused_until {
            Some(until) => now >= until,
            None => now.saturating_duration_since(self.window_start) >= WINDOW,
        }
    }
}

/// The table of clients and the wrong tokens each has presented.
pub struct Backoff {
    clock: Clock,
    /// Keyed at random per process, so a fingerprint means nothing outside it.
    fingerprints: RandomState,
    table: Mutex<HashMap<ClientKey, Entry>>,
}

impl Backoff {
    /// With the system clock.
    pub fn new() -> Self {
        Self::with_clock(Arc::new(Instant::now))
    }

    pub fn with_clock(clock: Clock) -> Self {
        Self {
            clock,
            fingerprints: RandomState::new(),
            table: Mutex::new(HashMap::new()),
        }
    }

    /// Decide one request that presented a token, under one lock.
    /// `correct` is the caller's constant-time comparison, already made.
    pub fn judge(&self, client: ClientKey, presented: &str, correct: bool) -> Verdict {
        let now = (self.clock)();
        // A panic while the lock was held leaves the table usable: every
        // entry is valid on its own, so the poison is ignored.
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);

        if table.get(&client).is_some_and(|e| e.has_run_out(now)) {
            table.remove(&client);
        }
        if let Some(until) = table.get(&client).and_then(|e| e.refused_until) {
            return Verdict::Refused {
                secs: whole_secs_left(until, now),
            };
        }
        if correct {
            return Verdict::Allow;
        }

        let fingerprint = self.fingerprints.hash_one(presented);
        if !table.contains_key(&client) {
            make_room(&mut table, now);
        }
        let entry = table.entry(client).or_insert_with(|| Entry {
            window_start: now,
            wrong: Vec::with_capacity(MAX_WRONG_TOKENS),
            refused_until: None,
        });
        if entry.wrong.contains(&fingerprint) {
            return Verdict::Wrong {
                first: false,
                refusing: false,
            };
        }
        entry.wrong.push(fingerprint);
        let refusing = entry.wrong.len() >= MAX_WRONG_TOKENS;
        if refusing {
            entry.refused_until = Some(now + REFUSAL);
        }
        Verdict::Wrong {
            first: true,
            refusing,
        }
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

/// Keep the table under `CAPACITY` before a new entry goes in: drop every
/// entry that has run out, then, if it is still full, the one whose window
/// started earliest.
fn make_room(table: &mut HashMap<ClientKey, Entry>, now: Instant) {
    if table.len() < CAPACITY {
        return;
    }
    table.retain(|_, entry| !entry.has_run_out(now));
    if table.len() < CAPACITY {
        return;
    }
    let oldest = table
        .iter()
        .min_by_key(|(_, entry)| entry.window_start)
        .map(|(key, _)| *key);
    if let Some(key) = oldest {
        table.remove(&key);
    }
}

/// The whole seconds from `now` until `until`, rounded up, at least 1.
fn whole_secs_left(until: Instant, now: Instant) -> u64 {
    let left = until.saturating_duration_since(now);
    let secs = left.as_secs() + u64::from(left.subsec_nanos() > 0);
    secs.max(1)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::net::Ipv6Addr;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// A clock the test moves: a fixed start plus the milliseconds advanced.
    #[derive(Clone)]
    struct TestClock {
        start: Instant,
        millis: Arc<AtomicU64>,
    }

    impl TestClock {
        fn new() -> Self {
            Self {
                start: Instant::now(),
                millis: Arc::new(AtomicU64::new(0)),
            }
        }

        fn advance(&self, by: Duration) {
            self.millis
                .fetch_add(u64::try_from(by.as_millis()).unwrap(), Ordering::SeqCst);
        }

        fn backoff(&self) -> Backoff {
            let clock = self.clone();
            Backoff::with_clock(Arc::new(move || {
                clock.start + Duration::from_millis(clock.millis.load(Ordering::SeqCst))
            }))
        }
    }

    const SECOND: Duration = Duration::from_secs(1);

    fn v4(last: u8) -> ClientKey {
        ClientKey::V4(Ipv4Addr::new(10, 0, 0, last))
    }

    /// The `n`th of 2^32 distinct clients.
    fn client(n: usize) -> ClientKey {
        ClientKey::V4(Ipv4Addr::from(u32::try_from(n).unwrap()))
    }

    /// Present `n` distinct wrong tokens, numbered from `from`.
    fn wrong(b: &Backoff, who: ClientKey, from: usize, n: usize) -> Vec<Verdict> {
        (from..from + n)
            .map(|i| b.judge(who, &format!("wrong-{i}"), false))
            .collect()
    }

    const COUNTED: Verdict = Verdict::Wrong {
        first: true,
        refusing: false,
    };
    const STARTS_REFUSAL: Verdict = Verdict::Wrong {
        first: true,
        refusing: true,
    };

    fn len(b: &Backoff) -> usize {
        b.table.lock().unwrap().len()
    }

    fn holds(b: &Backoff, who: ClientKey) -> bool {
        b.table.lock().unwrap().contains_key(&who)
    }

    #[test]
    fn the_tenth_distinct_wrong_token_starts_a_refusal() {
        let b = TestClock::new().backoff();
        assert_eq!(wrong(&b, v4(1), 0, 9), vec![COUNTED; 9]);
        assert_eq!(b.judge(v4(1), "wrong-9", false), STARTS_REFUSAL);
        assert_eq!(
            b.judge(v4(1), "wrong-10", false),
            Verdict::Refused { secs: 60 }
        );
    }

    #[test]
    fn a_refused_client_is_refused_even_with_the_correct_token() {
        let b = TestClock::new().backoff();
        wrong(&b, v4(1), 0, 10);
        assert_eq!(
            b.judge(v4(1), "the-token", true),
            Verdict::Refused { secs: 60 }
        );
    }

    #[test]
    fn the_same_wrong_token_counts_once() {
        let b = TestClock::new().backoff();
        let verdicts: Vec<Verdict> = (0..50).map(|_| b.judge(v4(1), "stale", false)).collect();
        assert_eq!(verdicts[0], COUNTED);
        assert_eq!(
            verdicts[1..],
            vec![
                Verdict::Wrong {
                    first: false,
                    refusing: false
                };
                49
            ]
        );
        assert_eq!(b.judge(v4(1), "the-token", true), Verdict::Allow);
    }

    #[test]
    fn the_refusal_counts_down_and_ends() {
        let clock = TestClock::new();
        let b = clock.backoff();
        wrong(&b, v4(1), 0, 10);
        clock.advance(59 * SECOND);
        assert_eq!(
            b.judge(v4(1), "the-token", true),
            Verdict::Refused { secs: 1 }
        );
        clock.advance(SECOND);
        assert_eq!(b.judge(v4(1), "the-token", true), Verdict::Allow);
        assert_eq!(b.judge(v4(1), "wrong-again", false), COUNTED);
    }

    #[test]
    fn a_window_older_than_a_minute_is_forgotten() {
        let clock = TestClock::new();
        let b = clock.backoff();
        assert_eq!(wrong(&b, v4(1), 0, 9), vec![COUNTED; 9]);
        clock.advance(60 * SECOND);
        assert_eq!(wrong(&b, v4(1), 9, 9), vec![COUNTED; 9]);

        // One second short of the minute, the first nine still count.
        assert_eq!(wrong(&b, v4(2), 0, 9), vec![COUNTED; 9]);
        clock.advance(59 * SECOND);
        assert_eq!(b.judge(v4(2), "wrong-9", false), STARTS_REFUSAL);
    }

    #[test]
    fn a_correct_token_does_not_clear_the_count() {
        let b = TestClock::new().backoff();
        assert_eq!(wrong(&b, v4(1), 0, 9), vec![COUNTED; 9]);
        assert_eq!(b.judge(v4(1), "the-token", true), Verdict::Allow);
        assert_eq!(b.judge(v4(1), "wrong-9", false), STARTS_REFUSAL);
    }

    #[test]
    fn clients_are_counted_apart() {
        let b = TestClock::new().backoff();
        wrong(&b, v4(1), 0, 10);
        assert_eq!(
            b.judge(v4(1), "the-token", true),
            Verdict::Refused { secs: 60 }
        );
        assert_eq!(b.judge(v4(2), "the-token", true), Verdict::Allow);
        assert_eq!(b.judge(v4(2), "wrong-0", false), COUNTED);
    }

    fn v6(s: &str) -> Option<IpAddr> {
        Some(IpAddr::V6(s.parse::<Ipv6Addr>().unwrap()))
    }

    #[test]
    fn ipv6_addresses_in_one_slash_64_share_a_key() {
        let a = ClientKey::of(v6("2001:db8:1:2::1"));
        let b = ClientKey::of(v6("2001:db8:1:2:ffff:ffff:ffff:ffff"));
        assert_eq!(a, b);
        assert_eq!(a, ClientKey::V6Net(0x2001_0db8_0001_0002));
    }

    #[test]
    fn ipv6_addresses_in_different_slash_64s_do_not() {
        assert_ne!(
            ClientKey::of(v6("2001:db8:1:2::1")),
            ClientKey::of(v6("2001:db8:1:3::1"))
        );
    }

    #[test]
    fn an_ipv4_mapped_address_is_the_ipv4_address() {
        let plain = ClientKey::of(Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 7))));
        assert_eq!(plain, ClientKey::V4(Ipv4Addr::new(192, 0, 2, 7)));
        assert_eq!(ClientKey::of(v6("::ffff:192.0.2.7")), plain);
    }

    #[test]
    fn no_peer_is_the_unknown_key() {
        assert_eq!(ClientKey::of(None), ClientKey::Unknown);
        assert_ne!(
            ClientKey::of(Some(IpAddr::V4(Ipv4Addr::LOCALHOST))),
            ClientKey::Unknown
        );
    }

    #[test]
    fn the_table_never_holds_more_than_its_capacity() {
        let b = TestClock::new().backoff();
        for n in 0..CAPACITY + 100 {
            assert_eq!(b.judge(client(n), "wrong", false), COUNTED);
        }
        assert_eq!(len(&b), CAPACITY);
    }

    /// The clients arrive 10 ms apart, not a second apart: the whole table
    /// then fills inside one `WINDOW`, so no entry has run out and the
    /// eviction has to choose by age.
    #[test]
    fn the_oldest_window_is_evicted_first() {
        let clock = TestClock::new();
        let b = clock.backoff();
        for n in 0..CAPACITY {
            b.judge(client(n), "wrong", false);
            clock.advance(Duration::from_millis(10));
        }
        assert_eq!(len(&b), CAPACITY);
        assert!(holds(&b, client(0)));

        b.judge(client(CAPACITY), "wrong", false);
        assert_eq!(len(&b), CAPACITY);
        assert!(!holds(&b, client(0)), "the oldest window was kept");
        assert!(holds(&b, client(1)), "a newer window was evicted");
        assert!(holds(&b, client(CAPACITY)), "the new client was not added");
    }

    /// Review Focus 4: a burst of parallel guesses from one address gets
    /// ten answers, not one per connection.
    #[test]
    fn parallel_wrong_tokens_cannot_exceed_the_limit() {
        let b = Arc::new(TestClock::new().backoff());
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let b = Arc::clone(&b);
                std::thread::spawn(move || {
                    (0..100)
                        .map(|i| b.judge(v4(1), &format!("wrong-{t}-{i}"), false))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let verdicts: Vec<Verdict> = threads
            .into_iter()
            .flat_map(|t| t.join().unwrap())
            .collect();

        let wrong = verdicts
            .iter()
            .filter(|v| matches!(v, Verdict::Wrong { .. }))
            .count();
        let refused = verdicts
            .iter()
            .filter(|v| matches!(v, Verdict::Refused { .. }))
            .count();
        assert_eq!(wrong, MAX_WRONG_TOKENS, "wrong tokens answered 401");
        assert_eq!(refused, 800 - MAX_WRONG_TOKENS, "the rest are refused");
    }
}
