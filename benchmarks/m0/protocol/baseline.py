# SPDX-License-Identifier: MIT
"""A4 trust anchors, strict JSON comparison and independent A3 probes."""
import hashlib
import json
import math
import struct
from pathlib import Path

HERE = Path(__file__).resolve().parent
A3 = HERE.parent
PINS = {
    "manifest_sha256": "ce8568671158a6c0d7109715a39074ddc91d32b4be4e0d14735eec86467d021c",
    "inputs_sha256": "c50f3a124768c85121a99cbc162d522860b6bfaa3474f33c3bc24c761201dd67",
}
PARAMETERS = {
    "G01": {
        "precision_min": 0.99, "recall_min": 0.95, "max_removed_fraction": 0.05,
        "protected_deletions": 0, "require_preview_equality": True,
        "boundary": {"case": "G01-5", "accept": [950000, 1000000], "reject": [0, 50001]},
        "over_limit": "assert_failed", "changed_since_preview": "stale_rev",
        "empty": "empty_selection",
    },
    "G02": {"space": "world", "inclusive": True, "test": "center", "soft_clip": False},
    "G03": {
        "linear_red_gain": 1.1, "clamp": [0, 1], "alpha_gain": 0.8,
        "writable": ["f_dc_0", "opacity"], "max_error": 1e-5, "empty": "unchanged",
    },
    "M03": {"cap": False, "max_area_relative_error": 0.002, "outside_epsilon_per_D": 1e-6},
    "X02": {"cameras": "cameras.json", "changed_camera": "stale_view",
            "unavailable_gpu": "render_failed"},
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def same(path, actual, reference):
    """Closed records, ordered arrays, exact wire types (including true vs 1)."""
    require(type(actual) is type(reference), f"{path}: expected {type(reference).__name__}")
    if isinstance(reference, dict):
        require(actual.keys() == reference.keys(),
                f"{path}: missing {sorted(reference.keys()-actual.keys())}, "
                f"extra {sorted(actual.keys()-reference.keys())}")
        for k, v in reference.items():
            same(f"{path}.{k}", actual[k], v)
    elif isinstance(reference, list):
        same(path + ".length", len(actual), len(reference))
        for i, v in enumerate(reference):
            same(f"{path}[{i}]", actual[i], v)
    elif actual != reference:
        raise ValueError(f"{path}: got {str(actual)[:100]!r}, expected {str(reference)[:100]!r}")


def decode(data):
    def unique(pairs):
        record = {}
        for key, value in pairs:
            require(key not in record, f"duplicate key {key}")
            record[key] = value
        return record

    def finite(s):
        number = float(s)
        require(math.isfinite(number), f"nonfinite {s}")
        return number

    return json.loads(data, object_pairs_hook=unique, parse_float=finite, parse_constant=finite)


def digest(data):
    return hashlib.sha256(data).hexdigest()


def glass_probe(params, labels, path=None):
    """Each G03 glass band is constant in DC and logit. Read one row per band."""
    clamped = 0
    probes = [(-1, -2), (0.5, 0), (1.75, 6)]
    if path:
        with path.open("rb") as stream:
            header = stream.read(2048).index(b"end_header\n") + len(b"end_header\n")
            for i, group in enumerate(labels["edited"]):
                stream.seek(header + 236 * group["ids"][0])
                row = struct.unpack("<59f", stream.read(236))
                probes[i] = row[3], row[-8]
    low, high = params["clamp"]
    for group, (dc, logit) in zip(labels["edited"], probes, strict=True):
        red = (0.5 + dc / math.sqrt(4 * math.pi)) * params["linear_red_gain"]
        alpha = params["alpha_gain"] / (1 + math.exp(-logit))
        if not low <= red <= high:
            clamped += len(range(*group["ids"]))
        for attr, value in [("red", min(high, max(low, red))), ("alpha", alpha)]:
            require(abs(group[attr] - value) <= params["max_error"],
                    f"G03.{attr} mismatch at {group['ids']}")
    same("G03.clamped", clamped, labels["clamped"])


def label_probes(data, inputs):
    """Cross-check A4 parameters against the frozen analytic labels."""
    p = data["A4"]
    boundary = p["G01"]["boundary"]
    noise = data["cases"][boundary["case"]]["labels"]["noise"]
    same("G01 noise", noise, boundary["accept"])
    for name, case in data["cases"].items():
        labels = case["labels"]
        file = case["files"][0]
        if name.startswith("G01-"):
            policy = p["G01"]
            start, end = labels["noise"]
            same(f"{name} retained", file["vertices"] - (end - start), labels["retained"])
            protected = max(0, min(end, labels["protected"][1]) - max(start, labels["protected"][0]))
            same(f"{name} protected deletions", protected, policy["protected_deletions"])
        elif name.startswith("G02-"):
            low, high = labels["box_m"]
            count = math.prod(len(range(*r)) for r in labels["keep_grid_ijk"])
            same(f"{name} kept", count + len(labels["keep_probes"]), labels["kept"])
            if inputs:
                with (inputs / file["path"]).open("rb") as stream:
                    stream.seek(stream.read(2048).index(b"end_header\n") + len(b"end_header\n"))
                    rows = struct.iter_unpack("<14f", stream.read(16 * 56))
                kept = []
                for i, (x, y, z, *_) in enumerate(rows):
                    world = (1 + x/100, z/100, -y/100)
                    if p["G02"]["inclusive"] and all(a <= b <= c for a, b, c in zip(low, world, high)):
                        kept.append(i)
                same(f"{name} keep_probes", kept, labels["keep_probes"])
        elif name.startswith("G03-"):
            glass_probe(p["G03"], labels, inputs and inputs / file["path"])
        elif name.startswith("M03-"):
            ring = labels["ring_yz"]
            perimeter = sum(math.dist(a, b) for a, b in zip(ring, ring[1:] + ring[:1]))
            low, high = labels["box_m"]
            area = perimeter * (high[0] - low[0])
            error = abs(area / labels["area_m2"] - 1)
            require(error <= p["M03"]["max_area_relative_error"], f"{name} area")
            eps = math.dist(*file["world_aabb_m"]) * p["M03"]["outside_epsilon_per_D"]
            if not p["M03"]["cap"]:
                require(math.dist(labels["open_rings_x"], [low[0], high[0]]) <= eps,
                        f"{name} open rings")


def check(manifest=A3 / "manifest.json", inventory=HERE / "inputs.sha256", inputs=None):
    raw = manifest.read_bytes()
    data = decode(raw)
    p = data["A4"]
    same("manifest.A4", p, PARAMETERS)
    files = [f for case in data["cases"].values() for f in case["files"]] + data["negative"]
    paths = [f["path"] for f in files]
    same("A3 files", len(paths), 42)
    same("A3 distinct paths", len(set(paths)), 42)
    # Reproduce LC_ALL=C shasum -a 256 *.ply *.obj negative/* (two spaces, LF).
    files.sort(key=lambda f: (f["path"].startswith("negative/"),
                              f["path"].endswith(".obj") and "/" not in f["path"], f["path"]))
    listing = "".join(f"{f['sha256']}  {f['path']}\n" for f in files).encode("ascii")
    actual = inventory.read_bytes()
    require(actual == listing, "inputs.sha256 content differs from manifest file references")
    same("inputs.sha256 digest", digest(actual), PINS["inputs_sha256"])
    same("manifest.json digest", digest(raw), PINS["manifest_sha256"])
    cameras = (A3 / p["X02"]["cameras"]).read_bytes()
    same("cameras.json digest", digest(cameras), data["cameras_sha256"])
    if inputs is not None:
        observed = sorted(str(f.relative_to(inputs)) for f in inputs.rglob("*") if f.is_file())
        same("A3 input paths", observed, sorted(paths))
    for f in files if inputs is not None else data["negative"]:
        path = (inputs or A3) / f["path"]
        same(f"{path} bytes", path.stat().st_size, f["bytes"])
        with path.open("rb") as stream:
            same(str(path), hashlib.file_digest(stream, "sha256").hexdigest(), f["sha256"])
    label_probes(data, inputs)
    return data, decode(cameras)
