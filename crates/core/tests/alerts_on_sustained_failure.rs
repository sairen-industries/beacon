//! The product's central promise: sustained failure alerts exactly once, a
//! single blip alerts never.

#![allow(clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{DownReason, HealthState, Outcome, TargetKey, TargetState};
use beacon_core::notify::{AlertEvent, Notifier, NotifyError};
use beacon_core::plugin::{Measurement, Metric, Sample};
use beacon_core::scheduler::probe_once;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, RecordingNotifier, ScriptedMetric};

/// A notifier that always fails, to prove a failed delivery does not poison
/// the cooldown.
struct FailingNotifier;

#[async_trait::async_trait]
impl Notifier for FailingNotifier {
    fn name(&self) -> &str {
        "failing"
    }
    async fn send(&self, _event: &AlertEvent) -> Result<(), NotifyError> {
        Err(NotifyError::Transport(
            "failing".into(),
            "endpoint unreachable".into(),
        ))
    }
}

#[tokio::test]
async fn three_consecutive_failures_alert_once() {
    let target = sample_target();
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Down {
        reason: DownReason::ResponseTimeout,
    }]));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..5 {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
    }

    let sent = notifier.sent();
    assert_eq!(sent.len(), 1, "five failures, one alert");
    assert_eq!(
        sent[0].state_change().expect("a state change").to,
        HealthState::Down
    );
}

#[tokio::test]
async fn a_single_blip_never_alerts() {
    let target = sample_target();
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![
        Outcome::Up { status: 200 },
        Outcome::Down {
            reason: DownReason::ResponseTimeout,
        },
        Outcome::Up { status: 200 },
        Outcome::Up { status: 200 },
    ]));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..4 {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
    }

    assert!(notifier.sent().is_empty(), "one blip is not an outage");
}

#[tokio::test]
async fn every_probe_is_recorded_even_when_no_alert_fires() {
    let target = sample_target();
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }]));
    let store = Arc::new(FakeStore::new());
    let as_store: Arc<dyn Store> = store.clone();
    let notifiers: Vec<Arc<dyn Notifier>> = vec![];

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..3 {
        probe_once(&key, &target, &metric, &as_store, &notifiers, None, None).await;
    }

    assert_eq!(
        store.recorded().len(),
        3,
        "history is the product, not just alerts"
    );
}

#[tokio::test]
async fn a_failed_delivery_does_not_start_the_cooldown() {
    let target = sample_target();
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Down {
        reason: DownReason::ResponseTimeout,
    }]));
    let store = Arc::new(FakeStore::new());
    let as_store: Arc<dyn Store> = store.clone();
    let notifiers: Vec<Arc<dyn Notifier>> = vec![Arc::new(FailingNotifier)];

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..4 {
        probe_once(&key, &target, &metric, &as_store, &notifiers, None, None).await;
    }

    let state = as_store.load_state(&key).await.expect("state loads");
    assert!(
        state.last_alert_at.is_none(),
        "an alert nobody received must not start the cooldown"
    );
}

#[tokio::test]
async fn a_recovery_is_never_suppressed_by_cooldown() {
    let mut target = sample_target();
    target.alert_cooldown = Duration::from_secs(3600); // an hour
    target.recovery_threshold = 1;

    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![
        Outcome::Down {
            reason: DownReason::ResponseTimeout,
        },
        Outcome::Down {
            reason: DownReason::ResponseTimeout,
        },
        Outcome::Down {
            reason: DownReason::ResponseTimeout,
        },
        Outcome::Up { status: 200 },
    ]));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..4 {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
    }

    let sent = notifier.sent();
    assert_eq!(
        sent.len(),
        2,
        "the outage alarm and its recovery must both be delivered"
    );
    assert_eq!(
        sent[0].state_change().expect("a state change").to,
        HealthState::Down
    );
    assert_eq!(
        sent[1].state_change().expect("a state change").to,
        HealthState::Up
    );
}

#[tokio::test]
async fn webhook_payload_never_carries_target_url_credentials() {
    let mut target = sample_target();
    target.address = beacon_core::domain::Address::Url(
        "https://svc:hunter2@internal.corp/health"
            .parse()
            .expect("valid url"),
    );

    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Down {
        reason: DownReason::ResponseTimeout,
    }]));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..4 {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
    }

    let sent = notifier.sent();
    assert!(!sent.is_empty(), "an alert should have fired");
    for event in &sent {
        assert!(
            !event.target_address.contains("hunter2"),
            "password leaked: {}",
            event.target_address
        );
        assert!(
            !event.target_address.contains("svc:"),
            "username leaked: {}",
            event.target_address
        );
        assert!(
            event.target_address.contains("internal.corp"),
            "host should survive redaction"
        );
    }
}

/// A metric that always reports a TLS-expiry `Down`, so C6's test can prove
/// a TLS-shaped alert and an uptime-shaped alert carry distinguishable
/// `plugin`/`metric` fields. The scheduler stamps the key it is probed under;
/// this metric only measures.
struct TlsExpiringMetric;

#[async_trait::async_trait]
impl Metric for TlsExpiringMetric {
    fn id(&self) -> &str {
        "tls"
    }
    fn interval(&self) -> Duration {
        Duration::from_secs(30)
    }
    fn samples(&self) -> &[Sample] {
        &[]
    }
    async fn probe(&self, _target: &beacon_core::domain::Target) -> Measurement {
        Measurement {
            outcome: Outcome::Down {
                reason: DownReason::Check("certificate expires in 2 days".into()),
            },
            latency: None,
            samples: Vec::new(),
        }
    }
}

/// C6: a webhook consumer must be able to tell a TLS expiry warning apart
/// from a genuine uptime outage. Before this fix, `AlertEvent` carried no
/// `plugin`/`metric` field at all — both cases POSTed `"to": "down"` with
/// nothing but free-text `reason` distinguishing "the site is unreachable"
/// from "the certificate expires in three days," even though `result.key`
/// (in scope, unused, in `scheduler::probe_once`) already had the answer.
#[tokio::test]
async fn a_tls_alert_and_an_uptime_alert_carry_distinguishable_plugin_and_metric_fields() {
    let target = sample_target();
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());

    let uptime_metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Down {
        reason: DownReason::ResponseTimeout,
    }]));
    let uptime_notifier = Arc::new(RecordingNotifier::new());
    let uptime_notifiers: Vec<Arc<dyn Notifier>> = vec![uptime_notifier.clone()];
    let uptime_key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..4 {
        probe_once(
            &uptime_key,
            &target,
            &uptime_metric,
            &store,
            &uptime_notifiers,
            None,
            None,
        )
        .await;
    }

    let tls_metric: Arc<dyn Metric> = Arc::new(TlsExpiringMetric);
    let tls_notifier = Arc::new(RecordingNotifier::new());
    let tls_notifiers: Vec<Arc<dyn Notifier>> = vec![tls_notifier.clone()];
    let tls_key = TargetKey::new(target.id.clone(), "web-vitals", "tls");
    for _ in 0..4 {
        probe_once(
            &tls_key,
            &target,
            &tls_metric,
            &store,
            &tls_notifiers,
            None,
            None,
        )
        .await;
    }

    let uptime_sent = uptime_notifier.sent();
    let tls_sent = tls_notifier.sent();
    assert!(
        !uptime_sent.is_empty(),
        "the uptime outage must have alerted"
    );
    assert!(!tls_sent.is_empty(), "the tls expiry must have alerted");

    assert_eq!(uptime_sent[0].plugin, "web-vitals");
    assert_eq!(uptime_sent[0].metric, "uptime");
    assert_eq!(tls_sent[0].plugin, "web-vitals");
    assert_eq!(tls_sent[0].metric, "tls");

    // The actual customer-facing failure C6 fixes: without these fields, a
    // webhook consumer keyed on (plugin, metric) could not tell these two
    // fundamentally different situations -- one a real outage, one a
    // certificate renewal reminder -- apart at all.
    assert_ne!(
        (uptime_sent[0].plugin.as_str(), uptime_sent[0].metric.as_str()),
        (tls_sent[0].plugin.as_str(), tls_sent[0].metric.as_str()),
        "an uptime outage and a tls expiry must be distinguishable by (plugin, metric), not just prose"
    );
}

/// Fails the first `fail_first` sends, then succeeds.
struct FlakyNotifier {
    attempts: std::sync::Mutex<usize>,
    fail_first: usize,
    delivered: std::sync::Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl Notifier for FlakyNotifier {
    fn name(&self) -> &str {
        "flaky"
    }
    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        let mut n = self.attempts.lock().expect("lock");
        *n += 1;
        if *n <= self.fail_first {
            return Err(NotifyError::Transport("flaky".into(), "503".into()));
        }
        self.delivered
            .lock()
            .expect("lock")
            .push(event.state_change().expect("a state change").to.to_string());
        Ok(())
    }
}

#[tokio::test]
async fn a_transient_webhook_failure_is_eventually_retried() {
    let mut target = sample_target();
    target.alert_cooldown = Duration::from_millis(1);

    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Down {
        reason: DownReason::ResponseTimeout,
    }]));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let flaky = Arc::new(FlakyNotifier {
        attempts: std::sync::Mutex::new(0),
        fail_first: 2,
        delivered: std::sync::Mutex::new(Vec::new()),
    });
    let notifiers: Vec<Arc<dyn Notifier>> = vec![flaky.clone()];

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..20 {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
        // Retries are now paced by `last_alarm_attempt_at` against the
        // cooldown (1ms here), so real wall-clock time must actually pass
        // between attempts for a retry to be due — a tight loop with no
        // delay would otherwise stay inside the same cooldown window for
        // its whole run on a fast machine.
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let delivered = flaky.delivered.lock().expect("lock").clone();
    assert!(
        !delivered.is_empty(),
        "a webhook broken for only the first 2 attempts must eventually receive the alert"
    );
}

#[tokio::test]
async fn a_healthy_target_does_not_alert_repeatedly() {
    let target = sample_target();
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }]));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..20 {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
    }

    assert!(
        notifier.sent().is_empty(),
        "a target that is simply healthy must never alert, got {:?}",
        notifier.sent().len()
    );
}

/// A webhook that never succeeds.
struct DeadNotifier {
    attempts: std::sync::Mutex<usize>,
}

#[async_trait::async_trait]
impl Notifier for DeadNotifier {
    fn name(&self) -> &str {
        "dead"
    }
    async fn send(&self, _event: &AlertEvent) -> Result<(), NotifyError> {
        *self.attempts.lock().expect("lock") += 1;
        Err(NotifyError::Transport(
            "dead".into(),
            "connection refused".into(),
        ))
    }
}

#[tokio::test]
async fn a_dead_webhook_is_not_hammered_every_probe() {
    // An undelivered alarm backs off: the wait before a retry is as long as
    // it had already been trying at its last attempt, capped at the
    // cooldown. The outage was confirmed 10 minutes ago, so an alarm last
    // attempted 2 minutes ago (trying for 8) is not due for 6 more minutes,
    // and one attempted 6 minutes ago (trying for 4) is due once.
    let target = sample_target(); // alert_cooldown = 900s
    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Down {
        reason: DownReason::ResponseTimeout,
    }]));
    let seeded = |attempted_ago: chrono::Duration| {
        let now = chrono::Utc::now();
        let since = now - chrono::Duration::minutes(10);
        let mut state = TargetState::unknown(since);
        state.state = HealthState::Down;
        state.consecutive_failures = 3;
        state.streak_since = Some(since - chrono::Duration::minutes(1));
        state.outage_since = state.streak_since;
        state.last_alarm_attempt_at = Some(now - attempted_ago);
        state
    };
    const PROBES: usize = 10;

    for (attempted_ago, expected) in [(2, 0), (6, 1)] {
        let store: Arc<dyn Store> = Arc::new(FakeStore::new());
        store
            .save_state(&key, &seeded(chrono::Duration::minutes(attempted_ago)))
            .await
            .expect("seed state");
        let dead = Arc::new(DeadNotifier {
            attempts: std::sync::Mutex::new(0),
        });
        let notifiers: Vec<Arc<dyn Notifier>> = vec![dead.clone()];

        for _ in 0..PROBES {
            probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
        }

        let attempts = *dead.attempts.lock().expect("lock");
        assert!(
            attempts < PROBES,
            "a dead webhook was attempted {attempts} times in {PROBES} probes"
        );
        assert_eq!(
            attempts, expected,
            "last attempted {attempted_ago} minutes into a 10-minute outage"
        );
    }
}

#[tokio::test]
async fn a_fresh_outage_alarms_immediately_despite_the_attempt_gate() {
    let target = sample_target();

    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Down {
        reason: DownReason::ResponseTimeout,
    }]));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..4 {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
    }

    assert_eq!(
        notifier.sent().len(),
        1,
        "the first alarm of an outage must fire immediately, exactly once"
    );
}

/// Fails only the `nth` send (1-based) and records the state change of every
/// attempt.
struct FailsNth {
    nth: usize,
    attempts: std::sync::Mutex<Vec<beacon_core::state::StateChange>>,
}

impl FailsNth {
    fn new(nth: usize) -> Self {
        Self {
            nth,
            attempts: std::sync::Mutex::new(Vec::new()),
        }
    }
    fn attempts(&self) -> Vec<beacon_core::state::StateChange> {
        self.attempts.lock().expect("lock").clone()
    }
}

#[async_trait::async_trait]
impl Notifier for FailsNth {
    fn name(&self) -> &str {
        "fails-nth"
    }
    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        let mut attempts = self.attempts.lock().expect("lock");
        attempts.push(event.state_change().expect("a state change").clone());
        if attempts.len() == self.nth {
            return Err(NotifyError::Transport("fails-nth".into(), "503".into()));
        }
        Ok(())
    }
}

#[tokio::test]
async fn a_later_outage_whose_alarm_failed_is_retried() {
    // Outage 1's alarm and its recovery are delivered, so `last_alert_at` is
    // set. Outage 2's alarm (the third send) fails: a later probe of the
    // same outage must retry it, not treat the old delivery as this one.
    let mut target = sample_target();
    target.alert_cooldown = Duration::ZERO;
    let refused = || Outcome::Down {
        reason: DownReason::ConnectRefused,
    };
    let up = || Outcome::Up { status: 200 };
    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![
        refused(),
        refused(),
        refused(),
        up(),
        up(),
        refused(),
        refused(),
        refused(),
        refused(),
        refused(),
    ]));
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifier = Arc::new(FailsNth::new(3));
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];

    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    for _ in 0..10 {
        probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;
    }

    let alarms = notifier.attempts();
    assert_eq!(
        alarms.len(),
        4,
        "outage 1, its recovery, outage 2's failed alarm, then one retry: {alarms:?}"
    );
    assert_eq!(alarms[3].to, HealthState::Down);
    assert_eq!(alarms[3].reason, Some(DownReason::ConnectRefused));
}

/// A key that is Down since `since_ago`, whose last delivered alert (outage
/// 1's recovery) went out `alerted_ago`, and whose last alarm attempt (outage
/// 1's alarm) was 30 minutes ago. Outage 2's alarm was never attempted: the
/// cooldown suppressed it.
async fn seed_suppressed_outage(
    store: &Arc<dyn Store>,
    key: &TargetKey,
    since_ago: chrono::Duration,
    alerted_ago: chrono::Duration,
) {
    let now = chrono::Utc::now();
    let mut state = TargetState::unknown(now - since_ago);
    state.state = HealthState::Down;
    state.consecutive_failures = 3;
    state.last_alert_at = Some(now - alerted_ago);
    state.last_alarm_attempt_at = Some(now - chrono::Duration::minutes(30));
    store.save_state(key, &state).await.expect("seed state");
}

#[tokio::test]
async fn a_down_alarm_suppressed_by_the_cooldown_goes_out_once_it_passes() {
    let target = sample_target(); // alert_cooldown = 900s
    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    seed_suppressed_outage(
        &store,
        &key,
        chrono::Duration::minutes(9),
        chrono::Duration::minutes(16),
    )
    .await;

    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Down {
        reason: DownReason::ResponseTimeout,
    }]));
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
    probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;

    let sent = notifier.sent();
    assert_eq!(
        sent.len(),
        1,
        "the cooldown delays outage 2's alarm, it must not drop it"
    );
    assert_eq!(
        sent[0].state_change().expect("a state change").to,
        HealthState::Down
    );
}

#[tokio::test]
async fn a_suppressed_down_alarm_waits_out_the_cooldown_from_the_last_delivery() {
    // Control for the retry's pacing: the last delivery (a recovery) was 5
    // minutes ago, inside the 15-minute cooldown, so the retry of the
    // suppressed alarm must wait even though the last attempt is older.
    let target = sample_target(); // alert_cooldown = 900s
    let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    seed_suppressed_outage(
        &store,
        &key,
        chrono::Duration::minutes(4),
        chrono::Duration::minutes(5),
    )
    .await;

    let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![Outcome::Down {
        reason: DownReason::ResponseTimeout,
    }]));
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
    probe_once(&key, &target, &metric, &store, &notifiers, None, None).await;

    assert!(
        notifier.sent().is_empty(),
        "a flapping target must not re-alarm inside the cooldown of its last alert"
    );
}
