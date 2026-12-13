//! Bounded, versioned policy expression. One atomic word, no locks or allocation
//! on the worker. A program can only increase the native service margin.
use std::sync::atomic::{AtomicU64, Ordering};
const BUDGET: u8 = 1;
const SLACK: u8 = 2;
const ADD: u8 = 3;
const SUB: u8 = 4;
const MIN: u8 = 5;
const MAX: u8 = 6;
const HALF: u8 = 7;
const CONSTANT: u8 = 128;
const MAX_OPS: usize = 8;
static ACTIVE: PolicySlot = PolicySlot(AtomicU64::new(0));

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
struct PolicySlot(AtomicU64);
impl PolicySlot {
    fn load(&self, source: &str) -> Result<(), &'static str> {
        let program = Program::compile(source)?;
        self.0.store(program.0, Ordering::Release);
        Ok(())
    }
    fn reset(&self) {
        self.0.store(0, Ordering::Release);
    }
    fn source(&self) -> Option<String> {
        Program(self.0.load(Ordering::Acquire)).source()
    }
    fn required(&self, budget: u64, slack: impl FnOnce() -> u64) -> u64 {
        let program = Program(self.0.load(Ordering::Acquire));
        if program.0 == 0 {
            budget
        } else {
            program.required(budget, slack())
        }
    }
}
pub(crate) fn load(source: &str) -> Result<(), &'static str> {
    ACTIVE.load(source)
}
pub(crate) fn reset() {
    ACTIVE.reset();
}
pub(crate) fn source() -> Option<String> {
    ACTIVE.source()
}
/// Freeze once per combined latch and reuse at the final ioctl gate.
/// Built-in mode does not sample an extra clock.
pub(crate) fn required_budget(budget: u64, slack: impl FnOnce() -> u64) -> u64 {
    ACTIVE.required(budget, slack)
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
        let slot = PolicySlot(AtomicU64::new(0));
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
        let slot = PolicySlot(AtomicU64::new(0));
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
    #[ignore = "manual optimized microbenchmark, no timing threshold"]
    fn benchmark_policy_evaluation() {
        use std::{hint::black_box, time::Instant};
        let slot = PolicySlot(AtomicU64::new(0));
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
