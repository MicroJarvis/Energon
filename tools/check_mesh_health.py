"""Black-box F1 regression. Run with a path to the debug or release energon CLI."""

from collections import Counter, defaultdict
from fractions import Fraction
import json
import math
from pathlib import Path
import random
import struct
import subprocess
import sys
import tempfile


def components(edges):
    neighbours = defaultdict(set)
    for a, b in edges:
        neighbours[a].add(b)
        neighbours[b].add(a)
    unseen = set(neighbours)
    count = 0
    while unseen:
        stack = [unseen.pop()]
        count += 1
        while stack:
            new = neighbours[stack.pop()] & unseen
            stack.extend(new)
            unseen -= new
    return count


def reference(points, faces, shift):
    """Integer coordinates in units of 2**shift. Use vertex links, not corner unions."""
    incidence = defaultdict(list)
    links = defaultdict(list)
    originals, duplicates, degenerate = {}, [], []
    areas, six = [], 0
    diagonal2 = sum((max(axis) - min(axis))**2 for axis in zip(*points))
    for row, face in enumerate(faces):
        a, b, c = (points[v] for v in face)
        u = [x - y for x, y in zip(b, a)]
        v = [x - y for x, y in zip(c, a)]
        normal = [u[j]*v[k] - u[k]*v[j] for j, k in ((1, 2), (2, 0), (0, 1))]
        six += sum(x*y for x, y in zip(a, normal))
        area = math.hypot(*normal) / 2
        areas.append(area)
        if area == 0 or area < 1e-12 * diagonal2:
            degenerate.append(row)
        first = originals.setdefault(tuple(sorted(face)), row)
        if first != row:
            duplicates.append([first, row])
        if len(set(face)) == 3:
            for i in range(3):
                x, y = face[i-1], face[i-2]
                incidence[min(x, y), max(x, y)].append(x < y)
                links[face[i]].append((x, y))

    boundary = [edge for edge, ways in incidence.items() if len(ways) == 1]
    degrees = Counter(v for edge in boundary for v in edge)
    overfull = [edge for edge, ways in incidence.items() if len(ways) > 2]
    bad = {v for edge in overfull for v in edge}
    bad.update(v for v, edges in links.items() if components(edges) > 1)
    conflicts = sum(len(ways) == 2 and ways[0] == ways[1] for ways in incidence.values())

    def undefined(reason):
        return {"quality": "undefined", "reason": reason}

    loops = (undefined("branched_boundary") if any(d != 2 for d in degrees.values())
             else {"quality": "measured", "value": components(boundary)})
    volume = float(Fraction(six, 6) * Fraction(2)**(3 * shift))
    signed = {"quality": "measured", "value": volume}
    solid = {"quality": "unchecked"}
    for fault, reason in [(degenerate, "degenerate"), (duplicates, "duplicate"),
                          (bad, "non_manifold"), (boundary, "open"),
                          (conflicts, "inconsistent_winding")]:
        if fault:
            signed = solid = undefined(reason)
            break
    return dict(faces=len(faces), boundary_edges=len(boundary), boundary_loops=loops,
                non_manifold_edges=len(overfull), non_manifold_vertices=len(bad),
                non_manifold_vertex_ids=sorted(bad), inconsistent_winding_edges=conflicts,
                degenerate_faces=len(degenerate), degenerate_face_ids=degenerate,
                duplicate_faces=len(duplicates), duplicate_face_pairs=duplicates,
                area_m2=math.ldexp(math.fsum(areas), 2 * shift),
                signed_volume_m3=signed, volume_m3=solid,
                self_intersections={"quality": "unchecked"}, wall_min_m={"quality": "unchecked"})


def cases():
    rng = random.Random(19)
    for _ in range(512):
        n = rng.randrange(3, 19)
        points = [tuple(rng.randrange(-4, 5) for _ in range(3)) for _ in range(n)]
        faces = [rng.choices(range(n), k=3) if rng.random() < .3 else rng.sample(range(n), 3)
                 for _ in range(rng.randrange(1, 35))]
        yield points, faces, 0

    faces = [(0, 2, 1), (0, 1, 3), (1, 2, 3), (2, 0, 3)]
    for _ in range(128):
        points = [tuple(rng.randrange(-2000, 2001) for _ in range(3)) for _ in range(4)]
        rng.shuffle(faces)
        yield points, faces, 0

    # Near-coplanar integer family with determinant one. Permute storage,
    # winding, corner starts and face order independently, then scale exactly.
    for n in [500_000, 1_000_000] + [rng.randrange(1000, 5_000_000) for _ in range(126)]:
        points = [(0, 0, 0), (n+1, n+2, n+1), (n+1, 2*n+1, n+2),
                  (2*n+3, 3*n+4, 2*n+4)]
        order = rng.sample(range(4), 4)
        direction = rng.choice([-1, 1])
        shuffled = []
        for face in rng.sample(faces, 4):
            k = rng.randrange(3)
            shuffled.append([order.index(v) for v in (face[k:] + face[:k])[::direction]])
        yield [points[i] for i in order], shuffled, rng.randint(-149, 103)

    # Products and /6 may both need rounding even when the inputs do not.
    for _ in range(128):
        points = [tuple(rng.randrange(-2**23, 2**23) for _ in range(3)) for _ in range(4)]
        yield points, faces, rng.randint(-149, 103)

    # Mix the largest finite binary32 coordinate with a signed subnormal
    # height, exact coplanarity and a coincident vertex, all in units of 2^-149.
    span = (2**24 - 1) << 253
    for last in [(span, span, 1), (span, span, -1), (span, span, 0), (0, 0, 0)]:
        yield [(0, 0, 0), (span, 0, 0), (0, span, 0), last], faces, -149


def check(binary, directory, points, faces, shift):
    with (directory / "input.ply").open("wb") as out:
        out.write(f"""ply
format binary_little_endian 1.0
element vertex {len(points)}
property float x
property float y
property float z
element face {len(faces)}
property list uchar int vertex_indices
end_header
""".encode())
        for p in points:
            out.write(struct.pack("<3f", *(math.ldexp(x, shift) for x in p)))
        for face in faces:
            out.write(struct.pack("<B3i", 3, *face))
    query = b'{"tool":"eval","args":{"key":"load","p":[{"op":"load","args":["input.ply","mesh"]}]}}\n' \
            b'{"tool":"inspect","args":{"topic":"mesh.health","id":"m1"}}\n'
    load, result = map(json.loads, subprocess.check_output([binary], cwd=directory, input=query).splitlines())
    if not load["ok"] or not result["ok"]:
        raise AssertionError((load, result))
    for key, expected in reference(points, faces, shift).items():
        actual = result[key]
        # Rust can emit an f64 as a long decimal with no decimal point.
        # Decode the measurement as binary64 even if json.loads chose int.
        if key == "signed_volume_m3" and type(actual.get("value")) is int:
            actual["value"] = float(actual["value"])
        if key == "area_m2" and math.isclose(actual, expected, rel_tol=1e-14):
            continue
        if actual != expected:
            raise AssertionError((key, expected, actual, points, faces, shift))


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as tmp:
        for count, case in enumerate(cases(), 1):
            check(Path(sys.argv[1]).resolve(), Path(tmp), *case)
    print(f"seed=19: {count} passed (512 soups, 128 tetrahedra, 128 thin, 128 scaled, 4 extremes)")
