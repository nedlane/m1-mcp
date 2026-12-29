# m1-mcp

A [Model Context Protocol](https://modelcontextprotocol.io) server that gives AI
agents live access to the MoTeC **M1 script** toolchain. An agent editing
`.m1scr` code can look up M1 language semantics and run the analysers on its own
edits — instead of guessing at builtin signatures and enum spellings, then
shipping code it never checked.

It calls `m1-typecheck`, `m1-lint`, `m1-fmt`, `m1-can` and `m1-eval`
**in-process**, so it is a single self-contained binary with no dependency on
having the CLIs installed on your `PATH`.

## Tools

| Tool | What it does |
| --- | --- |
| `m1_doc_search` | Search the M1 builtin catalogue — library functions, project-object methods, firmware enumerations, package classes, data types — and get ranked matches with signatures and docs. |
| `m1_doc_lookup` | Full detail for one exact builtin name: every overload of a function, all members of an enum, a class summary, or a data type. |
| `m1_typecheck` | Type-check M1 source (inline text or a file path), returning diagnostics with code, severity and line/column. Pass a `Project.m1prj` to enable cross-script and reference-keyword checks and receive a project-load report. |
| `m1_check_project` | Run typecheck, lint and check-only format across every project script in one bounded request, with per-file results, separate project findings and aggregate totals. |
| `m1_completeness` | Report how much of a project's source was analysed, typed and resolved, including opaque references, unmodelled intrinsics, skipped scripts and input-load state. Optional `filter` narrows the reported filenames. |
| `m1_lint` | Lint M1 source with the project-configured `L0xx` rules. Findings include stable rule names and fixability. Optional fix mode returns verified fixed text without writing files. |
| `m1_lint_rule` | Look up one exact `L0xx` code and return its severity, default state, fixability, summary, and full explanation. |
| `m1_format` | Format M1 source to the M1 style, or (in `check_only` mode) just report whether it is already formatted. |
| `m1_symbols` | Load a `Project.m1prj` and list its workspace symbols — channels, parameters, constants, functions, tables, objects — with kind, value type, unit, security and a project-load report. |
| `m1_can` | Inspect a project's CAN setup: every `.m1dbc` module with the bus a script binds it to, every message with its CAN id, and each repeated id judged `same-bus`, `different-bus` or `unknown`. The response also reports project inputs that could not be loaded. |
| `m1_eval_coverage` | Check evaluator support, hardware models, stubs and schedule availability without running the project. |
| `m1_simulate` | Run an inline scenario offline and return a summary. Ask for specific channels to see their last values. |
| `m1_compare_calibration` | Compare parameters, table sites and units in two local `.m1cfg` exports. |
| `m1_change_impact` | Compare two local project revisions, trace potential dependents and optionally run the same scenario on both. |

The `m1_can` handler delegates in-process to the versioned
[`m1-can`](https://github.com/nedlane/m1-can) library. The CLI, MCP server, and
other consumers therefore share one bus-binding and overlap implementation.

For an unsaved buffer, pass its text as `source` and its intended `.m1scr` path
as `context_path`. The typechecker uses that filename to find the script's
project group and backing function. Lint and format use its parent directories
for config discovery. The server never reads source from or writes to
`context_path`; the request's `source` remains authoritative. `context_path` is
invalid with a file `path`, which already supplies both content and context.

### Checking CAN

A `.m1dbc` carries no CAN bus of its own. A script binds it with
`DBC.<Name>.Init(<bus>)` — conventionally all in one `CAN Init` script — and a
DBC that is used but never initialised is M1 Build **Error 1375** (the
`m1-typecheck` **T107** rule). CAN identifiers are therefore *per bus*: the same
id on two different buses is not a conflict.

That is easy to get wrong by reading the `.m1dbc` files alone, which is what
`m1_can` exists for. It reports each module's bus binding (with the `Init` call
site) and classifies every repeated CAN id:

- **`same-bus`** — a real clash: two messages with that id on one bus.
- **`different-bus`** — proven safe. The real EV corpus relies on this:
  `SBG DBC.Init(2)` and `DTI FSIC RL.Init(1)` both declare ids 133/173.
- **`unknown`** — at least one module is uninitialised, or its bus is a symbol
  the project carries no value for, so nothing is proven either way. Report it
  as unknown; do not guess.

A bus argument that names a symbol is **resolved to a number** where the project
knows one — a constant's `.m1prj` `Value`, or a parameter's cell in
`parameters.m1cfg` — and that number is reported as `bus_value`. So AV-M1's
`DBC.Dash.Init(Active Bus)` reads as bus 0 and `DBC.Datalogger.Init(Datalogger
Bus)` as bus 2, rather than two opaque names.

A value that came from the `.m1cfg` is the project's **current calibration**, so
a verdict resting on one is marked `depends_on_calibration: true`: it holds for
the loaded calibration and a retune can change it. Verdicts from literals and
project constants alone are retune-proof. Two modules bound to the *same* symbol
are the same bus either way.

### Project-load reports

Typecheck, project checks, completeness, symbols and CAN inspection include a
`load_report` when given a project. It names the main project,
the discovered parameter configuration, each successfully loaded `.m1dbc`, and
the number of readable scripts. Missing configuration and a project with no DBC
files are separate explicit states.

A malformed main `Project.m1prj` remains a tool error. A malformed auxiliary
DBC or unreadable script does not discard the usable model: the response keeps
the partial result and lists every skipped path with its error. Treat a result
with skipped inputs as partial, even when its diagnostics or CAN overlaps are
otherwise empty.

Discovery treats a nested `Project.m1prj` as a separate project and skips
`.git` and descendant symlinks. It counts excluded projects and links in
`nested_projects` and `skipped_links`. Project markers and file extensions
match without regard to ASCII case. An explicit script path or inline
`context_path` must belong to the selected project. The nearest directory
with a regular `.m1cfg` supplies the calibration. The server prefers the exact
name `parameters.m1cfg`, then case variants, then any other calibration.
It breaks ties by filename in lexical order. The search stops at the repository
root or before an enclosing project, so a versioned subdirectory can use a
shared repository tune.

### Simulating a change

First call `m1_eval_coverage` with `project`. It counts supported constructs,
assumptions, adapter routes, stubs, unsupported operations and trigger roles.
Set `include_names` to inspect the names in each group. Check
`schedule_available` before running a whole project. Coverage describes the
offline model. A successful run means the supplied scenario executed.
Check the observed outputs against your expectations separately.

For example, call `m1_simulate` with these arguments to run a synthetic
controller for three ticks at 100 Hz.

```json
{
  "project": "candidate/Project.m1prj",
  "scenario": {
    "mode": "whole-project",
    "base_rate_hz": 100,
    "duration_s": 0.03,
    "inputs": [
      {"channel": "Root.Bench.Speed", "series": [[0.0, 3.0], [0.02, 5.0]]}
    ]
  }
}
```

The response counts ticks, periodic executions, channels, external sources,
defaulted inputs, hardware routes and virtual CAN and serial transfers.
It omits source paths, channel names, values and bytes by default. Add
`"outputs": ["Root.Bench.Response"]` to request the last recorded value,
sample count and external-source flag for that exact channel.

`scenario` accepts an inline JSON object or TOML string in the pinned
[m1-eval](https://github.com/C-Nucifora/m1-eval) format. Function and cone
modes require `target` and `base_rate_hz`. Whole-project mode can derive the
base rate. Use `can.rx` and `serial.rx` for timed virtual input. The pinned
evaluator cannot model `[simulation]` settings. The server rejects those
requests so they cannot silently run without the requested hardware models.

Use absolute channel paths when possible. Relative names resolve in the
first scheduled function's scope. Each input, override and initial value
must resolve to a scalar. Listing two aliases for the same channel in one
section is an error. An override may replace an input from another section.
Revision comparisons reject scenarios that bind to different paths across
the two projects. All four tools reject duplicate calibration names,
including pairs such as `Bench.Gain` and `Root.Bench.Gain`.

### Comparing tunes and revisions

For `m1_compare_calibration`, pass `before` and `after` paths to existing
`.m1cfg` files. It counts added, removed and modified parameters and tables.
Set `include_names` for changes by symbol. Numeric values use M1 storage
precision. Named enums and Boolean cells retain their text. Units and
storage types matter. Tables are compared by ordered site coordinates.
If the axes change, the report flags that change and omits a cell count.
To share selected scalar values, add `"parameters": ["Root.Bench.Gain"]`.
Project constants and raw table cells stay outside this response.

For `m1_change_impact`, give `before` and `after` paths to two existing
`Project.m1prj` files. The server reads both versions without invoking Git.
Optionally add the same inline `scenario` as above. Set `include_names` to
include relative filenames and symbol names. Results have three sections.

- `edits` records changes in decoded project XML, named components, scripts,
  DBC files and the calibration. Formatting and comment edits can appear here.
- `potential_dependents` follows resolved reads, writes and helper calls in
  each revision separately. It excludes edited scripts from the dependent
  list. This is a static estimate. Dynamic references and unresolved calls
  can hide edges. DBC edits are flagged separately as untraced.
- `observed` is null without a scenario. With a scenario, it compares dense
  channels on identical time grids, ordered CAN and serial transfers and
  periodic executions. Sparse channels and differing grids are listed as
  uncompared. A failed run returns an error identifying the revision.
  No channel values or transfer payloads are returned.

### Analysis completeness and firmware target

Zero diagnostics does not prove that every expression or reference was
understood. `m1_completeness` reports the silent surface directly: scripts
analysed or skipped for syntax/depth, typed expressions, resolved/opaque/
unresolved references, intrinsic calls missing from the catalogue, and
incomplete `when` subjects. The percentages are telemetry, not a pass/fail
gate. Its `load_report` identifies any project inputs omitted from the model.

Doc search, lookup, typecheck, completeness, project checks, evaluator
coverage, simulation and change impact results include
`catalogue_target`, naming the firmware/manual capture behind builtin signatures
and enums. Those tools accept an optional `firmware` assertion. An unavailable
target is rejected before analysis with an invalid-parameters error whose data
lists `known_targets`; the server never silently substitutes another catalogue.

The doc tools cover the toolchain's own **intrinsics catalogue** (the builtins
M1 Build itself resolves against). They do **not** redistribute the proprietary
MoTeC M1 Development Manual.

### Lint fixes and rule details

Path input discovers the same `m1-tools.toml` and `.m1lint.toml` settings as
the CLI. A path matching the configured `exclude` globs is not read, parsed or
fixed; the result has `excluded: true`, empty diagnostics and, when a fix was
requested, an `unchanged` fix outcome. Inline source uses the default rule set.

`m1_lint` accepts `fix: true`. It runs the pinned linter's safe fixed-point
fixer with the same project configuration used to produce the findings. The
diagnostics describe the submitted source, and the separate `fix` result has
one of three explicit outcomes:

- `unchanged`: no enabled fix changed valid source, or syntax errors prevented
  the fixer from running.
- `fixed`: `source` contains the verified fixed text.
- `unsafe`: `error` explains why the linter rejected the rewrite.

A path remains read-only in every case. The server returns text and never
writes it back. Each lint finding includes `name` and `fixable`; parser
diagnostics use `name: "syntax-error"` and `fixable: false`. Both kinds retain
the submitted source identity and exact position and byte ranges.

Call `m1_lint_rule` with an exact uppercase code such as `L004` to get the
stable rule name, default severity, whether it is enabled by default, whether
it is fixable, its one-line summary, and the linter's full explanation.

## Scope and limits

The server reads local files with the permissions of its process. Run it
with trusted projects and clients. Simulation uses a temporary directory
containing only the selected inputs. On Unix the directory and files are
owner-only. The server removes the copy before executing any ticks.
It rejects missing or ambiguous declared scripts and malformed evaluator
inputs. It never writes back to the project or connects to a device.

- Inline source, explicit script reads and inline scenarios have a **2 MiB**
  request limit. Each discovered project input has a **64 MiB** read limit.
- Project discovery accepts up to **2000** scripts per request across both
  revisions of a comparison. It reports an error if traversal would exceed
  the workspace depth bound of 64 levels.
- Whole-project checks return up to **5000** diagnostic and format warning
  records. The default is 100 per file. Truncation is explicit.
- The evaluator retains the full trace in memory even for a summary. Choose
  a duration and tick rate that fit the host. There is no additional MCP tick
  cap by default. To reject larger runs before execution, set
  `M1_MCP_MAX_SIMULATION_TICKS` to a positive integer in the server
  environment. The check applies to each run, including derived base rates.
  The evaluator still enforces its own numeric, scheduling and storage bounds.

## Install

Download the binary for your platform from the
[latest release](https://github.com/nedlane/m1-mcp/releases/latest), rename it to
`m1-mcp` (`m1-mcp.exe` on Windows), mark it executable, and put it on your
`PATH`. To build from source, replace `<release-tag>` with a published tag.

```sh
cargo install --git https://github.com/nedlane/m1-mcp --locked --tag '<release-tag>'
```

## Use it with Claude Code

Register it as a stdio MCP server:

```sh
claude mcp add m1 -- m1-mcp
```

Then, in any session, ask Claude to work on M1 scripts and it will use the tools
to check builtin signatures and run typecheck/lint/format on its edits. Any
MCP-capable client (Cursor, Zed, …) can point at the `m1-mcp` binary the same
way — it speaks MCP over stdio.

Set `RUST_LOG=debug` for verbose tracing on stderr (stdout carries the
protocol).

## Build and test

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
```

## Dependency updates

The M1 libraries are pinned to release tags. Dependabot groups compatible
updates to the other M1 crates, but it does not update `m1-typecheck` or
`m1-can`. Its Cargo updater evaluates git-tag candidates one at a time before
building a group, while these two releases are coupled: a new `m1-can` tag may
require the matching `m1-typecheck` tag. During a release cascade, that has made
Dependabot select an older tag and fail dependency resolution instead of
opening a pull request.

Update the `m1-typecheck` and `m1-can` tags together in `Cargo.toml` and
check that `m1-eval` uses the same pins. Refresh `Cargo.lock` and run the
build and test commands above.
Dependabot remains a backstop for compatible updates to the rest of the M1
toolchain.

`m1-mcp` is part of the [M1 toolchain](https://github.com/C-Nucifora/m1-tools)
and depends on its sibling crates via versioned git tags.
