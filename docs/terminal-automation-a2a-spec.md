# Limux terminal automation and A2A spec

## Summary

Limux should expose Playwright-style terminal automation over its existing local
Unix control socket. The goal is direct control of terminal UIs, coding agents,
and remote terminal sessions without adding MCP, depending on Ghostty upstream
patches, or routing around the Limux host.

The product shape is:

- Limux owns the terminal registry, panes, workspaces, and safety policy.
- Ghostty remains the embedded renderer and terminal engine.
- The Unix socket is the source of truth for automation.
- The CLI is a first-class wrapper over every socket method.
- A2A is a workflow on top of terminal automation, not a separate transport.

## Goals

- Let an agent or human programmatically open, inspect, and control Limux
  terminal surfaces.
- Make terminal UI development testable by exposing a structured cell snapshot:
  text, attributes, cursor position, grid size, and focus state.
- Make Claude Code, Codex, Gemini CLI, OpenCode, and similar terminal agents
  controllable as normal terminal surfaces.
- Keep all control local by default through the existing Unix socket.
- Preserve the current `limux-a2a` skill workflow while promoting the important
  parts into stable CLI and socket APIs.
- Avoid new daemon surfaces unless they are thin wrappers over the same socket.

## Non-goals

- No MCP server in the core design.
- No network listener by default.
- No required Ghostty upstream patch.
- No dependence on generated rosters as the source of truth.
- No special protocol that terminal agents must implement before they can be
  controlled.
- No hidden browser automation expansion in this spec.

## Existing baseline

Limux already has enough control-plane structure to build this cleanly:

- `limux-control` provides Unix socket auth, framing, and server machinery.
- `limux-protocol` defines JSON request and response envelopes.
- `limux-host-linux` exposes a live GTK bridge for a subset of commands.
- `limux-cli` wraps live socket methods.
- Every Limux terminal inherits:
  - `LIMUX_WORKSPACE_ID`
  - `LIMUX_SURFACE_ID`
  - `LIMUX_PANE_ID`
  - `LIMUX_TAB_ID`
  - `LIMUX_SOCKET`
- `limux-a2a` already documents a practical workflow for spawning peers,
  reading peer output, and sending messages.

Current live GTK bridge support includes:

- `system.ping`
- `system.identify`
- `system.capabilities`
- `workspace.current`
- `workspace.list`
- `workspace.create`
- `workspace.select`
- `workspace.rename`
- `workspace.close`
- `pane.list`
- `pane.surfaces`
- `pane.create` for terminal panes
- `surface.list`
- `surface.health`
- `surface.read_text`
- `surface.send_text`
- `surface.send_key`
- `notification.create`

Current gaps:

- `read-screen --lines` validates the value but does not pass it through.
- `read-screen --scrollback` is advertised but not implemented by the live
  bridge.
- The live bridge does not support `surface.create` for new terminal tabs.
- The live bridge has no real terminal screenshot method.
- The public key API uses Limux/GTK shortcut syntax in the live path instead of
  a standard automation key vocabulary.
- There is no structured terminal cell snapshot.
- There is no built-in wait/poll command.

## Design principles

### Socket first

Every automation feature lands as a socket method first. CLI commands are thin
wrappers. Skills and future wrappers call the same commands.

### Live registry

The running Limux host is the registry. Callers discover workspaces, panes,
tabs, and surfaces from the socket. Generated `AGENTS.md` files can help humans
and agents coordinate, but they are not the source of truth.

### Terminal-native

Limux automates terminal surfaces, not agent internals. Claude Code A2A works
because Claude Code runs in a terminal and accepts stdin like any other terminal
program.

### Deterministic inspection

Plain text reads are useful, but terminal UI testing needs structured state.
Cell snapshots are the load-bearing inspection API.

### Local safety

The socket remains local by default. Same-user or descendant-only auth modes are
the default control boundary. Remote control requires an explicit future bridge
outside this spec.

## Terminology

- Workspace: a Limux workspace, identified by UUID/ref/name/index.
- Pane: a split region inside a workspace.
- Tab: a terminal tab inside a pane.
- Surface: the addressable terminal instance. Today the live GTK host uses
  `"<pane_id>:<tab_id>"` surface IDs.
- Active screen: the visible terminal grid.
- Scrollback: content above the active screen.
- Snapshot: a point-in-time representation of terminal state.
- Cell snapshot: a structured grid of terminal cells and metadata.
- A2A: agent-to-agent coordination through terminal surfaces.

## Socket protocol

Requests use the existing V2 envelope:

```json
{
  "id": "client-1",
  "method": "terminal.read",
  "params": {
    "surface_id": "12:terminal-0"
  }
}
```

Responses keep the existing success/error shape:

```json
{
  "id": "client-1",
  "ok": true,
  "result": {
    "surface_id": "12:terminal-0",
    "surface_ref": "surface:12:terminal-0",
    "text": "..."
  }
}
```

Method naming should use `terminal.*` for new automation-specific commands.
Existing `surface.*` commands stay supported as aliases where appropriate.

## Targeting

Every terminal method accepts:

- `workspace_id`: optional workspace target. May be raw ID, ref, name, or index
  where existing workspace parsing permits it.
- `pane_id`: optional pane target.
- `tab_id`: optional tab target.
- `surface_id`: optional exact surface target.

Resolution order:

1. Exact `surface_id`
2. Exact `pane_id` plus `tab_id`
3. Active surface in `pane_id`
4. Active terminal surface in `workspace_id`
5. Caller surface from `LIMUX_SURFACE_ID`, when invoked inside Limux and the
   command explicitly supports caller defaults

Responses include all resolved IDs:

```json
{
  "workspace_id": "workspace-uuid",
  "workspace_ref": "workspace:workspace-uuid",
  "pane_id": "12",
  "pane_ref": "pane:12",
  "tab_id": "terminal-0",
  "surface_id": "12:terminal-0",
  "surface_ref": "surface:12:terminal-0"
}
```

## Core socket methods

### `terminal.list`

List terminal surfaces in one workspace or all workspaces.

Parameters:

- `workspace_id`: optional
- `include_inactive`: optional bool, default `true`
- `include_health`: optional bool, default `true`

Result:

```json
{
  "surfaces": [
    {
      "workspace_id": "workspace-uuid",
      "workspace_ref": "workspace:workspace-uuid",
      "pane_id": "12",
      "pane_ref": "pane:12",
      "tab_id": "terminal-0",
      "surface_id": "12:terminal-0",
      "surface_ref": "surface:12:terminal-0",
      "title": "claude",
      "cwd": "/home/bliss/dev/limux",
      "active": true,
      "focused": true,
      "rows": 30,
      "cols": 100,
      "width_px": 1200,
      "height_px": 780,
      "process_exited": false
    }
  ]
}
```

Aliases:

- `surface.list` stays as the existing lower-level listing.
- CLI `limux term list`.

### `terminal.open`

Create a terminal surface in a new tab, split pane, or workspace.

Parameters:

- `workspace_id`: optional target workspace.
- `pane_id`: optional source pane.
- `surface_id`: optional source surface.
- `placement`: optional enum:
  - `tab`
  - `split-left`
  - `split-right`
  - `split-up`
  - `split-down`
  - `workspace`
- `cwd`: optional working directory.
- `command`: optional command to launch.
- `title`: optional initial title.
- `focus`: optional bool, default `true`.

Result:

```json
{
  "workspace_id": "workspace-uuid",
  "workspace_ref": "workspace:workspace-uuid",
  "pane_id": "13",
  "pane_ref": "pane:13",
  "tab_id": "terminal-0",
  "surface_id": "13:terminal-0",
  "surface_ref": "surface:13:terminal-0",
  "placement": "split-right"
}
```

Compatibility:

- `placement=split-*` maps to existing live `pane.create`.
- `placement=tab` requires live bridge support for creating a terminal tab.
- `placement=workspace` maps to `workspace.create` with `command`.

CLI:

```bash
limux term open --placement split-right --command 'claude "Review this diff."'
limux term open --placement tab --cwd "$PWD"
limux term open --placement workspace --command 'codex exec "Run tests."'
```

### `terminal.read`

Read terminal text.

Parameters:

- `surface_id`: optional target.
- `screen`: enum, default `active`.
  - `active`: visible grid.
  - `scrollback`: scrollback only.
  - `all`: scrollback plus active grid.
- `lines`: optional positive integer. Limits lines from the end of the selected
  screen region.
- `strip_trailing_blank_lines`: optional bool, default `true`.

Result:

```json
{
  "surface_id": "12:terminal-0",
  "surface_ref": "surface:12:terminal-0",
  "screen": "active",
  "rows": 30,
  "cols": 100,
  "text": "..."
}
```

Implementation notes:

- Keep `surface.read_text`, `read-screen`, and `capture-pane` as aliases.
- Pass `lines` and `screen` through the CLI and bridge.
- Use Ghostty screen-content APIs when available for active/all reads.
- Preserve current viewport text behavior as `screen=active` during migration.

CLI:

```bash
limux term read --surface "$surface"
limux term read --surface "$surface" --screen all --lines 120
limux read-screen --surface "$surface" --lines 80
```

### `terminal.snapshot`

Return structured terminal state.

Parameters:

- `surface_id`: optional target.
- `format`: enum, default `cells`.
  - `text`: same shape as `terminal.read`.
  - `cells`: structured cell grid.
  - `summary`: metadata plus rendered text.
- `screen`: enum, default `active`.
- `include_attrs`: optional bool, default `true`.
- `include_cursor`: optional bool, default `true`.
- `include_selection`: optional bool, default `true`.

Result for `format=cells`:

```json
{
  "surface_id": "12:terminal-0",
  "surface_ref": "surface:12:terminal-0",
  "rows": 30,
  "cols": 100,
  "cursor": {
    "row": 29,
    "col": 6,
    "visible": true
  },
  "selection": null,
  "cells": [
    [
      {
        "text": "p",
        "width": 1,
        "fg": "#cdd6f4",
        "bg": "#11111b",
        "bold": false,
        "italic": false,
        "underline": false,
        "inverse": false
      }
    ]
  ],
  "text": "prompt ..."
}
```

Cell model:

- `text` is a Unicode scalar or grapheme cluster for the cell.
- `width` is `0`, `1`, or `2`.
- Continuation cells for wide glyphs use `width=0` and empty `text`.
- Colors are normalized to hex strings when known.
- Missing attributes are omitted when `include_attrs=false`.

Why this matters:

- TUI tests can assert exact layout without screenshots.
- Agents can understand menu selection, cursor location, focus, and terminal
  state without brittle text parsing.
- Visual screenshots remain useful, but cells are the deterministic API.

CLI:

```bash
limux term snapshot --surface "$surface" --format cells --json
limux term snapshot --surface "$surface" --format summary
```

### `terminal.send_text`

Send text to a terminal surface.

Parameters:

- `surface_id`: optional target.
- `text`: required string.
- `enter`: optional bool, default `false`.
- `paste`: optional bool, default `true`.

Result:

```json
{
  "ok": true,
  "surface_id": "12:terminal-0",
  "surface_ref": "surface:12:terminal-0",
  "bytes": 12
}
```

Semantics:

- Default behavior preserves current `limux send` semantics: text is injected as
  pasted text.
- `enter=true` appends a terminal newline using the safest local convention.
- Escapes are interpreted by the CLI, not the socket. The socket receives the
  final string.

Aliases:

- `surface.send_text`
- CLI `limux send`
- CLI `limux term send`

CLI:

```bash
limux term send --surface "$surface" $'cargo test\r'
limux term send --surface "$surface" --enter 'cargo test'
limux send --surface "$surface" $'<limux-msg>...</limux-msg>\n'
```

### `terminal.send_key`

Send a key event.

Parameters:

- `surface_id`: optional target.
- `key`: required key name.
- `mods`: optional array of modifiers.
- `action`: optional enum, default `press-release`.
  - `press`
  - `release`
  - `press-release`

Use W3C/WebDriver-style key names in the public API:

- `Enter`
- `Tab`
- `Escape`
- `Backspace`
- `Delete`
- `Space`
- `ArrowUp`
- `ArrowDown`
- `ArrowLeft`
- `ArrowRight`
- `Home`
- `End`
- `PageUp`
- `PageDown`
- `F1` through `F12`
- `KeyA` through `KeyZ`
- `Digit0` through `Digit9`

Modifiers:

- `ctrl`
- `shift`
- `alt`
- `super`

Result:

```json
{
  "ok": true,
  "surface_id": "12:terminal-0",
  "surface_ref": "surface:12:terminal-0",
  "key": "KeyC",
  "mods": ["ctrl"]
}
```

Compatibility:

- Existing `surface.send_key` can continue accepting Limux/GTK shortcut syntax
  during migration.
- New `terminal.send_key` uses W3C-style names and translates inside Limux.

CLI:

```bash
limux term key --surface "$surface" --key Enter
limux term key --surface "$surface" --key KeyC --mods ctrl
limux send-key --surface "$surface" '<Ctrl>c'
```

### `terminal.send_mouse`

Send mouse input by cell coordinate or pixel coordinate.

Parameters:

- `surface_id`: optional target.
- `row`: optional zero-based cell row.
- `col`: optional zero-based cell column.
- `x`: optional pixel x.
- `y`: optional pixel y.
- `button`: enum, default `left`.
  - `left`
  - `middle`
  - `right`
- `action`: enum.
  - `press`
  - `release`
  - `click`
- `mods`: optional array of modifiers.

Resolution:

- If `row` and `col` are provided, Limux converts to pixel coordinates using
  the terminal grid metrics.
- If `x` and `y` are provided, Limux sends pixels directly.

CLI:

```bash
limux term click --surface "$surface" --row 12 --col 40
limux term mouse --surface "$surface" --x 100 --y 200 --button right --action click
```

### `terminal.send_scroll`

Send scroll input.

Parameters:

- `surface_id`: optional target.
- `x`: optional horizontal delta, default `0`.
- `y`: optional vertical delta, default `0`.
- `unit`: enum, default `lines`.
  - `lines`
  - `pixels`
- `mods`: optional array of modifiers.

CLI:

```bash
limux term scroll --surface "$surface" --y 5
limux term scroll --surface "$surface" --y -5
```

### `terminal.resize`

Resize a terminal grid.

Parameters:

- `surface_id`: required target.
- `rows`: required positive integer.
- `cols`: required positive integer.

Result:

```json
{
  "ok": true,
  "surface_id": "12:terminal-0",
  "rows": 40,
  "cols": 120
}
```

Implementation note:

- The host should resize the containing pane/window only when needed. Grid size
  is the user-facing contract.

### `terminal.focus`

Focus a surface.

Parameters:

- `surface_id`: required target.
- `raise_window`: optional bool, default `true`.

CLI:

```bash
limux term focus --surface "$surface"
```

### `terminal.close`

Close a surface.

Parameters:

- `surface_id`: required target.
- `force`: optional bool, default `false`.

Safety:

- `force=false` respects terminal close confirmation behavior.
- `force=true` should require explicit CLI spelling and should not be used by
  automation helpers unless the user asked for it.

### `terminal.screenshot`

Capture a rendered terminal surface to a PNG file.

Parameters:

- `surface_id`: required target.
- `path`: required absolute output path.
- `region`: optional enum, default `surface`.
  - `surface`
  - `window`
- `include_chrome`: optional bool, default `false`.

Result:

```json
{
  "ok": true,
  "surface_id": "12:terminal-0",
  "format": "png",
  "path": "/tmp/limux-terminal.png",
  "url": "file:///tmp/limux-terminal.png",
  "bytes": 123456
}
```

Implementation options:

1. Adapt Ghostty GTK's GL readback logic into Limux's embedded terminal wrapper.
2. Use GTK widget snapshot APIs for a surface-level capture.
3. Use an external desktop screenshot only as a fallback, never as the primary
   API.

The primary implementation should capture the surface directly, not the whole
desktop.

CLI:

```bash
limux term screenshot --surface "$surface" --out /tmp/tui.png
```

### `terminal.wait`

Wait until a terminal reaches a condition.

Parameters:

- `surface_id`: required target.
- `text`: optional substring.
- `regex`: optional regex.
- `cursor_row`: optional integer.
- `cursor_col`: optional integer.
- `process_exited`: optional bool.
- `timeout_ms`: optional integer, default `30000`.
- `interval_ms`: optional integer, default `100`.
- `screen`: enum, default `active`.

Result:

```json
{
  "ok": true,
  "matched": "text",
  "surface_id": "12:terminal-0",
  "elapsed_ms": 1240,
  "snapshot": {
    "text": "..."
  }
}
```

The wait loop lives in the CLI by default. A socket method may also exist for
callers that need fewer round trips. Both should share matching semantics.

CLI:

```bash
limux term wait --surface "$surface" --text "PASS" --timeout-ms 60000
limux term wait --surface "$surface" --regex 'Tests: .* passed'
```

## CLI design

The new public CLI namespace is `limux term`.

Commands:

```bash
limux term list [--workspace <id|name>] [--json]
limux term open [--placement <tab|split-right|split-down|workspace>] [--command <cmd>] [--cwd <path>]
limux term read [--surface <id>] [--screen <active|scrollback|all>] [--lines <n>] [--json]
limux term snapshot [--surface <id>] [--format <summary|text|cells>] [--json]
limux term send [--surface <id>] [--enter] <text>
limux term key [--surface <id>] --key <key> [--mods ctrl,shift]
limux term click [--surface <id>] (--row <r> --col <c> | --x <x> --y <y>)
limux term scroll [--surface <id>] [--x <dx>] [--y <dy>]
limux term resize --surface <id> --rows <rows> --cols <cols>
limux term focus --surface <id>
limux term close --surface <id> [--force]
limux term screenshot --surface <id> --out <path>
limux term wait --surface <id> (--text <text> | --regex <regex>) [--timeout-ms <ms>]
```

Existing commands remain:

- `limux send`
- `limux send-key`
- `limux read-screen`
- `limux capture-pane`
- `limux new-pane`
- `limux agent-team`

They become compatibility wrappers around the richer terminal namespace where
possible.

## A2A design

A2A uses terminal automation primitives:

- Launch an agent in a terminal.
- Capture the returned surface ID.
- Observe with `terminal.read`, `terminal.snapshot`, or `terminal.wait`.
- Send messages with `terminal.send_text`.
- Notify the human with `notification.create` when blocked.

Agents do not need a plugin to participate. They only need to run in a Limux
terminal.

### Claude Code launch

CLI sugar:

```bash
limux agent launch claude --prompt "Review this diff and leave results visible."
```

Socket equivalent:

```json
{
  "method": "terminal.open",
  "params": {
    "placement": "split-right",
    "command": "claude \"Review this diff and leave results visible.\""
  }
}
```

Result:

```json
{
  "agent": "claude",
  "surface_id": "13:terminal-0",
  "surface_ref": "surface:13:terminal-0",
  "pane_id": "13",
  "workspace_id": "workspace-uuid"
}
```

### Claude Code task flow

```bash
child="$(limux --json term open \
  --placement split-right \
  --command 'claude "Review this diff. Parent surface: '"$LIMUX_SURFACE_ID"'."')"

surface="$(printf '%s\n' "$child" | jq -r '.surface_ref // .surface_id' | sed 's/^surface://')"

limux term wait --surface "$surface" --text "Human approval" --timeout-ms 120000
limux term read --surface "$surface" --lines 120
```

### Structured messages

Messages are plain stdin text. XML-ish envelopes remain useful because terminal
agents can read them without special libraries:

```xml
<limux-msg from-surface="12:terminal-0" to-surface="13:terminal-0" id="uuid" ts="2026-06-02T12:00:00Z">
  <request>Review the changed files and summarize risks.</request>
  <expect>Leave concise results visible in your pane.</expect>
</limux-msg>
```

Send:

```bash
limux term send --surface "$surface" --enter "$message"
```

### Observation first

Default A2A does not require children to call back. Parent agents should observe
child panes:

```bash
limux term read --surface "$child_surface" --lines 80
limux term wait --surface "$child_surface" --regex '(done|blocked|needs input)'
limux term snapshot --surface "$child_surface" --format summary
```

Callbacks remain available:

```bash
limux term send --surface "$parent_surface" --enter "Claude review complete in $child_surface"
```

### `agent launch`

Add a small CLI layer:

```bash
limux agent launch claude --prompt <text> [--placement split-right] [--cwd <path>]
limux agent launch codex --prompt <text> [--exec]
limux agent launch gemini --prompt <text>
limux agent launch opencode --prompt <text>
```

This is sugar over `terminal.open`. It should return the same IDs plus `agent`.

### `agent observe`

Add convenience commands:

```bash
limux agent observe --surface <id> [--lines 120]
limux agent wait --surface <id> --text <text>
```

These are sugar over `terminal.read` and `terminal.wait`.

## TUI testing workflow

Example: test a Ratatui app.

```bash
surface="$(limux --json term open \
  --placement split-right \
  --command 'cargo run -p my-tui' \
  | jq -r '.surface_id')"

limux term wait --surface "$surface" --text "Dashboard"
limux term snapshot --surface "$surface" --format cells --json > /tmp/snapshot.json
limux term key --surface "$surface" --key ArrowDown
limux term key --surface "$surface" --key Enter
limux term wait --surface "$surface" --text "Details"
limux term screenshot --surface "$surface" --out /tmp/details.png
```

Assertions can check:

- visible text
- selected row attributes
- cursor position
- dimensions
- color and style attributes
- screenshot pixels when visual polish matters

## Error model

Use existing bridge error codes where possible:

- `-32602`: invalid params
- `-32601`: unknown method
- `-32603`: internal error
- `-32004`: not found
- `-32009`: conflict

Common messages:

- `workspace not found`
- `pane not found`
- `terminal surface not found`
- `unsupported key`
- `unsupported screen mode`
- `screenshot failed`
- `timeout waiting for terminal condition`

Errors should include target hints when useful:

```json
{
  "ok": false,
  "error": {
    "code": -32004,
    "message": "terminal surface not found",
    "data": {
      "surface_id": "13:terminal-0",
      "hint": "run terminal.list to discover live surfaces"
    }
  }
}
```

## Safety policy

Default:

- Runtime socket lives under `XDG_RUNTIME_DIR/limux/limux.sock`.
- Runtime directory is owner-only when possible.
- Socket file is owner-only for same-user and descendant-only modes.
- Auth defaults to same local user.

Supported modes:

- `localUser`: same UID.
- `limuxOnly` or `descendantOnly`: same UID and descendant process.
- `allowAll`: local socket path access only, for explicit debugging.

Automation safety:

- No network listener in this spec.
- Closing surfaces requires explicit target.
- Force close requires explicit `--force`.
- Destructive terminal commands are not blocked by Limux because Limux is not a
  shell policy engine. Agents must still follow their own approval policies.
- Long command injection should prefer `terminal.open --command` over creating
  an empty shell and sending a wrapped launch command.

## Implementation phases

### Phase 1: CLI and bridge parity cleanup

Files:

- `rust/limux-cli/src/main.rs`
- `rust/limux-host-linux/src/control_bridge.rs`
- `rust/limux-host-linux/src/window.rs`
- `docs/terminal-automation-a2a-spec.md`

Work:

- Add `limux term` namespace.
- Map `term list/read/send/key/open` to existing bridge commands.
- Pass `--lines` and `--screen` through `read-screen` and `term read`.
- Add compatibility tests for old commands.

Verify:

- `cargo test -p limux-cli`
- `cargo test -p limux-host-linux control_bridge`
- `./scripts/xvfb-smoke-test.sh`

### Phase 2: Standard key translation

Files:

- `rust/limux-host-linux/src/terminal.rs`
- `rust/limux-host-linux/src/control_bridge.rs`
- `rust/limux-cli/src/main.rs`

Work:

- Add W3C key parser for `terminal.send_key`.
- Translate to Ghostty key events inside Limux.
- Keep existing `send-key` syntax as an alias.

Verify:

- Unit tests for key translation.
- Live smoke sends `KeyC` with `ctrl` to interrupt a process.

### Phase 3: Structured snapshots

Files:

- `rust/limux-ghostty-sys/src/lib.rs`
- `rust/limux-host-linux/src/terminal.rs`
- `rust/limux-host-linux/src/control_bridge.rs`
- `rust/limux-cli/src/main.rs`

Work:

- Bind Ghostty screen-content and screen-cells APIs if not already bound.
- Add `TerminalHandle::snapshot_cells`.
- Add `terminal.snapshot`.
- Add CLI JSON rendering.

Verify:

- Unit tests for JSON shape.
- Live smoke captures cells from a known prompt.
- TUI fixture test asserts cursor and selected row.

### Phase 4: Wait helpers

Files:

- `rust/limux-cli/src/main.rs`

Work:

- Add CLI wait loop using `terminal.read` or `terminal.snapshot`.
- Support substring, regex, timeout, and interval.
- Return the final snapshot/read result.

Verify:

- Unit tests for matcher behavior.
- Smoke test waits for a command marker.

### Phase 5: Mouse, scroll, focus, resize

Files:

- `rust/limux-host-linux/src/terminal.rs`
- `rust/limux-host-linux/src/control_bridge.rs`
- `rust/limux-cli/src/main.rs`

Work:

- Add `terminal.send_mouse`.
- Add `terminal.send_scroll`.
- Add `terminal.focus`.
- Add `terminal.resize`.

Verify:

- Unit tests for coordinate validation.
- Live smoke against a simple terminal menu fixture.

### Phase 6: Screenshots

Files:

- `rust/limux-host-linux/src/terminal.rs`
- `rust/limux-host-linux/src/control_bridge.rs`
- `rust/limux-cli/src/main.rs`

Work:

- Implement surface-level PNG capture.
- Prefer direct surface capture over desktop capture.
- Validate absolute output paths and reject traversal.

Verify:

- Unit tests for path validation.
- Xvfb smoke captures a non-empty PNG.
- Pixel check confirms the image is not blank.

### Phase 7: A2A sugar

Files:

- `rust/limux-cli/src/main.rs`
- `skills/limux-a2a/SKILL.md`
- `README.md`

Work:

- Add `limux agent launch`.
- Add `limux agent observe`.
- Update `limux-a2a` to prefer `limux term` and `limux agent` commands.
- Keep `agent-team` compatibility.

Verify:

- `cargo test -p limux-cli`
- `agent-team --dry-run`
- Xvfb smoke launches Claude/Codex placeholders with `--no-launch`.

## Compatibility plan

Existing commands stay stable:

- `limux send`
- `limux send-key`
- `limux read-screen`
- `limux capture-pane`
- `limux new-pane`
- `limux agent-team`

New commands provide better names and richer behavior:

- `limux term send`
- `limux term key`
- `limux term read`
- `limux term snapshot`
- `limux term open`
- `limux agent launch`

Deprecation is not required. The older commands are ergonomic and useful.

## Current implementation notes

- `terminal.wait` is CLI-side today. It polls `terminal.read` with substring or
  regex matching, which keeps the socket API simple while preserving Playwright
  style ergonomics.
- `terminal.snapshot --format cells` returns a deterministic cell grid
  synthesized from Ghostty text reads and marks it with
  `attrs_source=text-synthesized`. Rich attributes, cursor coordinates, and
  selection geometry remain null until Limux's `libghostty` binding exposes a
  stable screen-cell API.
- `terminal.open --placement tab` creates a focused tab in the resolved pane,
  defaulting to the focused pane when no pane or surface target is supplied.
- `agent launch <agent> --prompt` starts the interactive agent by default.
  `--exec` selects the supported non-interactive launch mode.
- `terminal.screenshot` captures the terminal GL surface as a PNG. The socket
  parser accepts `region` and `include_chrome`; chrome/window captures can grow
  from that contract later without changing callers.

## Follow-up questions

- Should the socket grow a server-side `terminal.wait` for lower-latency agent
  loops once the CLI behavior settles?
- Should richer Ghostty cell/cursor bindings live in Limux's vendored
  `libghostty` layer or in Bliss's Ghostty fork first?

## Acceptance criteria

The first complete release of this feature is done when:

- A caller can open a terminal surface through `limux term open`.
- A caller can read visible text with `limux term read`.
- A caller can send text and W3C-style keys.
- A caller can wait for text without writing a shell polling loop.
- A caller can capture a structured cell snapshot.
- A caller can launch Claude Code in a split and observe its output.
- A caller can capture a PNG screenshot of a terminal surface.
- Existing `limux-a2a`, `send`, `send-key`, `read-screen`, and `agent-team`
  flows still work.
- `./scripts/check.sh` passes.
- `./scripts/xvfb-smoke-test.sh` covers at least one open, send, read, wait,
  and A2A launch flow.
