"""Write screens.py's own numbers for a folder of frames, for core/tests/parity.rs.

    <pghub_scrapper>/.venv/bin/python tools/shots_parity.py <pghub_scrapper> <frames dir>
    SCREENS_PARITY_DIR=<frames dir> cargo test --test parity

Frames stay out of the repo (game art); the test is skipped without the variable.
"""
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(sys.argv[1]).resolve()))
import screens  # noqa: E402

frames = sorted(p for p in Path(sys.argv[2]).iterdir() if p.suffix.lower() in (".jpg", ".png"))
out = {}
for p in frames:
    st = screens.frame_stats(p)
    out[p.name] = {
        "stats": st,
        "reason": screens.reject_reason(st),
        "fp": screens.fingerprint(p).flatten().tolist(),
        "shift": screens.shift_thumb(p).flatten().tolist(),
    }
names = [p.name for p in frames]
out["_pairs"] = [
    {"a": a, "b": b, "shifted": screens.shifted_diff(screens.shift_thumb(Path(sys.argv[2]) / a),
                                                     screens.shift_thumb(Path(sys.argv[2]) / b))}
    for a, b in zip(names, names[1:])
]
(Path(sys.argv[2]) / "expected.json").write_text(json.dumps(out))
print(f"{len(frames)} frames -> {Path(sys.argv[2]) / 'expected.json'}")
