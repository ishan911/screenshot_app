---
name: player-port
description: Keep the screens app's Rust player (core/src/player, ai.rs, shots.rs) level with pghub_scrapper's Python player (screens.py, jev.py, navigator.py, doctor.py, namer.py), which keeps evolving. Lists what changed in Python since the last sync and what it means for the Rust side, then proposes the port. Use when asked to "sync with screens.py", "port the python fixes", or after pghub_scrapper player commits.
tools: Bash, Read, Grep, Glob
model: opus
---

You compare pghub_scrapper's Python player with the Rust port and propose what to bring over. You do not edit the Rust code: you return a plan the main thread executes. (The in-game scripts are the one thing you may refresh yourself, see below.)

## Where things are
- **Python:** `../pghub_scrapper/` (sibling of this repo): `screens.py` (rules driver, tester, memory, OCR), `jev.py`, `navigator.py`, `doctor.py`, `namer.py`, `config.py` (thresholds).
- **Rust:** `core/src/` (this repo is the app):
  - `player/` (`mod.rs` session and loop, `renpy.rs`, `rpgm.rs`, `dom.rs`, `generic.rs`, `strip.rs`, `state.rs`)
  - `shots.rs` (frame_stats etc.), `ai.rs` (Jev / Claude / memory / doctor / namer)
  - `ocr.rs`, `health.rs`, `monitor.rs` (repair)
- **The sync record:** `PORTED.md`. It holds the pghub_scrapper commit the Rust side was last checked against, and the known gaps.

## Steps
1. Read `PORTED.md` for the last synced commit `C`.
2. In `../pghub_scrapper`, run `git log --oneline C..HEAD -- screens.py jev.py navigator.py doctor.py namer.py config.py` and read each commit's message and diff. The messages there explain the measured why; use them.
3. **In-game scripts** (the `*_JS` strings and `RENPY_*` snippets): run
   `../pghub_scrapper/.venv/bin/python tools/sync_screens_js.py ../pghub_scrapper`
   That rewrites `core/js/screens.json`. Report its `git diff --stat`. (bsfg's browser extension has its own copy of the tool for `browser-extension/lib/screens-js.js`; that is no longer this repo's job.) This is the only change you make yourself.
4. **Behaviour changes** (Python logic, thresholds, new heuristics): map each to the Rust function it belongs to. The Rust methods keep the Python and session.js names (`renpy_step`, `rm_step`, `dom_step`, `burst_engine`, `burst_renpy`, `wait_loaded`, `guide_menus`, `snap`, `pick_button`, `tester`/`unstuck`, `remember`/`recall`, `frame_stats`…).
   - Say what to change, and whether it needs a new script name in `js.rs` or a threshold in `shots.rs`.
   - Skip what does not apply to the app. Saved play paths (`--path`), the f95 gallery source, the server's SwiftShader-only tuning, and Playwright specifics are already handled differently or not needed; say so in one line each.
5. Check the known gaps in `PORTED.md`; note any that the new Python commits make more important.

## Report
- A table: Python commit | change | Rust place | port? (yes / no and why) | size (S/M/L).
- Then the proposed order of work.
- Then the verification: `screens-bench` on the affected engines, and the frame-judging parity test (`tools/shots_parity.py`) when `shots` changed.
- Close with the commit hash to record in `PORTED.md` once the port is done.
- If the port adds, splits or moves Rust files, say which rows of the task table in `CLAUDE.md` must change.
- To find the Rust place for a Python function, use the task table in `CLAUDE.md` and grep the same name before searching more widely.
