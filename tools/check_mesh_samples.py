"""M01-scale binary PLY with known thickness and known translation.

Ten gridded solids, three isolated missing triangles, duplicates and zero area
faces. This is a generated diagnostic workload, not an M0 fixture or a repair.
"""
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
from time import perf_counter


def fixture(path, offset):
    vertices = bytearray()
    faces = []
    for panel in range(10):
        start = len(vertices) // 12
        for z in (0, 1):
            for y in range(100):
                for x in range(75):
                    vertices.extend(struct.pack("<fff", x + panel * 80, y, z + offset))

        def quad(a, b, c, d):
            faces.extend([(a, b, c), (a, c, d)])

        for y in range(99):
            for x in range(74):
                a = start + y * 75 + x
                quad(a, a + 75, a + 76, a + 1)
                a += 7500
                quad(a, a + 1, a + 76, a + 75)
        for first, stride, count in [(0, 1, 74), (74, 75, 99),
                                      (7499, -1, 74), (7425, -75, 99)]:
            for i in range(count):
                a = start + first + i * stride
                quad(a, a + stride, a + stride + 7500, a + 7500)
    for i in (12000, 8000, 4000):
        del faces[i]
    faces.extend(faces[30000:30020])
    faces.extend([(0, 0, 1)] * 23)
    assert len(faces) == 300000
    header = """ply
format binary_little_endian 1.0
element vertex 150000
property float x
property float y
property float z
element face 300000
property list uchar int vertex_indices
end_header
"""
    with path.open("wb") as f:
        f.write(header.encode())
        f.write(vertices)
        f.writelines(struct.pack("<Biii", 3, *v) for v in faces)


def check(binary, directory):
    fixture(directory / "a.ply", 0)
    fixture(directory / "b.ply", 0.25)
    with subprocess.Popen([binary], cwd=directory, text=True, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as proc:
        def call(tool, **args):
            start = perf_counter()
            proc.stdin.write(json.dumps(dict(session="m01", tool=tool, args=args)) + "\n")
            proc.stdin.flush()
            answer = json.loads(proc.stdout.readline())
            print(args.get("topic", tool), perf_counter() - start, "seconds", file=sys.stderr)
            assert answer["ok"], answer
            print(json.dumps(answer, sort_keys=True, allow_nan=False))
            return answer.get("value")

        call("eval", key="pair", p=[dict(op="load", args=[p, "mesh"]) for p in ("a.ply", "b.ply")])
        wall = call("inspect", topic="mesh.wall", id="m1")
        assert wall["live"] == 300000 and wall["degenerate"] == 23
        assert wall["open"] == 29993 and wall["unoriented"] == 30016
        assert wall["hits"] == 8 * 29996 and wall["minimum"]["distance_m"] == 1
        d = call("inspect", topic="mesh.distance", id="m2", q=dict(reference="m1"))
        for key, n in [("a_to_b", 1), ("b_to_a", 1), ("symmetric", 2)]:
            assert d[key]["samples"] == n * 299977
            s = d[key]["statistics"]
            # A corresponding translated point is always 0.25 m away.
            # Horizontal exterior centroids attain that bound on each side.
            assert s["max_m"] == s["p95_m"] == 0.25
            assert 0 < s["rms_m"] <= 0.25
        proc.stdin.close()
        assert proc.wait() == 0


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        check(Path(sys.argv[1]).resolve(), Path(tmp))
