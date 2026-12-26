"""Independently compare every frozen M0 OBJ to its Rust round-trip."""
from collections import Counter
import math
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "benchmarks" / "m0"))
import generate
import verify


def angle(a, b):
    x, y, z = a
    u, v, w = b
    cross = math.hypot(y*w-z*v, z*u-x*w, x*v-y*u)
    return math.degrees(math.atan2(cross, x*u+y*v+z*w))


def compare(source, output, record):
    # This fixture subset emits positive indices and the same table order.
    # Compare all table rows (even unused ones) and every corner's exact
    # triple. Equality of all three indices preserves even coincident seams.
    maxima = dict.fromkeys(("v", "vt", "vn"), 0.)
    counts = Counter()
    groups = []
    first_uv = {}
    seams = set()
    with source.open() as original, output.open() as exported:
        for line, (left, right) in enumerate(zip(original, exported, strict=True), 1):
            tag, *a = left.split()
            other, *b = right.split()
            assert tag == other and len(a) == len(b), line
            counts[tag] += 1
            if tag in maxima:
                p, q = tuple(map(float, a)), tuple(map(float, b))
                assert all(map(math.isfinite, q)), line
                if tag == "v":
                    error = math.dist(p, q)
                elif tag == "vt":
                    error = max(abs(x-y) for x, y in zip(p, q))
                else:
                    assert math.hypot(*q) > 0, line
                    error = angle(p, q)
                maxima[tag] = max(maxima[tag], error)
            elif tag in ("g", "o"):
                assert a == b, line
                groups.append((tag, *b))
            else:
                assert tag == "f" and a == b and len(b) == 3, line
                for token in b:
                    i, j, k = map(int, token.split("/"))
                    assert 0 < i <= counts["v"] and 0 < j <= counts["vt"] and 0 < k <= counts["vn"], line
                    if first_uv.setdefault(i, j) != j:
                        seams.add(i)
    assert counts["f"] == record["faces"]
    assert groups == [("g", f"wall_{i}") for i in range(4)] and len(seams) == 404
    epsilon = 1e-6 * math.dist(*record["world_aabb_m"])
    assert maxima["v"] <= epsilon and maxima["vt"] <= 1e-6 and maxima["vn"] <= .1
    print(f"{source.stem}  faces={counts['f']}  groups={len(groups)}  seam_vertices={len(seams)}  "
          f"corner_indices=exact  max_world_m={maxima['v']:g}  epsilon_m={epsilon:.9g}  "
          f"max_uv={maxima['vt']:g}  max_normal_deg={maxima['vn']:g}", flush=True)


def main():
    if not __debug__:
        raise SystemExit("Assertions must be enabled")
    with TemporaryDirectory() as directory:
        root = Path(directory)
        for name, case in verify.MANIFEST["cases"].items():
            for record in case["files"]:
                if record["kind"] != "OBJ":
                    continue
                assert case["frame"] == "world" and name.startswith("M03-")
                source = root / record["path"]
                with source.open("x", encoding="ascii", newline="\n") as stream:
                    generate.tube(stream, int(name.split("-")[1]))
                verify.checked(root, record)
                output = root / ("out-" + source.name)
                subprocess.run([
                    "cargo", "run", "--quiet", "--release", "--offline", "--locked",
                    "-p", "energon-domain", "--example", "mesh_obj_roundtrip", "--",
                    source, output,
                ], cwd=ROOT, check=True)
                verify.check_tube(output, record, case["labels"])
                compare(source, output, record)


if __name__ == "__main__":
    main()
