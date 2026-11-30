# bsfg Screens (desktop app)

Plays the site's games by itself, several at once, in its own Chrome: takes the next
game from the server's queue (games an admin queued first, then those short on
screenshots), plays it, copies missing files from the original while it plays, keeps
the best screenshots, has Claude name them, uploads them and goes on. No clicks.
See `spec/browser-screens.md`, "Screens app".

- `core/` — the engine (Rust): Chrome for Testing (pinned, `chrome.rs`), the player
  (`player/`: a port of `browser-extension/player/session.js`, itself screens.py's rules
  driver), auto-repair (`monitor.rs`), frame judging (`shots.rs`, matches screens.py
  within 1%), Jev / Claude / memory (`ai.rs`, through the server's proxy), OCR
  (`ocr.rs`, Tesseract), the worker loop (`worker.rs`). Also a CLI.
- `app/` — the window (Tauri v2): connect, the games list, workers, settings.
- `ui/` — the window's page (Svelte 5 + Tailwind).

## Build

    cd ui && npm install && cd ..
    cd app && ../ui/node_modules/.bin/tauri build --bundles app,dmg   # macOS
    # Windows (on Windows): ..\ui\node_modules\.bin\tauri build --bundles nsis,msi

Publish: copy the `.dmg` / `.exe` / `.msi` to the server's `storage/app/screens-app/`
(the admin's Screens app page lists them).

## CLI

    cargo build --release -p screens-core
    SCREENS_SERVER=https://… SCREENS_TOKEN=… target/release/screens-app run            # the loop
    SCREENS_SERVER=… SCREENS_TOKEN=… target/release/screens-app play 3126 3128          # these games
    target/release/screens-app try <game url> --engine renpy --out shots/              # no server
    target/release/screens-app smoke <url> <url>…                                     # frame rate check

## Tests

    cargo test --release -p screens-core
    # frame judging against screens.py on real frames (kept out of the repo):
    <pghub_scrapper>/.venv/bin/python tools/shots_parity.py <pghub_scrapper> <frames dir>
    SCREENS_PARITY_DIR=<frames dir> cargo test --release --test parity
    # the local models against the owner's labels (bench/eval, kept out of the repo), gated:
    # fails when a number is more than 3 points worse than bench/eval-baseline.json (~8 min)
    target/release/screens-app eval --baseline bench/eval-baseline.json
    # after a change that is meant to move them: --save-baseline bench/eval-baseline.json

The in-game scripts in `core/js/screens.json` come from screens.py:
`tools/sync_screens_js.py <pghub_scrapper>` writes them.
