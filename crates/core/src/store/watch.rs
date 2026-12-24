//! Says once when BEACON cannot write its database, and once when it can
//! again.
//!
//! Rationale: while the database refuses writes, alerting carries on from the
//! state `SqliteStore` holds in memory, but nothing is recorded and a restart
//! would lose that state. `/api/ready` and the container health check report
//! it to whoever polls them, and every probe logs its own failed writes; the
//! operator reading the log needs one line saying what is wrong and whose
//! fault it is, and one saying it is over. This loop pings the store (the
//! same read and heartbeat write readiness uses) and tells a change only
//! after `CONFIRM` results in a row, so a slow prune, one busy write or a
//! disk that flaps between full and not is not announced.
//!
//! The news goes to a `tell` callback rather than straight to the log, so a
//! test can assert on what was told instead of capturing log output. It is
//! never sent to a notifier: a database failure has no target, plugin or
//! metric, and the existing messages all describe one check.

use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::store::{PingError, Store};

/// How often the daemon pings: the container health check's own interval.
pub const WATCH_EVERY: Duration = Duration::from_secs(30);

/// Results in a row needed before a change is told.
pub const CONFIRM: u32 = 3;

/// How long one ping may take before it counts as failed.
pub const PING_BUDGET: Duration = Duration::from_secs(10);

/// What the watch tells, once per change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteNews {
    /// `store` is "write failed", "read failed" or "timed out", as
    /// `/api/ready` names them.
    CannotWrite { store: &'static str },
    /// Three pings in a row succeeded after `CannotWrite` was told.
    CanWriteAgain,
}

impl WriteNews {
    /// The log line: BEACON's own fault, never a target's.
    pub fn line(&self) -> String {
        match self {
            Self::CannotWrite { store } => format!(
                "BEACON cannot write its database ({store}): probes are not being recorded, \
                 and each check's state is held in memory only, so a restart now would lose \
                 it. Alerts are still sent. This is BEACON's own fault, not any target's: \
                 check the disk and the data volume."
            ),
            Self::CanWriteAgain => "BEACON can write its database again: each check's state \
                                    is saved on its next probe."
                .to_string(),
        }
    }
}

/// Counts ping results; starts in "can write".
#[derive(Debug, Default)]
pub struct WriteWatch {
    /// Whether `CannotWrite` was the last news told.
    told_failing: bool,
    /// Results in a row that contradict what was last told.
    run: u32,
}

impl WriteWatch {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one ping in: `None` for success, `Some(store)` for a failure.
    /// Returns news only on the `CONFIRM`th result in a row that
    /// contradicts what was last told.
    pub fn observe(&mut self, failed: Option<&'static str>) -> Option<WriteNews> {
        if failed.is_some() == self.told_failing {
            self.run = 0;
            return None;
        }
        self.run += 1;
        if self.run < CONFIRM {
            return None;
        }
        self.run = 0;
        self.told_failing = failed.is_some();
        Some(match failed {
            Some(store) => WriteNews::CannotWrite { store },
            None => WriteNews::CanWriteAgain,
        })
    }
}

/// Ping `store` every `every` until `cancel`, calling `tell` for each piece
/// of news. Logs "watching that the database can be written" at info once,
/// on entry. The first ping is one `every` after entry.
pub async fn watch_writes(
    store: Arc<dyn Store>,
    every: Duration,
    cancel: CancellationToken,
    tell: impl Fn(WriteNews) + Send,
) {
    info!("watching that the database can be written");
    let mut watch = WriteWatch::new();
    let mut ticker = tokio::time::interval(every);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await; // the first tick is immediate; the first ping waits `every`

    loop {
        tokio::select! {
            _ = cancel.cancelled() => return,
            _ = ticker.tick() => {}
        }
        // The full error is not logged here: readiness logs it per request.
        let failed = tokio::select! {
            _ = cancel.cancelled() => return,
            pinged = tokio::time::timeout(PING_BUDGET, store.ping(Utc::now())) => match pinged {
                Ok(Ok(())) => None,
                Ok(Err(PingError::Read(_))) => Some("read failed"),
                Ok(Err(PingError::Write(_))) => Some("write failed"),
                Err(_) => Some("timed out"),
            },
        };
        if let Some(news) = watch.observe(failed) {
            tell(news);
        }
    }
}

/// `tell` for the daemon: `CannotWrite` at error, `CanWriteAgain` at warn,
/// each with `line()` as its message.
pub fn log_news(news: WriteNews) {
    match news {
        WriteNews::CannotWrite { .. } => error!("{}", news.line()),
        WriteNews::CanWriteAgain => warn!("{}", news.line()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FAILED: Option<&str> = Some("write failed");

    /// The news `observe` returned for each of `results`, by index.
    fn told(results: &[Option<&'static str>]) -> Vec<(usize, WriteNews)> {
        let mut watch = WriteWatch::new();
        results
            .iter()
            .enumerate()
            .filter_map(|(i, r)| watch.observe(*r).map(|n| (i, n)))
            .collect()
    }

    #[test]
    fn three_failures_in_a_row_are_told_once() {
        assert_eq!(
            told(&[FAILED; 10]),
            vec![(
                2,
                WriteNews::CannotWrite {
                    store: "write failed"
                }
            )]
        );
    }

    #[test]
    fn two_failures_then_a_success_tell_nothing() {
        assert_eq!(told(&[FAILED, FAILED, None]), vec![]);
    }

    #[test]
    fn recovery_is_told_once_after_three_successes() {
        let mut results = vec![FAILED; 3];
        results.extend([None; 10]);
        assert_eq!(
            told(&results),
            vec![
                (
                    2,
                    WriteNews::CannotWrite {
                        store: "write failed"
                    }
                ),
                (5, WriteNews::CanWriteAgain),
            ]
        );
    }

    #[test]
    fn a_recovery_nobody_was_told_about_is_never_told() {
        let mut results = vec![FAILED; 2];
        results.extend([None; 10]);
        assert_eq!(told(&results), vec![]);
    }

    #[test]
    fn a_flapping_store_is_never_announced() {
        let results: Vec<_> = (0..20).flat_map(|_| [FAILED, None]).collect();
        assert_eq!(told(&results), vec![]);
    }

    #[test]
    fn the_lines_blame_beacon_and_no_target() {
        let cannot = WriteNews::CannotWrite {
            store: "write failed",
        }
        .line();
        assert!(
            cannot.starts_with("BEACON cannot write its database (write failed)"),
            "{cannot}"
        );
        assert!(
            cannot.contains("BEACON's own fault, not any target's"),
            "{cannot}"
        );
        let again = WriteNews::CanWriteAgain.line();
        assert!(
            again.starts_with("BEACON can write its database again"),
            "{again}"
        );
    }
}
