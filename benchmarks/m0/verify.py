# SPDX-License-Identifier: MIT
"""Independent read-back of A3 inputs and frozen labels. Never imports generate."""
import argparse
from collections import Counter, defaultdict
from itertools import islice
from hashlib import file_digest
import json
import math
from pathlib import Path
from struct import iter_unpack

HERE = Path(__file__).resolve().parent
MANIFEST = json.loads((HERE / "manifest.json").read_bytes())
CAMERAS = json.loads((HERE / "cameras.json").read_bytes())


def digest(path):
    with path.open("rb") as stream:
        return file_digest(stream, "sha256").hexdigest()


def checked(root, record):
    path = root / record["path"]
    assert path.stat().st_size == record["bytes"] and digest(path) == record["sha256"], path
    return path


def read_ply(path, record):
    """Read the exact little-endian fixture subset, including malformed lengths."""
    header, _, data = path.read_bytes().partition(b"end_header\n")
    lines = header.decode("ascii").splitlines()
    assert lines[:2] == ["ply", "format binary_little_endian 1.0"]
    assert lines[2] == f"element vertex {record['vertices']}"
    props = [line.split()[2] for line in lines if line.startswith("property float ")]
    assert props[:3] == ["x", "y", "z"]
    if record["kind"] == "MeshPLY":
        assert props[3:] == ["nx", "ny", "nz"]
        assert lines[9:] == ["property uchar red", "property uchar green", "property uchar blue",
                             f"element face {record['faces']}", "property list uchar int vertex_indices"]
        offset = record["vertices"] * 27
        if len(data) != offset + 13 * record["faces"]:
            return "length"
        return iter_unpack("<6f3B", data[:offset]), iter_unpack("<B3i", data[offset:])
    assert len(lines) == 3 + len(props)
    if len(data) != 4 * record["vertices"] * len(props):
        return "length"
    if len(props) == 3:
        return "ply_kind"
    assert props[3:6] == ["f_dc_0", "f_dc_1", "f_dc_2"]
    assert props[-8:] == "opacity scale_0 scale_1 scale_2 rot_0 rot_1 rot_2 rot_3".split()
    rest = props[6:-8]
    if len(rest) not in (0, 45):
        return "sh_layout"
    assert rest == [f"f_rest_{i}" for i in range(len(rest))]
    assert record["kind"] == ("SH3" if rest else "SH0")
    return iter_unpack(f"<{len(props)}f", data)


def reject(path, record):
    frame = MANIFEST["frames"][record["frame"]]
    if path.suffix == ".obj":
        lines = path.read_text().splitlines()
        count = sum(line.startswith("v ") for line in lines)
        assert count == record["vertices"] and lines[-1].startswith("f ")
        if any(not 1 <= int(i) <= count for i in lines[-1].split()[1:]):
            return "parse", "index"
        return None
    if not path.read_bytes().startswith(b"ply\n"):
        return "parse", "magic"
    payload = read_ply(path, record)
    if isinstance(payload, str):
        return ("parse" if payload == "length" else "classify"), payload
    if record["kind"] == "MeshPLY":
        vertices, faces = payload
        assert all(all(map(math.isfinite, v)) for v in vertices)
        for n, *ids in faces:
            assert n == 3
            if min(ids) < 0 or max(ids) >= record["vertices"]:
                return "parse", "index"
    else:
        for r in payload:
            if not math.isfinite(r[0]):
                return "import", "nonfinite_x"
            if not math.isfinite(r[-8]):
                return "import", "nonfinite_opacity"
            assert all(map(math.isfinite, r))
            if math.hypot(*r[-4:]) < 1e-6:
                return "import", "zero_norm"
    if frame["unit"] is None:
        return "absolute_edit", "units"
    if frame["source_to_canonical"] is None:
        return "world_crop", "transform"
    return None


def transform(columns, p):
    return tuple(sum(a*b for a, b in zip(row, (*p, 1))) for row in zip(*columns))[:3]


def members(bounds):
    return range(*bounds)


def with_bounds(rows, bounds, frame):
    # Small batches avoid holding all decoded SH3 tuples in memory.
    lo, hi = [math.inf]*3, [-math.inf]*3
    while batch := list(islice(rows, 2048)):
        for axis in range(3):
            values = [r[axis] for r in batch]
            lo[axis] = min(lo[axis], min(values))
            hi[axis] = max(hi[axis], max(values))
        yield from batch
    a, b = (transform(frame["source_to_canonical"], p) for p in (lo, hi))
    # The two frames in this corpus only permute, flip, scale and translate axes.
    for op, expected in zip((min, max), bounds):
        assert math.dist(tuple(map(op, a, b)), expected) < 1e-12


def eval_sh_basis(direction):
    """Evaluate all 16 orthonormal Condon-Shortley real SH basis functions (l=0..3, m=-l..l)."""
    n = math.hypot(*direction)
    x, y, z = (v / n for v in direction)
    xx, yy, zz = x * x, y * y, z * z
    pi = math.pi
    return [
        0.5 * math.sqrt(1.0 / pi),
        -0.5 * math.sqrt(3.0 / pi) * y,
        0.5 * math.sqrt(3.0 / pi) * z,
        -0.5 * math.sqrt(3.0 / pi) * x,
        0.5 * math.sqrt(15.0 / pi) * x * y,
        -0.5 * math.sqrt(15.0 / pi) * y * z,
        0.25 * math.sqrt(5.0 / pi) * (2.0 * zz - xx - yy),
        -0.5 * math.sqrt(15.0 / pi) * x * z,
        0.25 * math.sqrt(15.0 / pi) * (xx - yy),
        -0.25 * math.sqrt(35.0 / (2.0 * pi)) * y * (3.0 * xx - yy),
        0.5 * math.sqrt(105.0 / pi) * x * y * z,
        -0.25 * math.sqrt(21.0 / (2.0 * pi)) * y * (4.0 * zz - xx - yy),
        0.25 * math.sqrt(7.0 / pi) * z * (2.0 * zz - 3.0 * xx - 3.0 * yy),
        -0.25 * math.sqrt(21.0 / (2.0 * pi)) * x * (4.0 * zz - xx - yy),
        0.25 * math.sqrt(105.0 / pi) * z * (xx - yy),
        -0.25 * math.sqrt(35.0 / (2.0 * pi)) * x * (xx - 3.0 * yy),
    ]


def quat_to_matrix(wxyz):
    w, x, y, z = wxyz
    n = math.hypot(w, x, y, z)
    w, x, y, z = w / n, x / n, y / n, z / n
    return [
        [1 - 2 * (y * y + z * z), 2 * (x * y - w * z), 2 * (x * z + w * y)],
        [2 * (x * y + w * z), 1 - 2 * (x * x + z * z), 2 * (y * z - w * x)],
        [2 * (x * z - w * y), 2 * (y * z + w * x), 1 - 2 * (x * x + y * y)],
    ]


def wigner_d_bands(rot):
    """Exact real Wigner-D matrices D^(l)(rot) for l=1..3 in Condon-Shortley basis."""
    r1 = {
        (-1, -1): rot[1][1], (-1, 0): rot[1][2], (-1, 1): rot[1][0],
        (0, -1): rot[2][1], (0, 0): rot[2][2], (0, 1): rot[2][0],
        (1, -1): rot[0][1], (1, 0): rot[0][2], (1, 1): rot[0][0],
    }

    def next_band(l, prev):
        def p(i, a, b):
            if b == l:
                return r1[(i, 1)] * prev[(a, l - 1)] - r1[(i, -1)] * prev[(a, -(l - 1))]
            if b == -l:
                return r1[(i, 1)] * prev[(a, -(l - 1))] + r1[(i, -1)] * prev[(a, l - 1)]
            return r1[(i, 0)] * prev[(a, b)]

        cur = {}
        for m in range(-l, l + 1):
            delta = 1 if m == 0 else 0
            am = abs(m)
            for mp in range(-l, l + 1):
                denom = 2 * l * (2 * l - 1) if abs(mp) == l else (l + mp) * (l - mp)
                u = math.sqrt((l + m) * (l - m) / denom)
                v = 0.5 * math.sqrt((1 + delta) * (l + am - 1) * (l + am) / denom) * (1 - 2 * delta)
                w = -0.5 * math.sqrt((l - am - 1) * (l - am) / denom) * (1 - delta)
                val = 0.0
                if u:
                    val += u * p(0, m, mp)
                if v:
                    if m == 0:
                        vt = p(1, 1, mp) + p(-1, -1, mp)
                    elif m > 0:
                        vt = math.sqrt(2.0) * p(1, 0, mp) if m == 1 else p(1, m - 1, mp) - p(-1, -(m - 1), mp)
                    else:
                        vt = math.sqrt(2.0) * p(-1, 0, mp) if m == -1 else p(1, m + 1, mp) + p(-1, -(m + 1), mp)
                    val += v * vt
                if w:
                    wt = (p(1, m + 1, mp) + p(-1, -(m + 1), mp)) if m > 0 else (p(1, m - 1, mp) - p(-1, -(m - 1), mp))
                    val += w * wt
                cur[(m, mp)] = val
        return cur

    r2 = next_band(2, r1)
    r3 = next_band(3, r2)

    def to_cs(l, table):
        return [
            [(1.0 if (m + mp) % 2 == 0 else -1.0) * table[(m, mp)] for mp in range(-l, l + 1)]
            for m in range(-l, l + 1)
        ]

    return to_cs(1, r1), to_cs(2, r2), to_cs(3, r3)


def check_probe(probe, r, frame):
    if "direction" in probe:
        basis = eval_sh_basis(probe["direction"])
        for channel, expected in enumerate(probe["linear_rgb"]):
            dc = r[3 + channel]
            rest = r[6 + 15 * channel : 21 + 15 * channel]
            color = 0.5 + dc * basis[0] + sum(c * b for c, b in zip(rest, basis[1:]))
            assert math.isclose(color, expected, rel_tol=1e-12, abs_tol=1e-12)
        if "rotation_wxyz" in probe:
            rot = quat_to_matrix(probe["rotation_wxyz"])
            rot_dir = [sum(row[j] * probe["direction"][j] for j in range(3)) for row in rot]
            assert math.dist(rot_dir, probe["rotated_direction"]) < 1e-12
            d1, d2, d3 = wigner_d_bands(rot)
            rot_basis = eval_sh_basis(rot_dir)
            for channel, expected in enumerate(probe["linear_rgb"]):
                dc = r[3 + channel]
                rest = r[6 + 15 * channel : 21 + 15 * channel]
                rot_rest = (
                    [sum(d1[i][j] * rest[j] for j in range(3)) for i in range(3)]
                    + [sum(d2[i][j] * rest[3 + j] for j in range(5)) for i in range(5)]
                    + [sum(d3[i][j] * rest[8 + j] for j in range(7)) for i in range(7)]
                )
                rot_color = 0.5 + dc * rot_basis[0] + sum(c * b for c, b in zip(rot_rest, rot_basis[1:]))
                assert math.isclose(rot_color, expected, rel_tol=1e-12, abs_tol=1e-12)
    else:
        assert list(r[:3]) == probe["source_cm"]
        assert list(transform(frame["source_to_canonical"], r[:3])) == probe["world_m"]
        scales = [math.exp(t)/100 for t in r[-7:-4]]
        assert math.dist(scales, probe["world_sigma_m"]) < 1e-12
        assert math.isclose(1/(1+math.exp(-r[-8])), probe["alpha"])
        assert r[-4:] == (1, 0, 0, 0)
        w, x, y, z = probe["world_wxyz"]
        assert y == z == 0 and math.isclose(w*w + x*x, 1)
        assert probe["source_normal"] == [0, 0, 1]
        assert math.dist([0, -2*w*x, 1-2*x*x], probe["world_normal"]) < 1e-12


def check_gaussians(name, rows, labels, frame):
    scene = name[:3]
    probes = {p["id"]: p for p in MANIFEST["C1"].values() if p["case"] == name}
    if scene == "G01":
        noise, protected, leaf, tips, dim = (members(labels[k]) for k in
                                           ("noise", "protected", "leaf", "tips", "dim_canopy"))
        assert 0 < len(noise) <= 50000 and len(noise) + labels["retained"] == 1000000
        isolated = set()
    elif scene == "G02":
        low, high = labels["box_m"]
        assert low == [-1]*3 and high == [1]*3
        a, b, c = map(members, labels["keep_grid_ijk"])
        kept = 0
        assert labels["outside_intersects"] == [6, 7]
        assert frame["up"] == "+Z" and frame["unit"] == "cm"
    elif scene == "G03":
        groups = [(members(entry["ids"]), entry) for entry in labels["edited"]]
        glass, background = members(labels["glass"]), members(labels["background"])
        clamped = 0
    else:
        selected = members(labels["selected"])
        points = []
        radii = set()
    for i, r in enumerate(rows):
        assert all(map(math.isfinite, r)) and math.hypot(*r[-4:]) == 1
        if probes and i in probes:
            check_probe(probes.pop(i), r, frame)
        x, y, z = r[:3]
        opacity = r[-8]
        if scene == "G01":
            assert (z < 0) == (i in noise)
            assert (z >= 1) == (i in protected)
            assert (z == 1) == (i in leaf) and (z > 1) == (i in tips)
            assert (z == 0.875) == (i in dim)
            assert (opacity == -4) == (i in noise or i in tips or i in dim)
            if i in noise:
                cell = (8*x, 8*y, 8*z)
                assert all(v.is_integer() for v in cell) and cell not in isolated
                isolated.add(cell)
            if i in leaf:
                assert 0.05 < 1/(1+math.exp(-opacity)) < 0.5
        elif scene == "G02":
            # Integer centimetres avoid any tolerance on the six closed faces.
            inside = -200 <= x <= 0 and abs(y) <= 100 and abs(z) <= 100
            if i < 16:
                world = transform(frame["source_to_canonical"], (x, y, z))
                assert math.dist(world, (x/100+1, z/100, -y/100)) < 1e-14
                back = transform(frame["canonical_to_source"], world)
                assert math.dist(back, (x, y, z)) < 1e-12
                assert inside == (i in labels["keep_probes"])
                if not inside:
                    assert i in labels["outside_intersects"] and r[-4:] == (1, 0, 0, 0)
                    assert 0 < abs(world[0])-1 < 0.03*math.exp(r[-7])
            else:
                k, rem = divmod(i-16, 10000)
                j, col = divmod(rem, 100)
                assert inside == (col in a and j in b and k in c)
            kept += inside
        elif scene == "G03":
            assert (z > 0) == (i in glass) and (z < 0) == (i in background)
            if i in glass:
                expect, = [e for ids, e in groups if i in ids]
                red = (0.5 + r[3]/math.sqrt(4*math.pi))*1.1
                alpha = 0.8 / (1+math.exp(-opacity))
                clamped += not 0 <= red <= 1
                assert abs(expect["red"]-min(1, max(0, red))) < 1e-12
                assert abs(expect["alpha"]-alpha) < 1e-12
                assert any(r[6:-8])
            else:
                assert not any(i in ids for ids, _ in groups)
        else:
            assert (y > -1) == (i in selected)
            if i in selected:
                assert r[-7] == r[-6] == r[-5]
                sigma = 64*math.exp(r[-7])
                radii.add(sigma * math.sqrt(2*math.log(2/(1+math.exp(-opacity)))))
                points.append((x, y, z))
    assert not probes
    if scene == "G02":
        assert kept == labels["kept"]
    if scene == "G03":
        assert clamped == labels["clamped"] > 0
    if scene == "X02":
        radius, = radii
        assert math.sqrt(2) < radius < 2 and selected.start == 0
        return points


def cross(p, q):
    return (p[1]*q[2]-p[2]*q[1], p[2]*q[0]-p[0]*q[2], p[0]*q[1]-p[1]*q[0])


def normal(p, q, r):
    return cross(tuple(a-b for a, b in zip(q, p)), tuple(a-b for a, b in zip(r, p)))


def mesh_bounds(payload):
    vertices, faces = payload
    vertices = list(vertices)
    low, high = [tuple(map(op, zip(*(v[:3] for v in vertices)))) for op in (min, max)]
    areas = Counter()
    for n, a, b, c in faces:
        assert n == 3 and min(a, b, c) >= 0
        p, q, r = vertices[a], vertices[b], vertices[c]
        assert p[3:] == q[3:] == r[3:]
        direction = p[3:6]
        assert p[6:] == tuple(128+96*t for t in direction)
        axis = next(i for i, t in enumerate(direction) if t)
        edge = high if direction[axis] > 0 else low
        assert p[axis] == q[axis] == r[axis] == edge[axis]
        area = normal(p, q, r)[axis]*direction[axis]/2
        assert area > 0
        areas[direction] += area
    assert len(areas) == 6
    for direction, area in areas.items():
        expected = math.prod(b-a for a, b, t in zip(low, high, direction) if not t)
        assert math.isclose(area, expected)
    return low, high


def rectangle(points):
    u, v = zip(*points)
    result = [min(u), min(v), max(u)+1, max(v)+1]
    assert len(points) == (result[2]-result[0])*(result[3]-result[1])
    return result


def check_views(bounds, points, labels):
    low, high = bounds
    assert len(CAMERAS["views"]) == len(labels["views"]) == 4
    for index, view in enumerate(CAMERAS["views"]):
        v = labels["views"][view["id"]]
        assert view["viewport"] == [index%2*384, index//2*384, 384, 384]
        matrix = view["world_to_view"]
        assert transform(matrix, view["eye"]) == (0, 0, 0)
        assert transform(matrix, CAMERAS["target"]) == (0, 0, -8)
        axis = [x/8 for x in view["eye"]]
        right = cross(CAMERAS["up"], axis)
        assert list(zip(*matrix))[:3] == [(*right, 0), (0, 1, 0, 0), (*axis, -8)]
        marker = transform(matrix, points[labels["landmark_id"]])
        x, y, depth = transform(CAMERAS["view_to_clip"], marker)
        assert 0 < depth < 1 and math.dist([192*(1+x), 192*(1-y)], v["marker_px"]) < 1e-10
        # Axis-aligned faces. Independently project centres and rasterize all
        # integer offsets under the single-splat alpha threshold.
        k = next(i for i, t in enumerate(right) if t)
        d = next(i for i, t in enumerate(axis) if t)
        width = int(high[k]*64)
        assert low[k] == -high[k] and high[1] == -low[1] == 1
        mesh = [192-width, 128, 192+width, 256]
        assert mesh == v["mesh_mask"]
        centers = {(192 + right[k]*p[k]*64, 192-p[1]*64) for p in points}
        assert all(x%1 == y%1 == 0.5 for x, y in centers)
        pixels = {(int(x)+i, int(y)+j) for x, y in centers
                  for i in (-1, 0, 1) for j in (-1, 0, 1)}
        mask = rectangle(pixels)
        assert mask == v["selection_mask"]
        assert v["overlap"] == [max(mesh[0], mask[0]+1), max(mesh[1], mask[1]+1),
                                min(mesh[2], mask[2]-1), min(mesh[3], mask[3]-1)]
        front = max(axis[d]*p[d] for p in points)
        assert v["front"] == ("selection" if front > high[d] else "mesh")


def clip(poly, side):
    """Clip a triangle against x = ±1, carrying the interpolated corner UV."""
    result = []
    prev = poly[-1]
    for cur in poly:
        if (side*cur[0] > 1) != (side*prev[0] > 1):
            t = (side-prev[0])/(cur[0]-prev[0])
            result.append((side, *(a+t*(b-a) for a, b in zip(prev[1:], cur[1:]))))
        if side*cur[0] <= 1:
            result.append(cur)
        prev = cur
    return result


def check_tube(path, file, labels):
    positions, uv, normals = [], [], []
    area, faces, crossing = 0, 0, 0
    cuts = defaultdict(lambda: defaultdict(set))
    ring = labels["ring_yz"]
    assert labels["box_m"] == [[-1, -2, -2], [1, 2, 2]]
    groups = set()
    with path.open() as stream:
        for line in stream:
            tag, *values = line.split()
            if tag in ("v", "vt", "vn"):
                dest = {"v": positions, "vt": uv, "vn": normals}[tag]
                dest.append(tuple(map(float, values)))
            elif tag == "g":
                wall = int(values[0].removeprefix("wall_"))
                groups.add(wall)
                start, end = ring[wall], ring[(wall+1)%4]
            else:
                assert tag == "f" and len(values) == 3
                faces += 1
                poly = []
                for token in values:
                    i, j, k = map(int, token.split("/"))
                    assert min(i, j, k) > 0 and k == wall+1
                    poly.append(positions[i-1]+uv[j-1])
                before = normal(*poly)
                assert sum(a*b for a, b in zip(before, normals[wall])) > 0
                if any(abs(p[0]) > 1 for p in poly):
                    poly = clip(clip(poly, -1), 1)
                    crossing += 1
                    edge = [p for p in poly if abs(p[0]) == 1]
                    p, q = edge
                    assert p[0] == q[0]
                    # Join the two boundary segments from each split quad.
                    graph = cuts[p[0]]
                    a, b = [tuple(round(t, 10) for t in pt[1:3]) for pt in edge]
                    graph[a].add(b)
                    graph[b].add(a)
                for x, y, z, u, v in poly:
                    assert abs(x) <= 1 and abs(y) < 2 and abs(z) < 2
                    assert abs(u-(x+4)/8) < 1e-12 and 0 <= v <= 1
                    assert abs(y-start[0]*(1-v)-end[0]*v) < 1e-12
                    assert abs(z-start[1]*(1-v)-end[1]*v) < 1e-12
                for i in range(2, len(poly)):
                    area += math.hypot(*normal(poly[0], poly[i-1], poly[i]))/2
    assert [len(positions), len(uv), len(normals), faces] == [
        file[key] for key in ("vertices", "vt", "vn", "faces")]
    assert [list(map(op, zip(*positions))) for op in (min, max)] == file["world_aabb_m"]
    assert len(groups) == labels["walls"] and crossing == labels["crossing_faces"]
    assert math.isclose(area, labels["area_m2"], rel_tol=1e-10)
    assert sorted(cuts) == labels["open_rings_x"]
    for graph in cuts.values():
        assert all(len(adj) == 2 for adj in graph.values())
        todo, seen = [next(iter(graph))], set()
        while todo:
            point = todo.pop()
            if point not in seen:
                seen.add(point)
                todo.extend(graph[point])
        assert len(seen) == len(graph)


def check_source(record, name):
    assert record["version"] == "1.0.0" and record["license"] == "MIT"
    assert record["source"] == "original:generate.py"
    assert record["replay"] == f"python3 generate.py OUT --case {name}"


def main():
    if not __debug__:
        raise SystemExit("Assertions required. Disable Python optimization.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    cases = MANIFEST["cases"]
    parser.add_argument("--case", choices=[*cases, "negative"], action="append")
    args = parser.parse_args()
    root = args.directory
    assert digest(HERE / "cameras.json") == MANIFEST["cameras_sha256"]
    counts = {"G01": 1000000, "G02": 1000000, "G03": 500000, "M03": 200000, "X02": 300000}
    assert set(cases) == {f"{s}-{i}" for s in counts for i in range(1, 6)}
    boundary = MANIFEST["A4"]["G01"]["boundary"]
    assert boundary["accept"] == cases[boundary["case"]]["labels"]["noise"]
    assert len(members(boundary["accept"])) == 50000
    assert len(members(boundary["reject"])) == 50001
    paths, hashes = set(), set()
    for name in args.case or [*cases, "negative"]:
        if name == "negative":
            assert len(MANIFEST["negative"]) == 12
            for record in MANIFEST["negative"]:
                check_source(record, name)
                path = checked(root, record)
                checked(HERE, record)
                paths.add(record["path"])
                outcome = reject(path, record)
                assert record["expect"] == "reject"
                assert outcome == (record["stage"], record["reason"]), path
                print(path.name, *outcome)
            continue
        case = cases[name]
        check_source(case, name)
        scene, files, labels = name[:3], case["files"], case["labels"]
        assert len(files) == (2 if scene == "X02" else 1)
        for record in files:
            assert record["sha256"] not in hashes
            hashes.add(record["sha256"])
            paths.add(record["path"])
        file = files[0]
        path = checked(root, file)
        if scene == "M03":
            assert file["faces"] == counts[scene]
            check_tube(path, file, labels)
        else:
            assert file["vertices"] == counts[scene]
            assert file["kind"] == ("SH0" if scene == "G02" else "SH3")
            frame = MANIFEST["frames"][case["frame"]]
            rows = with_bounds(read_ply(path, file), file["world_aabb_m"], frame)
            points = check_gaussians(name, rows, labels, frame)
            if scene == "X02":
                mesh = files[1]
                assert mesh["faces"] == 100000
                bounds = mesh_bounds(read_ply(checked(root, mesh), mesh))
                assert list(map(list, bounds)) == mesh["world_aabb_m"]
                check_views(bounds, points, labels)
        print(name, "OK")
    if not args.case:
        assert len(paths) == 42
        assert paths == {str(p.relative_to(root)) for p in root.rglob("*") if p.is_file()}
    print(f"{len(paths)} inputs verified")


if __name__ == "__main__":
    main()
