# Typhon — Agent Instructions

## Tools

- Use RTK for shell commands and codebase-memory MCP for code navigation, if available.

## Engineering

- Prioritize correctness, reliability, low latency, consistent frame pacing, resource efficiency, and maintainability.
- Fix root causes rather than masking symptoms.
- Avoid unnecessary allocations, copies, locks, wakeups, abstractions, and dependencies.
- Disabled features must have negligible runtime overhead.
- Preserve modular boundaries and reuse existing infrastructure.
- Prefer runtime capability detection over hardware-specific assumptions.
- Adopt modern technologies when they provide demonstrable benefits.
- Consult upstream specifications and other compositor implementations when relevant.

## Implementation and review

- Understand affected execution paths before making changes.
- After every implementation, review the changes for bugs, regressions, architectural weaknesses, and optimization opportunities.
- Fix identified issues and apply justified optimizations rather than merely reporting them.
- Revalidate changes and repeat the review after significant corrections.
- Avoid speculative optimizations and unrelated refactoring.

## Validation

- Preserve protocol correctness, synchronization, buffer ownership, damage tracking, and presentation semantics.
- Run relevant formatting, compilation, and tests.
- Benchmark performance-sensitive changes against equivalent baselines.
- Investigate regressions before declaring completion.
- Evaluate feature maturity through evidence, not labels.
- Distinguish compilation, testing, and runtime qualification.
- Report verified results and remaining limitations concisely. Never claim unverified improvements.

## Repository

- Preserve unrelated changes.
- Keep implementations and commits focused and cohesive.
- Follow existing project conventions.
