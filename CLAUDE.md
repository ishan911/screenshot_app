# screens-app: the Rust desktop app

Plays the site's games unattended in its own Chrome, keeps and uploads the best
screenshots. Design and measurements: `spec/browser-screens.md` ("Screens app"),
gallery rules: `spec/screens-jev-rules.md`. Build, CLI and tests: `README.md`.

**Lineage:** `../pghub_scrapper/screens.py` (Python, still the source of play
rules, runs the server's cron) → `../browser-extension/player/session.js` → Rust
`core/src/player/`. Functions keep their Python names, so grep the same name in
both. `PORTED.md` records the last synced pghub_scrapper commit and the known gaps.

## Find code without exploring

Use this table first. Big files (`worker.rs` 1.4k lines, `player/mod.rs` 1.2k):
grep the fn name or run `graft skeleton <file>`, then read only that span.
`graft ask` is lexical and often ranks poorly, so prefer this table and grep.
Never search `target/`, `ui/node_modules/`, `bench/eval/.venv/`.

| Task | Rust (under `core/src/`, except paths starting `app/`, `ui/`, `bench/`, `tools/`, `core/`) | Python counterpart (pghub_scrapper) | Spec |
|---|---|---|---|
| Play loop, engine detect, page load, snap, hide UI | `player/mod.rs` (`play`, `advance`, `detect_engine`, `wait_loaded`, `snap`, `hide_ui`) | `screens.py` `Session.play` / `advance` / `wait_loaded` | |
| Ren'Py | `player/renpy.rs` | `Session` Ren'Py bridge (`rpy`, `renpy_step`) | |
| RPG Maker (keys, bursts, maps) | `player/rpgm.rs` (`rm_step`, `burst_engine`) | `Session.rm_*`, `burst_engine` | |
| HTML / Twine | `player/dom.rs` | `Session.dom_step` | |
| Any engine: Space, choices, hover sweep, pixel dialogue | `player/generic.rs` | `answer_choice`, `hover_click`, `unstick` | |
| Stuck / loop detection | `player/state.rs` | | |
| Run segments: the opening, then later parts after a skip stretch (pure, tested) | `player/segments.rs`, `Session::play_segments` in `player/mod.rs` | | screens-jev-rules.md G "Segments" |
| Which frames are kept / dupes; a plain black border cut as a shot is kept (`border::black_border`) | `player/strip.rs` | `choose_best`, `same_place` | |
| The game's own frame around inset art, cut off the picks before upload (and plain dark letterbox / pillarbox bars); an old gallery's framed shots not counted good (pure, tested) | `border.rs` (`crop_picks`, `same_frame`, `black_border`, `framed`; `framed` used by `judge_gallery` in `worker.rs`) | | screens-jev-rules.md G "The game's own frame" |
| Shots taken mid-pixellate (a mosaic of square blocks): never picked, not counted good in an old gallery (pure, tested) | `mosaic.rs` (`pixelated`; set on `select::Candidate.pixelated` in `worker.rs`, rejected by `select::reject`) | | |
| A Ren'Py web build's own art beside play: the image list in its game.zip, a spread sample of full-screen scenes (no layers, UI, info cards) fetched after a 3-minute play (`ART_PLAY_MINUTES`, for repairs; 5 in all with replays, `ART_PLAY_MAX_SECS`; under `ART_PLENTY` images: played as any game) into the run's strip, chosen with its shots (pure parts tested) | `art.rs` (`list`, `sample`, `plan`, `fetch`; used in `play_run` in `worker.rs`, CLI `art`) | | |
| The own art of Twine and RPG Maker games, for Images only: the names in the page / event files, unscrambled, missing files asked from the original (pure parts tested) | `art_lists.rs` (`find`, `fetch`, `twine_images`, `shown_pictures`) | | browser-screens.md "Images only" |
| "Images only": the same art with no play, from its own queue on this computer (images-queue.json, not the server's play queue; 2 lanes beside the workers, slots from `IMAGE_SLOT`; a runner started for it alone plays nothing and stops when it is empty) | `images.rs` (`ImageQueue`, tested), `image_lane`, `images_run`, `images_gallery` in `worker.rs`; `images_*` commands in `app/src/main.rs`; `ui/src/lib/Images.svelte` | | browser-screens.md "Images only" |
| Frame stats, reject, score, fingerprint (change both sides) | `shots.rs` | `screens.py` image checks (`frame_stats` … `score`) | |
| OCR (text-heavy, error on frame; Start and choice menus read on screen when the Ren'Py bridge is off or silent) | `ocr.rs` (`find_start`, `find_choices`; used by `start_by_ocr` in `player/mod.rs`, `ocr_choice` in `player/generic.rs`) | `text_heavy`, `error_on_frame` | |
| Jev / Claude look, play memory, doctor, namer | `ai.rs` (`look`, `act`, `remember`, `doctor`, `review_shots`) | `jev.py`, `navigator.py`, `doctor.py`, `namer.py`, `Session.remember/recall` | browser-screens.md AI sections |
| Direct AI calls with local keys | `ai_client.rs` | | browser-screens.md "AI keys on the machine" |
| Gallery: rejects, score, varied pick | `select.rs` (pure, tested) | | screens-jev-rules.md H |
| Gallery: Haiku rating, grouping women, Sonnet order | `curate.rs` | | screens-jev-rules.md H |
| Local ONNX models (tagger, detector, CLIP, CCIP) | `vision.rs` | | screens-jev-rules.md I, J |
| Queue, claim, run, heal, upload, gallery choice | `worker.rs` (`run`, `play_claim`, `play_run`, `upload_picks`, `choose_gallery` over a `Strip`) | `capture` / `_capture` | |
| Server API (claim, upload, eligibility) | `api.rs` | | server side: `routes/api.php` `screens` prefix, `app/Http/Controllers/Screens*Controller.php` |
| Missing-file auto-repair, error capture | `monitor.rs` | `Filler`, `Fixer`, `serve_from_cdn` | |
| Page health gate (404 / blank) | `health.rs` | | |
| Chrome launch, flags, headless; the pool (2 slots per Chrome, `SCREENS_PER_CHROME`) | `chrome.rs` (`Browsers`) | | browser-screens.md "Screens app" |
| One window: input; change checks read in the page (`PEEK_JS`, `small_view`; `js::PRESERVE_JS`), (held keys/clicks), screenshots, in-page eval | `tab.rs` | `Session.click/press/shot` | |
| RAM per worker (a shared Chrome split over its slots), by process kind | `memory.rs` | | |
| In-game scripts / word lists | `js.rs` + `js/screens.json` (**generated**: run `tools/sync_screens_js.py <pghub_scrapper>`, never hand-edit) | strings in `screens.py` | |
| CLI (`run`, `play`, `try`, `art`, `smoke`, `eval`) | `bin/screens-app.rs` | `screens.py main`, `bench.py` | |
| Tauri commands, keychain, settings file | `app/src/main.rs` | | |
| Window UI | `ui/src/App.svelte`, `ui/src/lib/{Connect,Games,Images,Workers,Drawer,Settings}.svelte`, state in `ui/src/lib/state.svelte.ts` | | |
| Gallery eval tools | `bench/eval/tools/*.py`, `core/examples/vision_speed.rs` | | |
| Frame-judging parity vs Python | `tools/shots_parity.py`, `core/tests/parity.rs` | | |

## Commands

    cargo build --release -p screens-core
    cargo test --release -p screens-core --lib
    target/release/screens-app try <game url> --engine renpy --out shots/   # one game, no server
    cd ui && npx svelte-check --tsconfig ./tsconfig.app.json

## Agents (`.claude/agents/`)

- **player-port**: bring pghub_scrapper player commits over (reads `PORTED.md`).
- **screens-bench**: after player, Chrome or worker changes.
- **screens-run-doctor**: a pasted app log / run that didn't play.
- **screens-release**: build DMG / installer + updater manifest.
- Before every commit (bsfg's `bsfg-verify` agent did this there): `cargo test --release -p screens-core --lib`, `cd ui && npx svelte-check --tsconfig ./tsconfig.app.json` when `ui/` changed, and the map below.

## Keep this map true

Added, removed, renamed or split a file under `core/src`, `app/src` or `ui/src/lib`?
Update the table above in the same commit. Ported from Python?
Update `PORTED.md`.
