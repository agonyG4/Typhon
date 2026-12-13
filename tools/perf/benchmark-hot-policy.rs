#[path = "../../src/hot_policy.rs"]
mod hot_policy;
use hot_policy::Module;
use std::{hint::black_box, time::Instant};
fn bench(label: &str, mut f: impl FnMut() -> u64) {
    let n = 5_000_000;
    let mut results = [0.0; 5];
    for r in &mut results {
        let start = Instant::now();
        for _ in 0..n {
            black_box(f());
        }
        *r = start.elapsed().as_nanos() as f64 / n as f64;
    }
    results.sort_by(f64::total_cmp);
    println!(
        "{label}: median={:.3} ns/op range={:.3}..{:.3}",
        results[2], results[0], results[4]
    );
}
fn main() {
    for active in [false, true] {
        if active {
            for m in [Module::Cursor, Module::Scheduler, Module::Pacing] {
                m.load("budget us:200 add", None).unwrap();
            }
            Module::Graph.load("max-rects=4", None).unwrap();
        }
        println!("active={active}");
        bench("cursor", || {
            hot_policy::cursor_budget(black_box(300_000), || black_box(6_000_000))
        });
        bench("scheduler", || {
            hot_policy::scheduler_margin(black_box(300_000), black_box(6_000_000))
        });
        bench("pacing", || {
            hot_policy::pacing_floor(
                black_box(300_000),
                black_box(3_000_000),
                black_box(6_000_000),
            )
        });
        bench("graph", || {
            u64::from(hot_policy::graph_permits_incremental(black_box(3)))
        });
    }
}
