//! The `test-util` feature must expose the fakes to integration tests; Tasks 5
//! and 6 build their suites on them. Without the self-referential
//! dev-dependency this file does not compile, which is the point.

use beacon_core::testing::sample_target;

#[test]
fn testing_module_is_reachable_from_integration_tests() {
    assert_eq!(sample_target().failure_threshold, 3);
}
