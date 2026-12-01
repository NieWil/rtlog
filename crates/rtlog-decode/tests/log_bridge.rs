//! The `log` bridge end to end: records written with the `log` crate come
//! out of the decoder next to rtlog's own.

mod common;

#[test]
fn log_records_travel_in_the_rtlog_stream() {
    rtlog::log_bridge::init().unwrap();
    assert!(
        rtlog::log_bridge::init().is_err(),
        "a logger is already set"
    );

    rtlog::set_level(rtlog::Level::Trace);
    log::error!(target: "dep::net", "connect failed: {}", "refused");
    log::warn!("retry {} of {}", 2, 5);
    log::info!(target: "dep::net", "connected in {} ms", 12);
    log::debug!(target: "dep", "state={:?}", Some(3));
    log::trace!(target: "dep", "tick");
    rtlog::info!("own record n={}", 7u8);

    // rtlog's level is the filter, and it can change while the program runs.
    rtlog::set_level(rtlog::Level::Warn);
    assert!(!log::log_enabled!(log::Level::Info));
    assert!(log::log_enabled!(log::Level::Warn));
    log::info!("filtered");
    log::logger().log(
        &log::Record::builder()
            .level(log::Level::Info)
            .args(format_args!("filtered too"))
            .build(),
    );
    rtlog::set_level(rtlog::Level::Trace);

    // A long message and a long target are cut, not dropped.
    let long = "m".repeat(300);
    let target = "t".repeat(300);
    log::info!(target: &target, "{long}");
    log::logger().flush();

    let d = common::decode_text(&common::drain_all());
    let messages = common::messages(&d);
    assert_eq!(
        messages[..6],
        [
            "dep::net: connect failed: refused",
            "log_bridge: retry 2 of 5",
            "dep::net: connected in 12 ms",
            "dep: state=Some(3)",
            "dep: tick",
            "own record n=7",
        ]
    );
    assert_eq!(messages.len(), 7, "{messages:?}");
    let cut = &messages[6];
    assert!(
        cut.starts_with(&format!("{}: {}", "t".repeat(100), "m".repeat(127))),
        "{cut}"
    );
    assert!(!cut.contains(&"m".repeat(128)), "{cut}");
    assert!(cut.ends_with('…'), "a cut string is marked: {cut}");
    assert_eq!(d.dropped, 0);

    // Each record kept its level.
    for (level, text) in [
        ("ERROR", "connect failed"),
        ("WARN", "retry 2 of 5"),
        ("INFO", "connected in 12 ms"),
        ("DEBUG", "state=Some(3)"),
        ("TRACE", "dep: tick"),
    ] {
        assert!(
            d.text
                .lines()
                .any(|l| l.contains(level) && l.contains(text)),
            "{level} {text}:\n{}",
            d.text
        );
    }
}
