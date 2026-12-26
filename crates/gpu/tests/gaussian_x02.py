# SPDX-License-Identifier: MIT
"""Emit A3 views, labels and the verified SH3 PLY without changing the fixture tree."""
from hashlib import sha256
from io import BytesIO
import json
from pathlib import Path
import sys

root = Path(__file__).resolve().parents[3] / "benchmarks/m0"
sys.path.insert(0, str(root))
import generate

variant = int(sys.argv[1])
manifest = json.loads((root / "manifest.json").read_bytes())
case = manifest["cases"][f"X02-{variant}"]
blob = (root / "cameras.json").read_bytes()
assert sha256(blob).hexdigest() == manifest["cameras_sha256"]
cameras = json.loads(blob)
assert cameras["projection"] == "orthographic"
assert [cameras[k] for k in ("height_m", "near_m", "far_m")] == [6, 1, 17]
render = cameras["render"]
assert render["background_linear"] == [0.125] * 3 and render["output"] == "sRGB"
assert render["selected_linear"] == [1, 0, 0] and render["unselected_linear"] == [0.25] * 3
assert [v["id"] for v in cameras["views"]] == ["front", "right", "back", "left"]
labels = case["labels"]
assert labels["selected"] == [0, 100000] and labels["landmark_id"] == 0
for v in cameras["views"]:
    assert v["viewport"][2:] == [384, 384]
    label = labels["views"][v["id"]]
    print(*sum(v["world_to_view"], []), *label["selection_mask"], *label["marker_px"], flush=True)

gs = next(f for f in case["files"] if f["kind"] == "SH3")
ply = BytesIO()
ply.write(generate.ply(gs["vertices"], generate.gaussian_fields(45)))
ply.writelines(generate.selection(variant))
assert sha256(ply.getvalue()).hexdigest() == gs["sha256"]
sys.stdout.buffer.write(ply.getvalue())
