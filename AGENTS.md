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

<!-- astrea-architecture:start -->
## Shared Astrea architecture context

For Astrea tasks, first read the shared vault at ../Astrea-Architecture/00-Start/START.md (local fallback: /home/agony/GitHub/Astrea-Architecture/00-Start/START.md), then 00-Start/Agent-Contract.md and the relevant component note (Typhon.md) in the vault. Resolve the sibling path from the repository root, not the current subdirectory. Load only relevant notes and verify actual source and repository instructions. If the vault is inaccessible, use this repo's README and docs and report the missing context. Update relevant vault notes when architectural contracts change.
<!-- astrea-architecture:end -->

<!-- astrea-rust-first:start -->
## Mandatory Rust-first architecture
New first-party production backends, domain logic, policies, state machines, persistence and system services must use Rust. QML owns presentation; CXX-Qt and necessary native ABI/Qt glue must stay thin. Existing C++/Python backend code is migration debt, not precedent; scripts remain valid for tooling/build/test/packaging. Do not introduce a non-Rust backend without explicit owner approval. Migrate incrementally and preserve behavior/contracts. Read ../Astrea-Architecture/03-Engineering/Rust-First-Policy.md.
<!-- astrea-rust-first:end -->

## Typhon documentation entry point

Read docs/README.md for the current topic index. Treat parser defaults, protocol XML and live source wiring as authoritative; preserve historical qualification evidence rather than rewriting it as current. Maintain docs and the relevant shared vault note alongside contract changes.
