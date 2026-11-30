# The Rust player against pghub_scrapper's Python player

The **player-port** agent (`.claude/agents/player-port.md`) reads this file to know where the last comparison stopped.

**Last checked against:** pghub_scrapper `467f93a` (2026-11-15, "screens: RPG Maker under software WebGL…").
- The in-game scripts (`core/js/screens.json`) were synced from that commit.
- The Rust player itself was ported from the extension's `browser-extension/player/session.js` (a port of screens.py's rules driver), plus the AI layer from jev.py / navigator.py / doctor.py / namer.py.

## Known gaps (Python has, Rust does not, or does differently)
- **Tester driver** (screens.py `tester_step`): Rust uses the rules driver plus a helper (memory → Jev → Claude) when stuck. Python's full tester loop (look → act → burst on flowing screens, loading waits, `t_ocr`) is not ported.
- **RPG Maker under software WebGL** (467f93a): keys held until the engine drew 2 frames, engine-read dialogue bursts, `Scene_Name` default name, VisuMZ instant text. The scripts are synced, but the Rust `rm_step` / `burst_engine` key timing is the extension's. That matters little on a GPU (the app's case) and more on slow machines.
- **Saved play paths and replay** (`--path`): not needed for the app's unattended loop. The per-game memory covers menus.
- **Doctor:** Rust does one Claude look on a weak run. Python's `by_rules` evidence step (files that failed or never came) is covered by auto-repair, not by the doctor.
- **Namer polish:** Rust drops non-scenes and tidies alts. Python's `repetition` + `polish` second pass is not ported.
- **OCR:** `text_heavy` and `error_on_frame` are ported. The OCR reads inside the tester (`screens.py:1594/1878`) are not, since there is no tester loop.

## Added in Rust (not in Python)
- **Ren'Py image cache 64 MB** (2026-11-30, `player/mod.rs` `fast_text`, `RENPY_CACHE_MB`, `SCREENS_RENPY_CACHE_MB`): Ren'Py's default 300 MB cache capped through the bridge. 4 games 2 per Chrome: 6.81 -> 5.56 GB (-18%), kept and lines the same. screens.py could take the same line (one game at a time, so less pressing there).
- **Shared Chromes** (2026-11-30, `chrome.rs` `Browsers`): 2 worker slots per Chrome (`SCREENS_PER_CHROME`, 1 = one per game as before); a shared Chrome drains after `SHARED_GAMES` (4) games; ending one game closes only its window. 4 games: 7.29 -> 6.20 GB (-15%), play as good. App only.
- Health gate before play (document status, error page, folder → index.html)
- Progress tracker: escalate, then stop as unresponsive or loop
- One Chrome per worker; auto-repair by Fetch interception
- The eligibility rule (unpublished, unapproved games only)
- **Empty stop** (2026-11-19, `player::EMPTY_SECS` 150 s): no new shot that long after the engine is detected ends the run. In the app's logs the first new shot came within 133 s in 99% of 439 runs, and runs with none played to the 5 min budget. screens.py plays such games to the end.
- **Sleep** (2026-11-19, `awake.rs`, `worker.rs` `watch_slots`): no idle sleep while games play (caffeinate); after a sleep the games playing finish with their shots or, if their claim lapsed, are ended; a Chrome start that times out is tried once more; a slot silent 10 min is finished, its Chrome ended 90 s later. App only (screens.py runs on the server).
- **Enter before the AI** (2026-11-20, `player/mod.rs`): when nothing new comes for 60 s (20 s canvas), a plain Enter is pressed once per quiet spell before Jev/Claude are asked (Jev's "key Enter" answers moved the game on 137 of 273 times, Nov 16-20). App only.
- **AI on a moving screen without shots** (2026-11-21, `player/mod.rs` `hand_over`): the tester is also asked when no new shot came for 2x the quiet time (40 s canvas, 120 s others) though the screen keeps changing, at most once per quiet time on that ground. An animated canvas menu reset the "new screen" timer every step: Cummy Bender ran 5 min on its menu (NEW GAME drawn in the canvas) with 0 AI calls. App only.
- **More time while shots still come** (2026-11-21, `player/mod.rs` `check_time`): at the deadline, a run whose last new shot came within 60 s gets 4 more minutes, once (Cummy Bender's last new shot was 47 s before the end). App only.
- **Segments** (2026-11-21, `player/segments.rs`, `Session::play_segments`): a run is the opening (40%), then 3 later parts that each play on without shots for 60% of their time, then shoot; a part's own stops (time, its share of the pool, dry) move to the next part. The pick gives a part not yet in the gallery +0.08 (`select::SEG_BONUS`). Galleries showed only the opening. screens.py plays one stretch from the start. App only.
- **A Jev key that did nothing twice** (2026-11-21, `ai.rs` `look`): on the same kind of screen it is not taken again that run; Claude looks instead (Cummy Bender: "dialogue: key Enter" 5 times, nothing). App only.
- **Ren'Py menu without Start** (2026-11-20, `player/renpy.rs`): every image button of a Start-less main menu tried 4 times ends the run as a loop (one game cycled ~1,075 times over 3 full runs). App only.
- **Child check** (2026-11-20, `curate.rs` `child_check`, `worker.rs`): Haiku's `minor_risk` or the local child tag only flags a shot; Sonnet's second look decides (only "clearly a child", or no answer, rejects). screens.py has no gallery rating, so app only.
- **Related games' memory** (2026-11-20, `ai.rs` `recall`, server `GamePlayMemory::related`): the claim also brings clicks that worked in games of the same developer or series (title up to its season / chapter / version: "Young Again S2 Ch11" -> "young again"); tried after this game's own, on the same pixel match. One that works is saved as this game's; one that does nothing is dropped for the run. screens.py's play_hints are per game only.
- **Memory guard finishes a game instead of killing it** (2026-11-19, `worker.rs` `guard_memory`): a game over its share of the limit ends its play and keeps its shots; the auto limit is RAM less 5 GB (was half); the tuner drops a worker only on a second bad check and adds none for 2 min after a drop. App only (screens.py runs one game).
- **Choosing the gallery** (2026-11-17, spec/screens-jev-rules.md G-J): screens.py keeps the top scores of ~30 frames and its namer passes or fails them. The app now collects up to 200 candidates with the game's UI hidden (Ren'Py H verified through the bridge, RPG Maker window layer, HTML side bars), keeps full shots on disk, runs local models (`vision.rs`: WD ConvNeXt tagger, anime person detector, CLIP, CCIP), has Claude Haiku rate every candidate against the owner's tags, groups the women by character (3D games: Sonnet + CCIP), picks 10-15 for variety with caps (`select.rs`), and lets Sonnet order the finalists (`curate.rs`). Measured on an owner-reviewed set (`bench/eval`, `screens-app eval` / `rate-eval`). screens.py is unchanged.
