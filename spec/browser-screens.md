# Browser screens (the Chrome side panel extension)

## What it does

Admins play a game in their own Chrome and send the screenshots to its gallery,
from a side panel beside the game. The panel also lists what the game broke on
(404s, JS errors, a frozen engine, RPG Maker's error box) and asks the server to
**Repair** missing files from the original the game was mirrored from.

- `browser-extension/` — MV3 extension, installed unpacked (Games → **Screens
  extension** → Download). `sw.js` answers the admin page and opens the game tab;
  `sidepanel.js` does everything to the tab through `chrome.debugger` (CDP);
  `lib/shots.js` judges shots; `player/session.js` plays the game by itself;
  `lib/screens-js.js` holds the in-game scripts, generated from pghub_scrapper's
  `screens.py` by `tools/sync_screens_js.py` (never edit it by hand).
- `routes/api.php` prefix `screens`, `App\Http\Controllers\Api\ScreensController`,
  behind `auth:sanctum` + `EnsureScreensToken`.
- `App\Services\Screens\ScreenshotAttacher` (gallery, shared with
  `scraped-games:screenshots`) and `GameRepairer` (missing files → Bunny).
- `App\Filament\Pages\ScreensExtension` (download, Connect, tokens);
  `GameResource` row action **Play & screenshot** and the hidden-by-default
  **Screens run** column; `resources/views/filament/partials/screens-bridge.blade.php`
  (`window.bsfgScreens`, admins only).
- `screen_runs`: one row per play — who, kept, errors (json), log. **Taken** (distinct
  shots captured) has no column: `ScreenRun::taken()` reads `new shots:` from the
  report the app writes above the log. A run's shots are found in the gallery by
  `capture_file` prefix `b{run_id}-` (`ScreenRun::shots()`, the Screens runs **Report**
  modal, with the report from `ScreenRun::summary()`); a later run that replaced the
  gallery leaves an older run with none. Screens runs lists only the latest run per
  game by default (filter **Latest run per game only**; untick for history).

Two ways to play. **Auto-play** (phase 2) plays the game by itself for N minutes,
like pghub_scrapper's player, then picks the best shots for the admin to review and
upload. By hand (phase 1): the admin plays, the panel shoots on demand (button,
Alt+Shift+S) or, with **Auto**, on every new scene once it settles. Still to come:
the server queue (phase 2) and the AI tester through a server proxy (phase 3). Plan: pghub_scrapper's
`~/.claude/plans/pasted-content-id-ed5a-tester-loading-polymorphic-sun.md`.

## Decisions

**The admin's browser, not the server.** The server has 2 CPUs and no GPU:
Chromium falls back to SwiftShader and games run at 2–10 fps (~20 min a game in
`screens.py`). An admin's Chrome draws at 60.

**`chrome.debugger` (CDP), not content scripts.** The same calls Playwright makes
in `screens.py`, so its JS and thresholds carry over unchanged. `captureVisibleTab`
needs the tab in front and gives untrusted input; CDP shoots the tab itself and
sees every request and exception. The cost is Chrome's "started debugging this
browser" bar, acceptable for an admin tool.

**The panel owns the session, not the service worker.** An MV3 worker is stopped
after ~30 s idle; the side panel lives while it is open. The worker only opens a
blank tab and the panel; the panel attaches the debugger and *then* navigates, so
the error list has the game's first request.

**Per-admin Sanctum tokens, ability `screens`.** The shared `X-Automation-Key`
carries no identity, and uploads and repairs should be the admin's. The admin
role is checked on every request (`EnsureScreensToken`), so removing the role cuts
the extension off without revoking tokens. The token reaches the extension through
`chrome.runtime.sendMessage` from the Connect page; the extension accepts it only
for the origin that sent it.

**The extension ID is fixed** by the `key` in `manifest.json`, so every unpacked
install has `bfdloeljklehgjfmeajfkhkhlfndfgkc` (`config('screens.extension_id')`).
The private key is not kept: unpacked installs do not need it. A Web Store or
policy install would get a new ID; set `SCREENS_EXTENSION_ID`.

**Play & screenshot is a client-side click.** `x-on:click` calls
`window.bsfgScreens.open(id)` directly: `chrome.sidePanel.open()` needs a user
gesture, which a Livewire round trip would lose. If Chrome still refuses (the
gesture may not cross `onMessageExternal`), the tab opens with a ▶ badge and a
click on the toolbar icon opens the panel; the admin page says so.

**Shots go one per request.** PHP's `upload_max_filesize` is a few MB; a
1080p JPEG is 0.3–0.6 MB. `start` numbers them so the gallery keeps run order;
`capture_file` is `b<run>-NN.jpg`, so a retried upload adds nothing twice.

**Replace removes captured shots of both sources** (`browser-capture` and the
scraper's `pghub-capture`), never an admin's own upload. An admin who replaces is
picking the gallery by eye; the scraper's server shots are what they replace.
`scraped-games:screenshots --replace` still removes only its own.

**Repair is synchronous and folder-bound.** The panel waits for the answer to
reload the game. `GameRepairer` takes only paths inside the mirror's folder (CDN
URL or the original's), refuses `..`, fetches with porngameshub's Referer (the
original refuses others), tries the same spellings as `downloader.spellings`
(NFC/NFD, extension case), puts the file under the name the game asked for, and
purges the folder. At most `screens.repair.max_files` (200) per call.

**Auto-repair answers the game's 404 itself, by Fetch interception, not a reload.**
With auto-repair on (default, mirrored games only), the panel's `Fetch.enable` holds
every 403/404 response under the game's own folder. Held requests are batched (400 ms)
into one `repair` call with `inline=1`; the server puts each file on Bunny and hands
its bytes back (`screens.repair.inline_max_bytes`, 5 MB each, 20 MB per answer), and
the held request is fulfilled with them. A reload would not do: the CDN keeps serving
its cached 404 until a purge (which needs `BUNNY_API_KEY`), and reloading mid-run
restarts the game. Files the original lacks too (game bugs: `…Japanundefined`) are
let through and never asked again. A file too big to hand back is read back from the
storage zone (`GET games/{id}/file?path=`, no CDN, so no cached 404) and fulfilled the
same way. Every restored file is kept in the panel for the session and answers the game
whenever it asks again, so a reload (manual Repair, or auto-repair re-running the game
when the game had already seen the 404: a held request let go after 20 s, at most 3
reloads) gets the file even with edge still caching the 404. When the original lacks a
file, the repairer also looks in the mirror's own folder for the same name in another
case or Unicode form (pghub_scrapper `Fixer.same_asset`, exact branch) and copies it
under the asked name. A held request is let go after 20 s whatever happens, and three
failed calls in a row turn auto-repair off, so the game is never left waiting on us.
A game the server cannot repair (not on our CDN, or no scraped original) says so in
the log (`repair_note`) instead of auto-repair doing nothing silently. The throttle on
`repair` is 120 a minute for the bursts a game makes at load.

**Shot judging is screens.py's**, ported to JS (`lib/shots.js`): `frame_stats`,
`reject_reason`, `score`, 16×16 `too_similar` (7 for HTML), `shifted_diff`. Auto
mode drops a duplicate instead of keeping it, or one dialogue scene fills the
strip. Manual shots are always kept and ticked. Checked against Python on real frames: brightness, contrast, colour, flat and the
16×16 difference within 2%; detail 4–8% lower (browser resampling is softer than
PIL's), far from its 2.2 / 4 thresholds. Not ported: OCR (`text_heavy`,
`error_on_frame`) — no Tesseract in the browser; the admin unticks those.

**Auto-play is screens.py's rules driver, ported method for method**
(`player/session.js`, Python line numbers in the comments): RPG Maker through the
engine (`burst_engine`, `rm_step`), Ren'Py through `renpy_exec` (`renpy_step`), HTML
through the DOM (`dom_step`), anything else by Space / click spots / hover sweep.
Not ported: the AI tester, the doctor, OCR, saved paths and memory, the replay
checkpoint. Where it differs from screens.py, on purpose, each with a comment:

- **Ren'Py dialogue reads the engine, not pixels** (`burstRenpy`): the current
  statement and the master layer's images. A Ren'Py web game keeps its main thread
  busy, so each CDP screenshot takes 0.3-2 s even on a real GPU (measured in plain
  Playwright too); screens.py's pixel `burst` took ~6 s a line on Dreamland.
- **Ren'Py screens the AI tester gets past in Python, by rule:** a main menu with no
  `Start` action (Dreamland: tries its buttons in turn), a popup over the menu
  (Reunion's patch notes: its Got it / OK / Close), a menu screen opened by mistake
  (Escape), a name prompt of the game's own (Reunion's `call_screen("name_entry")`,
  read off the current statement), and HUD buttons (CHEATS, memories, replay, skip:
  never pressed; buttons wear out like `dom_step`'s links).

Measured on the local stack, 5 min budget, kept (of distinct): Dreamland 15 (18),
The Awakening 15 (28) in 116 s, Reunion 15 (38) in 102 s, all with no AI. HoleHouse
(Unity point-and-click) 2: canvas games without a DOM or engine bridge need the AI
tester, as in Python (3 there).

## Screens app (the desktop app replacing the extension)

`screens-app/` (Rust + Tauri) plays games by itself in its own Chrome, several at
once, with no clicks: claim the next game from the queue, play it (the extension's
player ported, plus Jev / Claude / OCR when the rules are stuck, as screens.py
does), repair its 404s, upload, finish, next. The extension stays until the app
matches it, then goes. Python's screens.py stays for the server's cron runs.

**Why a desktop app, not Rust for speed.** The game runs in Chrome's engine either
way and the screenshot wait is the game's own main thread. What the app buys is
its own Chrome (Chrome for Testing, pinned): flags an extension cannot set
(`--disable-background-timer-throttling`, `--disable-renderer-backgrounding`,
`--disable-backgrounding-occluded-windows`), so 2–4 games play at once off-screen,
and nothing for the admin to click.

**Measured (M3 Pro, 2026-11-16).** Four games in off-screen windows at once all draw
at full rate on the GPU (ANGLE Metal; 90–175 rAF/s) with screenshots of 25–60 ms, but
only with `Emulation.setFocusEmulationEnabled` on every window: RPG Maker games pause
when their window is not the focused one (two of three stopped after a second without
it). The app runs Chrome headless (`--headless=new --use-angle=metal`): no window, no
Dock icon, still Metal, 57–70 rAF/s, screenshots 31–84 ms (measured again after a
bug where chromiumoxide's own "--" prefix turned every flag into "----flag", which
Chrome ignored: until then every "headless" run was really a window). Chrome's
separate headless shell was tried and rejected: SwiftShader only, about half the
frame rate. "Watch the games in Chrome windows" runs it windowed instead. The Rust frame judging
matches screens.py within 1% on 30 real frames (the extension's canvas was 4–8% off on
detail). Rules player, four games at once, 3 minutes each: Dreamland 15 kept (16
distinct) in 184 s, Reunion 15 (39) in 112 s, The Awakening 15 (29) in 119 s, House
Chores 6, HoleHouse 1 (Unity: needs the tester).

**Only games nobody has approved yet are played (`ScreensEligibility`, owner's rule
2026-11-16).** A published game, or one approved on Game Approval (`game_reviews.
approved_at`; Approve publishes it, and a game unpublished afterwards stays approved),
is never listed in the app, queued, claimed or played, and a run's shots never go to
it: `startRun` answers 409 (`not_eligible`), queued items whose game was approved
meanwhile are closed at claim time ("not played: ..."), the automatic fill picks from
unpublished, unapproved games, and the app re-checks before uploading. The
extension's Start hits the same 409. An admin's manual upload without a run is still
allowed. **Exception, by hand (owner, 2026-11-21):** "Play now" in the app plays an
approved or published game too. The claim answers `allow_approved: true`, and the app
sends it with `startRun`, the upload and its pre-upload re-check. The queue and its
automatic fill never do. The list shows such games with "Approved too" (`approved=1`;
the row's `approved` flag); their shots replace the gallery only under the usual
"better run" rule. The list also takes `ids=` (just those rows, whatever the filters),
so a finished game's row is updated wherever it is in the list.

**The tester checks before it plays, and knows when to stop (`core/src/health.rs`,
`player/state.rs`).** An F95 draft's placeholder URL (`/games/f95-pending/<id>`, no
game behind it) was played for 4 minutes and its 404 page uploaded to the gallery.
Research on game-testing agents (Cradle, TITAN, Voyager, Agent S, VideoGameBench, the
Pokémon harnesses) found none that checks a game loaded; human testers always do. So:
- *Health gate* after loading: the game page's own HTTP status (a 4xx/5xx ends it),
  then its text (a short page with no canvas or frame and server/browser error words:
  404, not found, forbidden, access denied, 5xx, "this site can't be reached"). A folder
  URL tries `index.html` once. A broken game ends at once: outcome `broken_load`, the
  run failed with the reason, nothing uploaded, the queue item failed with `fatal`
  (no retries). The page is checked again after every step, and a frame shot over an
  error page is dropped.
- *Progress* per step: a new shot, a dialogue line, or a screen never seen. No progress
  for 2 steps and 60 s: one closer look (the AI, then a backtrack to an untried
  choice); 4 steps and 150 s: the run ends `unresponsive` (one screen) or `loop` (2-3
  screens), after a backtrack when one is left (TITAN's reflect-then-stop, TimeMachine's
  go back on repeating states). A hover sweep that found nothing on a screen is not
  repeated there. A run ending `unresponsive` / `loop` with at most one shot uploads
  nothing and is not retried.
- Every run ends with an outcome (`played`, `out_of_time`, `stopped`, `unresponsive`,
  `loop`, `broken_load`) and a short report (URL and fixes tried, document status,
  shots, files restored / still missing, failed requests, console errors, why it
  stopped), at the top of the run's log and in the app's game drawer.
- Drafts with the placeholder URL are left out of the list and the queue entirely.

**Broken at the source (`screens_broken_games`, owner's request 2026-11-16).** Auto-
repair copies a game's missing files from its original; when the original answers 404
too, nothing can fix the game here (The Fapocalypse: 13 files asked, all missing on the
original, attempt 3 still stuck). The app sends those paths with the run's end
(`missing_upstream` on `PATCH /runs/{run}`); when the run did not play (failed, or
outcome `broken_load` / `unresponsive` / `loop` / `error`) the server flags the game
(`ScreensBrokenGame::record`: the files, how the run ended, the run, a count of
runs). One such run is enough: the original's 404 is checked on the server, not a
flake. A run that played despite missing files flags nothing. A flagged game is not
eligible (`ScreensEligibility`, the catalog's `broken`): not listed, queued, claimed
or played, and the queue item fails at once (`fatal`). The list is in admin (Games →
**Screens: broken games**, with the files) and in the app (Games → "Broken at the
source (n)"), each with **Play again**, which clears the flag (re-upload the game
first, or the next run flags it again). `GET /api/screens/app/broken`,
`DELETE /api/screens/app/broken/{game}`.

**One Chrome per worker, up to 6, limited by memory (`chrome::Browsers`, measured
2026-11-16 on an M3 Pro, 18 GB, 3 minutes per game, `screens-app bench`).** Four games
in *one* Chrome share its GPU process and screenshot path: screenshots 0.6–2 s, The
Awakening 40 dialogue lines instead of 85, Dreamland 10 kept instead of 14. Each game
in its own Chrome plays as well as alone: 4 at once kept 15 / 15 / 15 / 8 (Awakening 87
lines, Reunion 145). 6 at once held; at 8 the swap was nearly full (11 of 12 GB) and the
heaviest game (Dreamland) slipped to 10 kept and 0.7 s screenshots. Each Chrome holds
about 1–2 GB, so memory is the ceiling: the automatic worker count adds a worker only
while ≥ 20% of memory is free (and games keep ≥ 20 fps, screenshots < 2 s), drops one
under 8%, and stops at 6 (`max_workers`). Each slot has its own profile
(`profile-<slot>`); its Chrome starts when the slot first plays (slot 0 at Start, so a
launch problem shows at once) and closes when the slot goes.

**Two games per Chrome (2026-11-30, `chrome::Browsers`, `SCREENS_PER_CHROME`, default 2).** Re-measured with `screens-app bench --per-chrome N` (M3 Pro 18 GB, 3 min, Awakening / Dreamland / Reunion / House Chores), footprint by process kind (`memory::by_kind`): 4 Chromes 7.29 GB (1.82 GB a game: GPU 3.14, renderers 3.64, browser 0.34, helpers 0.16); 2 per Chrome 6.20 GB (-15%), kept 15/15/15/4 and lines as good, shots 56-603 ms; 4 in one 5.83 GB (-20%) but shots 0.3-0.6 s and Dreamland 64 lines / 10 kept instead of 100 / 15. What sharing saves is each Chrome's own part (GPU process ~270 MB, browser ~85 MB, small renderers ~100 MB); each game's own GPU memory and renderer stay. Settings → "Games per Chrome": Automatic (2) or a fixed 1-4 (`games_per_chrome`; a change applies to games that start after it, which join only Chromes started under the same number). Slots 2k and 2k+1 share a Chrome; it ends when neither uses it, drains after 4 games, and ending one game (memory guard, watchdog, sleep) closes only its window while the Chrome answers. Closing a game's window frees its memory (Dreamland: 1824 -> 269 MB within 10 s), so the "closed renderer held 1.3-1.8 GB" below no longer reproduces.

**Change checks in the page (2026-11-30, `tab.rs` `PEEK_JS`).** The player's "has anything changed?" checks read the game's canvas in its own renderer after the next frame (WebGL contexts get `preserveDrawingBuffer`, `js::PRESERVE_JS`), not a `Page.captureScreenshot`, which is composited and encoded in the browser and GPU processes all games of a shared Chrome wait on. HTML games (no canvas over half the view) still use screenshots; kept shots always do. Bench, 4 games, 2 per Chrome: Dreamland 14 kept / 89 lines (13 / 81 without), its screenshots 166 ms (608-1182). 4 per Chrome is still slower (Anime Verse Island 24 lines instead of 43), so 2 stays the default.

**Memory over a long session (2026-11-16).** The app grew to ~10 GB over a day. The
window kept every run's kept shots full size (0.5-1 MB each, up to 120 per game) for
every game played in the session: ~33 MB per game measured, so ~300 games is ~10 GB.
Now the window gets a 480 px preview of each shot (~25x smaller), keeps the log, shots
and report of the last 30 finished games only (the log files keep all), a heal round
stops the previous round's game (`about:blank`) instead of leaving it running beside the
next, and each worker's Chrome is restarted after every game (`CHROME_GAMES`, see "Memory
limit"). Measured with 100 games x 40
shots: the window's heap stays ~70 MB.

**Choosing the shots (2026-11-17).** The gallery is chosen from up to 200 candidates by
the local models and Claude, women first, without the game's UI, varied across women,
places and framings: every rule, model and measurement is in
[screens-jev-rules.md](screens-jev-rules.md), sections G-J; the explainer is
[../docs/screens-explainer.html](../docs/screens-explainer.html). Off in Settings, or
before the ~680 MB of models are downloaded: the score-only pick as before.

**Memory limit (`core/src/memory.rs`, owner's request 2026-11-17).** With 6 games
macOS ran out of memory ("bsfg Screens 17.72 GB" in Force Quit: macOS counts the app's
Chromes under it). Measured with 6 running: 16 GB of physical footprint (resident +
compressed + GPU) where RSS showed 3.4 GB; a closed game's renderer still held 1.3-1.8 GB
ten minutes later beside the next game, and each GPU process ~1 GB. So:
- a fresh Chrome per game (`CHROME_GAMES` = 1; a start costs a couple of seconds);
- every 10 s the app sums the footprint of each worker's Chrome tree (`proc_pid_rusage`
  `ri_phys_footprint`, what Force Quit and `footprint` show; checked against `footprint`)
  plus its own. Limit: Settings → "Memory limit for the games" (default half of the
  machine's memory). Over it: one game fewer at once (the slot ends after its game; one
  step per 30 s). 20% over: the heaviest game's Chrome is ended now and its game goes
  back to the queue. No game is added (automatic or fixed count) while over 80% of it.
  The header shows "memory used / limit". Not measured on Windows yet (no limit there).

**The queue (`screen_queue_items`, `App\Services\Screens\ScreenQueue`).**
- Picked games come first: the Games list's "Queue for screens" bulk action or the
  app's Queue button (priority 10).
- Otherwise the claim adds the next game short on screenshots: published, with a
  URL, fewer than `screens.queue.min_shots` (8) in its gallery, no run and no failed
  item within `cooldown_days` (14). Mirrored games (repairable) come before games
  hosted elsewhere, which play with repair off; fewest screenshots first.
- One claim at a time (an atomic lock), so two workers on any machines never get
  the same game. A claim not finished in `claim_minutes` (30) goes back (its run
  is marked failed); after `max_attempts` (3) the item is failed, and an admin's
  Retry on Games → Screens queue puts it back.
- pghub_scrapper's server run claims from the same queue, so the app and cron
  never play one game at once.

**The games list and the fill read a stored catalog (`ScreensCatalog`).** A `games`
row is ~100 KB (descriptions, translations), so any query over all games reads the
whole ~300 MB table (30 s on dev). Built inside the request with no lock, every
request that missed the cache started its own build; a few at once saturated MySQL
and PHP-FPM and every request on dev, even a 401, took ~16 s. Now:
- the catalog (id, name, engine, URL, published, screenshot counts, last run) is
  stored for good and served whatever its age; older than 10 minutes, it is rebuilt
  after the response is sent (`app()->terminating`, no queue worker needed);
- one build at a time (`Cache::lock`); a build, once started, finishes
  (`ignore_user_abort`, 600 s limit);
- only the very first build runs in a request; others get 503 `preparing` with
  `Retry-After: 20`, and the queue hands out nothing until it exists;
- four plain queries merged in PHP (games, screenshot counts, captured counts by a
  LIKE on both JSON spellings, last run): no derived-table joins, no JSON function per
  media row; each part's ms is logged ("screens catalog built") and in the list's meta;
- a run that starts or uploads patches its own game's row.
The app sends one list request at a time (the newest wish waits for the one in
flight) and never re-sends a dropped list request at once.

**AI through the server (`ScreensAiController`).** `POST /api/screens/ai/jev` and
`/ai/claude` pass the app's requests on with the server's keys (`TYPESAFE_API_KEY`,
`SCREENS_CLAUDE_API_KEY`: an API key, never a logged-in account). Every call is
logged to `screen_ai_calls` with its cost (Claude from the answer's usage and
`screens.ai.claude_prices`; a model without a price is refused) and added to its
run. Caps in `screen_app_settings`, edited on the Screens app page: per run (300
Jev, 20 Claude calls) and per UTC day (3,000 Jev calls, $10 of Claude). A capped
call answers 429 with `cap: true`, and the app plays on rules-only.

**AI keys on the machine, direct calls (owner's request 2026-11-16).** An admin can
paste a TypeSafe (Jev) and an Anthropic key into the app's Settings; they go to the OS
keychain (`bsfg-screens` / `ai-typesafe`, `ai-anthropic`), never config.json. With a
key the app calls the service directly (`core/src/ai_client.rs`: Jev 30 s, Claude look
60 s / namer 180 s, one retry on 429/5xx), saving the round trip through the site;
without one it uses the proxy above. Each direct call is reported afterwards, off the
play path, to `POST /api/screens/ai/usage` (priced and logged like a proxied call), so
run costs, the admin's spend and the daily caps stay right; the per-run caps are
applied in the app from `GET ai/usage`. Settings has Test per key and a Claude model
choice (default claude-sonnet-5-5). Trap found on the way: Laravel's
ConvertEmptyStringsToNull turned every `""` in the proxied body into `null` (the look
schema's `""` key enum value reached Anthropic as None: every proxied Claude look was
rejected, "Enum value None does not match declared type 'string'"); the proxy now
forwards the raw JSON body.

**Play memory on the server (`game_play_memories`).** screens.py's
`data/play_hints/<slug>.json` (popups, menus and warnings with their fingerprint
and the click that worked) shared by every machine: `GET/PUT
games/{id}/memory`; a PUT's keys replace the same keys (the last success wins),
`forget` drops a click that stopped working. The claim hands it out with the game.

**A weaker run never replaces a better gallery.** The app's upload sends `total`
(shots in this run) with `replace`; when that is fewer than the gallery's captured
shots, nothing is changed, the answer says `kept_existing` and the run records it.
A run whose gallery was chosen with the vision models first judges the old captured
shots by the same rules (`spec/screens-jev-rules.md` K): only shots that pass the
rejects, show no dialogue box and are not a repeat of another count. When the run has
at least as many picks as the old gallery has such good shots, it sends `better`
with `replace` and the server replaces the gallery whatever its size; otherwise the
count rule above decides.
Admin uploads are never touched either way, and the namer's alt text goes only on
the run's own shots.

**Images only.** A Ren'Py web build's own art (`art.rs`) without playing the game:
picked in the app's games list, or every unapproved Ren'Py, RPG Maker, Twine and HTML game with fewer than 8
screenshots at once (the header's Images only, `images_auto`; none twice), kept in a queue on that computer
(`images-queue.json`), apart from the server's play queue. Two games at a time,
beside the workers that play, with no Chrome; started on its own it plays nothing and
stops when the queue is empty. The images are chosen with the local models and
Claude and uploaded by the same rules as a run's (outcome `art`; approved games too,
as Play now). The fetch stops at 60
distinct pictures (`art::WANT`; 160 took the local models 2.5-15 min a game), looked at
while the next ones download. Nothing is played or repaired: the game stays in the app's Images only
list, to be queued for a full run, until one is done there. The server counts it as a
run, so the automatic fill leaves the game alone for `cooldown_days`: a full run has
to be queued. A game with no image list is marked so and leaves no run on the server.
Twine and RPG Maker games too (`art_lists.rs`, 2026-12-21): a Twine page names all its
images, RPG Maker's event files the pictures they show (scrambled ones read with the
key in System.json). No sizes are given: up to 320 are tried, for 60 solid scenes of
600x337 or more, wider than high. Of 19 Twine games checked, 13 had 15+ of 30 images
failing, real 404s on our CDN (the mirror's download never met them): the wanted ones
are asked from the original through `repair`. RPG Maker pictures are often characters
on a clear ground, left out: some games fill a gallery (27 of 30 solid), others none.
Unity, Godot and other HTML games name no usable list.
When its images filled the gallery (8 or more, `images::ENOUGH`), the full run on that
computer is for repairs only: 5 minutes of play at most with its replays, no images
fetched again, nothing uploaded, the gallery left as it is.
One game's images and its full run never run at the same time on one computer; two
computers do not know of each other's images.

**Repair aliases.** `repair` takes `aliases: {path: other file}` (Jev's
`pick_alias`: the same asset under another name) for a file neither the original
nor the mirror has; the alias is copied under the asked name.

**Install and connect.** The Screens app page lists the installers in
`storage/app/screens-app/` (`.dmg`, `.msi`, `.exe`), and Connect app opens
`bsfg-screens://connect?server=…&token=…` (the token shown once to paste if the
link does not open the app). The app's updater asks `GET app/latest?current_version=`
and gets `storage/app/screens-app/latest.json` (Tauri's manifest) when it is newer.
Admins only for now; content writers are deferred.

## Traps

**FOCUS_JS makes the page always report itself visible**, so the panel's frozen
check cannot tell a hidden tab from a hung game; keep the game tab in front.

**A hidden tab stops drawing.** Its rAF counter stops too, so the frozen check
skips tabs that are not visible, and Auto does nothing then.

**`externally_connectable` and `host_permissions` are a fixed list** (sexgames.tv,
bestfreesexgames.com, bsfg.test, porngames.test, localhost). An admin on another host sees "extension
not found".

**`composer.lock` was resolved on PHP 8.2** with `--ignore-platform-req=php`
(`platformcommunity/flysystem-bunnycdn` wants 8.3). Production is 8.3.

## Verifying

```bash
CACHE_STORE=array php -d memory_limit=1G vendor/bin/pest tests/Feature/Screens tests/Feature/ScrapedGames/AttachScrapedGameScreenshotsTest.php
```

By hand, local Docker: Screens extension → Download, load unpacked, Connect.
Games → a mirrored game → Actions → Play & screenshot: the tab and panel open and
the game loads. Capture 10, untick 2, Upload: 8 more in the gallery. Delete one
image file of the game on Bunny, Reload: the panel lists it as missing; Repair
copies it back and the reload is clean.
