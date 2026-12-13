//! Dedicated test process: global policy mutation cannot affect other suites.
use oblivion_one::hot_policy::{self, Module};

#[test]
fn independently_reload_all_four_live_policy_hooks() {
    for module in [
        Module::Cursor,
        Module::Scheduler,
        Module::Pacing,
        Module::Graph,
    ] {
        assert_eq!(module.snapshot().generation, 0);
        assert_eq!(module.snapshot().source, None);
    }
    let c = Module::Cursor.load("budget us:200 add", Some(0)).unwrap();
    let s = Module::Scheduler
        .load("budget us:300 add", Some(0))
        .unwrap();
    let p = Module::Pacing.load("budget us:400 add", Some(0)).unwrap();
    let g = Module::Graph.load("max-rects=3", Some(0)).unwrap();
    assert_eq!(hot_policy::cursor_budget(500_000, || 6_000_000), 700_000);
    assert_eq!(hot_policy::scheduler_margin(500_000, 6_000_000), 800_000);
    assert_eq!(
        hot_policy::pacing_floor(500_000, 1_000_000, 6_000_000),
        900_000
    );
    assert!(hot_policy::graph_permits_incremental(3));
    assert!(!hot_policy::graph_permits_incremental(4));
    assert!(Module::Cursor.load("invalid", Some(c.generation)).is_err());
    assert!(Module::Scheduler.reset(Some(0)).is_err());
    assert_eq!(Module::Cursor.snapshot(), c);
    assert_eq!(Module::Scheduler.snapshot(), s);
    assert_eq!(Module::Pacing.snapshot(), p);
    assert_eq!(Module::Graph.snapshot(), g);
    Module::Cursor.rollback(Some(c.generation)).unwrap();
    assert_eq!(
        hot_policy::cursor_budget(500_000, || panic!("built-in must not sample")),
        500_000
    );
    assert_eq!(hot_policy::scheduler_margin(500_000, 6_000_000), 800_000);
    Module::Scheduler.reset(Some(s.generation)).unwrap();
    Module::Pacing.reset(Some(p.generation)).unwrap();
    Module::Graph.reset(Some(g.generation)).unwrap();
    assert_eq!(hot_policy::scheduler_margin(500_000, 6_000_000), 500_000);
    assert_eq!(
        hot_policy::pacing_floor(500_000, 1_000_000, 6_000_000),
        500_000
    );
    assert!(hot_policy::graph_permits_incremental(4096));
}
