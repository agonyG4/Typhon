# Documentation review - 2026-12-20

## Scope

Reviewed HEAD e18daee2 and the existing dirty working tree. Enumerated and mechanically inspected all 120 Markdown documents (including this report, generated inventory and command index). Cross-checked current contracts against source, Cargo.lock, local protocol XML, parser definitions and selected implementation/test paths. Historical measurements, plans and specs were preserved; this is not a manual line-by-line audit of all Rust or all historical benchmark claims.

## Corrections

- Native vs explicit headless runtime, experimental secondary heads, XWayland Satellite default, KMS force semantics and actual color-management limitations.
- Private toplevel v5, icon lifecycle and positioned restore; public/private effect boundaries and current Liquid Glass lens. No Gaussian blur contract.
- Color representation default vs experimental YCbCr, Cargo feature relationships, screencopy DMA-BUF capability and local XML-generator inventory.
- Native agent authorization vs independent workspace isolation; distinct CLI grammars; complete wire command inventory.
- Removed CPU saturation probe link replaced by historical Git provenance; dated qualification/plan caveats added.
- Updated source layout diagnostic and shared Astrea architecture navigation.

## Static verification

- 65 global interface versions match both the compliance matrix and source manifest.
- Nine Astrea XML manager versions match source constants and current hashes.
- 82 control command variants indexed from the Rust source; enumeration is not runtime qualification.
- All documentation local paths and Obsidian wikilinks checked; git diff --check run.
- Source layout check still fails with 148 existing size violations: 101 production-limit files, 41 test-limit files and 6 module facades. Limits unchanged.

## Outstanding evidence

The deleted CPU probe still has a tracked historical test importing the absent module; restoring or retiring that test is a separate code/tooling task. No Rust build, automated Rust suite, live session, native hardware or graphical quality qualification was run during this documentation review. No production code, runtime, installed binaries or commits were changed. Current claims must be refreshed after concurrent source changes. See [known issues](KNOWN_ISSUES.md) and [source layout](SOURCE_LAYOUT.md).
