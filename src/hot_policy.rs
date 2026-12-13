//! Bounded hot-reload policy modules. Each reader loads one atomic word;
//! management and bounded rollback are outside the frame/worker hot path.
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
const BUDGET: u8 = 1;
const SLACK: u8 = 2;
const ADD: u8 = 3;
const SUB: u8 = 4;
const MIN: u8 = 5;
const MAX: u8 = 6;
const HALF: u8 = 7;
const CONSTANT: u8 = 128;
const MAX_OPS: usize = 8;

#[derive(Clone, Copy)]
struct Program(u64);
impl Program {
    fn compile(source: &str) -> Result<Self, &'static str> {
        if source.len() > 256 {
            return Err("program too long");
        }
        let mut bytes = [0; MAX_OPS];
        let mut depth = 0usize;
        for (i, token) in source.split_ascii_whitespace().enumerate() {
            if i == MAX_OPS {
                return Err("at most eight instructions");
            }
            let (op, inputs) = match token {
                "budget" => (BUDGET, 0),
                "slack" => (SLACK, 0),
                "add" => (ADD, 2),
                "sub" => (SUB, 2),
                "min" => (MIN, 2),
                "max" => (MAX, 2),
                "half" => (HALF, 1),
                _ => {
                    let value = token
                        .strip_prefix("us:")
                        .ok_or("unknown instruction")?
                        .parse::<u64>()
                        .map_err(|_| "invalid constant")?;
                    if value > 12700 || value % 100 != 0 {
                        return Err("constant must be 0..12700 us, in 100 us steps");
                    }
                    (CONSTANT | (value / 100) as u8, 0)
                }
            };
            if depth < inputs {
                return Err("stack underflow");
            }
            depth = depth - inputs + 1;
            bytes[i] = op;
        }
        if depth != 1 {
            return Err("program must leave exactly one value");
        }
        Ok(Self(u64::from_le_bytes(bytes)))
    }
    fn required(self, budget: u64, slack: u64) -> u64 {
        if self.0 == 0 {
            return budget;
        }
        let mut stack = [0u64; MAX_OPS];
        let mut depth = 0;
        for op in self.0.to_le_bytes() {
            match op {
                0 => break,
                BUDGET | SLACK | CONSTANT..=255 => {
                    stack[depth] = match op {
                        BUDGET => budget,
                        SLACK => slack,
                        _ => u64::from(op & 127) * 100_000,
                    };
                    depth += 1;
                }
                HALF => stack[depth - 1] /= 2,
                _ => {
                    let rhs = stack[depth - 1];
                    let lhs = &mut stack[depth - 2];
                    *lhs = match op {
                        ADD => lhs.saturating_add(rhs),
                        SUB => lhs.saturating_sub(rhs),
                        MIN => (*lhs).min(rhs),
                        MAX => (*lhs).max(rhs),
                        _ => unreachable!("validated opcode"),
                    };
                    depth -= 1;
                }
            }
        }
        stack[0].max(budget)
    }
    fn source(self) -> Option<String> {
        if self.0 == 0 {
            return None;
        }
        Some(
            self.0
                .to_le_bytes()
                .into_iter()
                .take_while(|op| *op != 0)
                .map(|op| match op {
                    BUDGET => "budget".into(),
                    SLACK => "slack".into(),
                    ADD => "add".into(),
                    SUB => "sub".into(),
                    MIN => "min".into(),
                    MAX => "max".into(),
                    HALF => "half".into(),
                    _ => format!("us:{}", u64::from(op & 127) * 100),
                })
                .collect::<Vec<String>>()
                .join(" "),
        )
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Module {
    Cursor,
    Scheduler,
    Pacing,
    Graph,
}
impl Module {
    pub fn parse(value: &str) -> Result<Self, &'static str> {
        match value {
            "cursor" => Ok(Self::Cursor),
            "scheduler" => Ok(Self::Scheduler),
            "pacing" => Ok(Self::Pacing),
            "graph" => Ok(Self::Graph),
            _ => Err("unknown policy module"),
        }
    }
    pub const fn name(self) -> &'static str {
        match self {
            Self::Cursor => "cursor",
            Self::Scheduler => "scheduler",
            Self::Pacing => "pacing",
            Self::Graph => "graph",
        }
    }
    fn slot(self) -> &'static PolicySlot {
        match self {
            Self::Cursor => &CURSOR,
            Self::Scheduler => &SCHEDULER,
            Self::Pacing => &PACING,
            Self::Graph => &GRAPH,
        }
    }
    fn compile(self, source: &str) -> Result<u64, &'static str> {
        if self != Self::Graph {
            return Ok(Program::compile(source)?.0);
        }
        // Graph policy may only veto incremental refresh; it cannot force
        // an unqualified graph or change the semantics of an exact cache hit.
        match source {
            "full" => Ok(1),
            _ => {
                let limit = source
                    .strip_prefix("max-rects=")
                    .ok_or("graph expects full or max-rects=N")?
                    .parse::<u64>()
                    .map_err(|_| "invalid graph limit")?;
                if limit > 4096 {
                    return Err("graph limit exceeds 4096");
                }
                Ok(limit + 2)
            }
        }
    }
    fn describe(self, word: u64) -> Option<String> {
        if self != Self::Graph {
            return Program(word).source();
        }
        match word {
            0 => None,
            1 => Some("full".into()),
            n => Some(format!("max-rects={}", n - 2)),
        }
    }
    pub fn snapshot(self) -> Snapshot {
        self.slot().snapshot(self)
    }
    pub fn load(self, source: &str, expected: Option<u64>) -> Result<Snapshot, &'static str> {
        let word = self.compile(source)?;
        self.slot().update(self, Change::Set(word), expected)
    }
    pub fn reset(self, expected: Option<u64>) -> Result<Snapshot, &'static str> {
        self.slot().update(self, Change::Set(0), expected)
    }
    pub fn rollback(self, expected: Option<u64>) -> Result<Snapshot, &'static str> {
        self.slot().update(self, Change::Rollback, expected)
    }
}
#[derive(Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub module: &'static str,
    pub generation: u64,
    pub source: Option<String>,
    pub rollback_available: bool,
}
struct History {
    generation: u64,
    previous: Option<u64>,
}
enum Change {
    Set(u64),
    Rollback,
}
struct PolicySlot {
    active: AtomicU64,
    history: Mutex<History>,
}
static CURSOR: PolicySlot = PolicySlot::new();
static SCHEDULER: PolicySlot = PolicySlot::new();
static PACING: PolicySlot = PolicySlot::new();
static GRAPH: PolicySlot = PolicySlot::new();
impl PolicySlot {
    const fn new() -> Self {
        Self {
            active: AtomicU64::new(0),
            history: Mutex::new(History {
                generation: 0,
                previous: None,
            }),
        }
    }
    fn snapshot_locked(&self, module: Module, history: &History) -> Snapshot {
        Snapshot {
            module: module.name(),
            generation: history.generation,
            source: module.describe(self.active.load(Ordering::Relaxed)),
            rollback_available: history.previous.is_some(),
        }
    }
    fn snapshot(&self, module: Module) -> Snapshot {
        let history = self.history.lock().unwrap_or_else(|p| p.into_inner());
        self.snapshot_locked(module, &history)
    }
    fn update(
        &self,
        module: Module,
        change: Change,
        expected: Option<u64>,
    ) -> Result<Snapshot, &'static str> {
        let mut h = self.history.lock().unwrap_or_else(|p| p.into_inner());
        if expected.is_some_and(|g| g != h.generation) {
            return Err("stale module generation");
        }
        let old = self.active.load(Ordering::Relaxed);
        let new = match change {
            Change::Set(word) => word,
            Change::Rollback => h.previous.ok_or("no rollback available")?,
        };
        if new != old {
            let generation = h
                .generation
                .checked_add(1)
                .ok_or("module generation exhausted")?;
            h.previous = Some(old);
            h.generation = generation;
            self.active.store(new, Ordering::Release);
        }
        Ok(self.snapshot_locked(module, &h))
    }
    fn required(&self, budget: u64, slack: impl FnOnce() -> u64) -> u64 {
        let program = Program(self.active.load(Ordering::Acquire));
        if program.0 == 0 {
            budget
        } else {
            program.required(budget, slack())
        }
    }
    fn bounded_margin(&self, budget: u64, slack: u64, cap: u64) -> u64 {
        self.required(budget, || slack)
            .min(budget.saturating_add(cap))
    }
    fn permits_incremental(&self, rects: usize) -> bool {
        match self.active.load(Ordering::Acquire) {
            0 => true,
            1 => false,
            n => rects as u64 <= n - 2,
        }
    }
    #[cfg(test)]
    fn load(&self, source: &str) -> Result<(), &'static str> {
        self.update(
            Module::Cursor,
            Change::Set(Program::compile(source)?.0),
            None,
        )
        .map(|_| ())
    }
    #[cfg(test)]
    fn reset(&self) {
        self.update(Module::Cursor, Change::Set(0), None).unwrap();
    }
    #[cfg(test)]
    fn source(&self) -> Option<String> {
        self.snapshot(Module::Cursor).source
    }
}
/// One snapshot per combined latch; native budget remains a lower bound.
pub fn cursor_budget(budget: u64, slack: impl FnOnce() -> u64) -> u64 {
    CURSOR.required(budget, slack)
}
/// Extra margin only, capped to avoid indefinite render deferral.
pub fn scheduler_margin(budget: u64, refresh: u64) -> u64 {
    SCHEDULER.bounded_margin(
        budget,
        refresh.saturating_sub(budget),
        refresh.min(2_000_000),
    )
}
/// Only fresh reactive risk estimates use this; physical claims stay native.
pub fn pacing_floor(budget: u64, slack: u64, refresh: u64) -> u64 {
    PACING.bounded_margin(budget, slack, refresh.min(2_000_000))
}
pub fn graph_permits_incremental(rects: usize) -> bool {
    GRAPH.permits_incremental(rects)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policy_never_weakens_native_budget() {
        assert_eq!(
            Program::compile("budget us:200 add")
                .unwrap()
                .required(300_000, 1_000_000),
            500_000
        );
        assert_eq!(
            Program::compile("slack half budget max")
                .unwrap()
                .required(300_000, 2_000_000),
            1_000_000
        );
        assert_eq!(
            Program::compile("us:0").unwrap().required(300_000, 0),
            300_000
        );
        assert_eq!(
            Program::compile("budget us:100 add")
                .unwrap()
                .required(u64::MAX, 0),
            u64::MAX
        );
        assert_eq!(
            Program::compile("budget us:900 sub")
                .unwrap()
                .required(100, 0),
            100
        );
    }
    #[test]
    fn malformed_programs_fail() {
        for s in [
            "",
            "add",
            "budget slack",
            "us:1",
            "us:12800",
            "budget jump",
            "budget half half half half half half half half",
        ] {
            assert!(Program::compile(s).is_err(), "{s}");
        }
    }
    #[test]
    fn atomic_reload_and_reset() {
        let slot = PolicySlot::new();
        assert_eq!(
            slot.required(200_000, || panic!("disabled must not sample")),
            200_000
        );
        slot.load("budget us:300 add").unwrap();
        assert_eq!(slot.source().as_deref(), Some("budget us:300 add"));
        assert!(slot.load("bad").is_err());
        assert_eq!(slot.required(200_000, || 1_000_000), 500_000);
        slot.reset();
        assert_eq!(slot.source(), None);
    }
    #[test]
    fn concurrent_reloads_publish_only_complete_programs() {
        let slot = PolicySlot::new();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for _ in 0..100_000 {
                    slot.load("budget us:300 add").unwrap();
                    slot.load("budget us:700 add").unwrap();
                    slot.reset();
                }
            });
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..100_000 {
                        assert!(matches!(
                            slot.required(200_000, || 1_000_000),
                            200_000 | 500_000 | 900_000
                        ));
                    }
                });
            }
        });
    }
    #[test]
    fn generation_and_rollback_are_transactional() {
        let slot = PolicySlot::new();
        let a = slot
            .update(
                Module::Cursor,
                Change::Set(Program::compile("budget us:300 add").unwrap().0),
                Some(0),
            )
            .unwrap();
        assert_eq!(a.generation, 1);
        assert!(a.rollback_available);
        assert!(
            slot.update(Module::Cursor, Change::Set(0), Some(0))
                .is_err()
        );
        assert_eq!(slot.snapshot(Module::Cursor), a);
        let b = slot
            .update(Module::Cursor, Change::Rollback, Some(1))
            .unwrap();
        assert_eq!(b.generation, 2);
        assert_eq!(b.source, None);
        let c = slot
            .update(Module::Cursor, Change::Rollback, Some(2))
            .unwrap();
        assert_eq!(c.source, a.source);
        assert_eq!(c.generation, 3);
        assert_eq!(
            slot.update(
                Module::Cursor,
                Change::Set(Program::compile("budget us:300 add").unwrap().0),
                Some(3)
            )
            .unwrap(),
            c
        );
    }
    #[test]
    fn bounded_margin_and_graph_veto_preserve_host_authority() {
        let timing = PolicySlot::new();
        timing
            .update(
                Module::Pacing,
                Change::Set(Program::compile("us:12700").unwrap().0),
                None,
            )
            .unwrap();
        assert_eq!(timing.bounded_margin(300_000, 0, 2_000_000), 2_300_000);
        let graph = PolicySlot::new();
        assert!(graph.permits_incremental(100));
        graph
            .update(
                Module::Graph,
                Change::Set(Module::Graph.compile("max-rects=3").unwrap()),
                None,
            )
            .unwrap();
        assert!(graph.permits_incremental(3));
        assert!(!graph.permits_incremental(4));
        graph
            .update(
                Module::Graph,
                Change::Set(Module::Graph.compile("full").unwrap()),
                None,
            )
            .unwrap();
        assert!(!graph.permits_incremental(0));
        assert!(Module::Graph.compile("max-rects=4097").is_err());
        graph.update(Module::Graph, Change::Rollback, None).unwrap();
        assert!(graph.permits_incremental(3));
    }
    #[test]
    #[ignore = "manual optimized microbenchmark, no timing threshold"]
    fn benchmark_policy_evaluation() {
        use std::{hint::black_box, time::Instant};
        let slot = PolicySlot::new();
        let iterations = 2_000_000;
        for source in [
            None,
            Some("budget us:200 add"),
            Some("slack half budget max"),
        ] {
            if let Some(source) = source {
                slot.load(source).unwrap();
            }
            let start = Instant::now();
            for _ in 0..iterations {
                black_box(slot.required(black_box(300_000), || black_box(1_000_000)));
            }
            println!(
                "{source:?}: {:.2} ns/evaluation",
                start.elapsed().as_nanos() as f64 / iterations as f64
            );
        }
    }
}
