# Typhon agent instructions

## Shell commands: always `rtk`

Prefix every shell command with `rtk`. It filters the output so it uses fewer
tokens and keeps the useful part (errors, failures, summaries).

```bash
rtk git status
rtk git diff
rtk cargo check
rtk cargo test --lib -- <filter>
rtk grep -rn -e "pattern" src
```

- `rtk proxy <cmd>` runs a command without filtering, for when the full raw
  output is needed (exact logs, binary-ish output).
- `rtk gain` shows how much it saved.

## Code navigation: codebase-memory MCP first

The repository is indexed as graph project `home-agony-GitHub-Typhon`. Use the
graph before reading or grepping whole files:

| Need | Tool |
|---|---|
| Find a function, struct, method or field by name | `search_graph` (name or pattern) |
| Who calls X / what X calls / impact of changing X | `trace_path` |
| Read the source of one symbol | `get_code_snippet` (qualified name from `search_graph`) |
| Multi-hop structural questions | `query_graph` (Cypher) |
| Module overview | `get_architecture`, `get_file_outline` |
| Literal text, configs, non-Rust files | `search_code` or `rtk grep` |

Typical flow: `search_graph` → `trace_path` → `get_code_snippet`, then read
only the lines you need. Call `check_index_coverage` for files you rely on; if
the index misses lines, read them directly. The index refreshes itself for this
project.

In Claude Code these tools are deferred: load them with ToolSearch first
(`select:mcp__codebase-memory-mcp__search_graph,...`).
