# SPDX-License-Identifier: MIT
"""Read A3 in memory, sending four camera/label rows and one verified PLY to Rust."""
from hashlib import sha256
from io import BytesIO
import json
from pathlib import Path
import sys

root = Path(__file__).resolve().parents[3] / "benchmarks/m0"
sys.path.insert(0, str(root))
import generate

manifest = json.loads((root / "manifest.json").read_bytes())
case = manifest["cases"][f"X02-{sys.argv[1]}"]
blob = (root / "cameras.json").read_bytes()
assert sha256(blob).hexdigest() == manifest["cameras_sha256"]
cameras = json.loads(blob)
assert cameras["projection"] == "orthographic"
assert [cameras[k] for k in ("height_m", "near_m", "far_m")] == [6, 1, 17]
assert cameras["render"]["background_linear"] == [0.125] * 3
assert cameras["render"]["output"] == "sRGB"
assert [v["id"] for v in cameras["views"]] == ["front", "right", "back", "left"]
for v in cameras["views"]:
    assert v["viewport"][2:] == [384, 384]
    mask = case["labels"]["views"][v["id"]]["mesh_mask"]
    print(*sum(v["world_to_view"], []), *mask, flush=True)

mesh = next(f for f in case["files"] if f["kind"] == "MeshPLY")
ply = BytesIO()
ply.write(generate.ply(mesh["vertices"], generate.XYZ + generate.NORMAL, mesh["faces"]))
generate.panels(ply, int(sys.argv[1]))
assert sha256(ply.getvalue()).hexdigest() == mesh["sha256"]
sys.stdout.buffer.write(ply.getvalue())
