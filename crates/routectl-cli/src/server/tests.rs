use super::*;

#[test]
fn is_loopback_covers_full_127_range() {
    // Arrange + Act + Assert
    assert!(is_loopback("127.0.0.1"));
    assert!(is_loopback("127.0.0.2"));
    assert!(is_loopback("127.255.255.254"));
    assert!(is_loopback("::1"));
    assert!(is_loopback("localhost"));
    assert!(!is_loopback("0.0.0.0"));
    assert!(!is_loopback("192.168.1.1"));
    assert!(!is_loopback("not-an-address"));
}

#[test]
fn is_loopback_handles_ipv4_mapped_ipv6() {
    // Arrange + Act + Assert: IPv4-mapped IPv6 addresses
    // (::ffff:127.x.x.x) must be treated as loopback; non-loopback
    // IPv4-mapped addresses must not be.
    assert!(is_loopback("::ffff:127.0.0.1"));
    assert!(!is_loopback("::ffff:192.168.1.1"));
}

/// Every state stays alive until the count, so a thread that lives as long as
/// its state is still there to be counted.
#[cfg(target_os = "linux")]
#[test]
fn a_test_state_starts_no_thread() {
    crate::test_child::in_child(
        module_path!(),
        "a_test_state_starts_no_thread",
        &[],
        |_home| {
            const STATES: usize = 64;
            let threads = || {
                std::fs::read_dir("/proc/self/task")
                    .expect("list this process's threads")
                    .count()
            };
            let before = threads();

            let states: Vec<_> = (0..STATES)
                .map(|_| {
                    let router = Router::new(Arc::new(routectl_router::Config::default()));
                    AppState::for_test(Arc::new(ArcSwap::from_pointee(router)))
                })
                .collect();
            let after = threads();

            assert_eq!(
                after,
                before,
                "{} live states changed the thread count",
                states.len()
            );
        },
    );
}

#[test]
fn a_test_state_counts_a_record_as_enqueued_and_not_lost() {
    let router = Router::new(Arc::new(routectl_router::Config::default()));
    let state = AppState::for_test(Arc::new(ArcSwap::from_pointee(router)));

    state.usage.try_send(routectl_usage::UsageRecord::default());

    let counters = state.usage.counters();
    assert_eq!(
        (
            counters.enqueued(),
            counters.dropped_full(),
            counters.dropped_closed(),
        ),
        (1, 0, 0),
    );
}
