# SPDX-License-Identifier: MIT
"""Produce A3 inputs only. No labels, manifest, engine or network required."""
import argparse
from itertools import product
from pathlib import Path
from struct import pack


def ply(count, fields, faces=None):
    header = f"ply\nformat binary_little_endian 1.0\nelement vertex {count}\n"
    header += "".join(f"property float {name}\n" for name in fields)
    if faces is not None:
        header += "".join(f"property uchar {c}\n" for c in ("red", "green", "blue"))
        header += f"element face {faces}\nproperty list uchar int vertex_indices\n"
    return (header + "end_header\n").encode("ascii")


XYZ = ["x", "y", "z"]
NORMAL = ["nx", "ny", "nz"]


def gaussian_fields(rest):
    return (XYZ + [f"f_dc_{i}" for i in range(3)] +
            [f"f_rest_{i}" for i in range(rest)] + ["opacity"] +
            [f"scale_{i}" for i in range(3)] + [f"rot_{i}" for i in range(4)])


def attributes(s, red, opacity, *, sh3=True, sphere=False):
    rest = [(i - 23 + s) / 1024 for i in range(45)] if sh3 else []
    scale = [-3.75] * 3 if sphere else [-4, -5, -6]
    if not sh3:  # centimetres
        scale = [1, 0, -1]
    q = [1, 0, 0, 0] if not sh3 else [0.5, -0.5, 0.5, 0.5]
    values = [red, s / 8, -0.25, *rest, opacity, *scale, *q]
    return pack(f"<{len(values)}f", *values)


def grid(n, width, height, origin, stride, tail):
    x, y, z = origin
    for i in range(n):
        row, col = divmod(i, width)
        yield pack("<3f", x + col * stride, y + row % height * stride,
                   z + row // height * stride) + tail


def foliage(s):
    # Dense canopy including dim points, a thin leaf and detached protected tips.
    dim = attributes(s, -0.25, -4)
    yield from grid(980000 - 10000*s, 100, 100, (0, 0, 0), 1/128, attributes(s, 0, 2))
    yield from grid(10000, 100, 100, (0, 0, 0.875), 1/128, dim)
    yield from grid(9900, 990, 10, (0, s/8, 1), 1/1024, attributes(s, -0.5, -2))
    yield from grid(100, 10, 10, (0, 0, 1.25), 1/8, dim)
    yield from grid(s * 10000, 50, 50, (-4, -4, -2-s), 1/8, dim)


def room(s):
    # In source cm. The probes span faces, corners and outside-centred splats.
    tail = attributes(s, 0, 1, sh3=False)
    probes = [(-200, 0, 0), (0, 0, 0), (-100, -100, 0), (-100, 100, 0),
              (-100, 0, -100), (-100, 0, 100), (1, 0, 0), (-201, 0, 0)]
    probes.extend(product((-200, 0), (-100, 100), (-100, 100)))
    for p in probes:
        yield pack("<3f", *p) + tail
    yield from grid(1000000-len(probes), 100, 100, (-250+7*s, -150, -150), 3, tail)


def glass(s):
    for i, (red, opacity) in enumerate([(-1, -2), (0.5, 0), (1.75, 6)]):
        yield from grid(10000*s, 100, 100, (i, 0, 1), 1/128, attributes(s, red, opacity))
    yield from grid(500000-30000*s, 100, 100, (0, 0, -1), 1/64, attributes(s, 1.75, 1))


def tube(out, s):
    # Four UV islands around a shared rectangular perimeter. +X cross
    # the perimeter tangent points outwards. Both extreme bands cross a cut.
    a, b = s/8 + 0.5, 1.0
    corners = [(-a, -b), (-a, b), (a, b), (a, -b)]
    normals = [(0, -1, 0), (0, 0, 1), (0, 1, 0), (0, 0, -1)]
    xs = [-4] + [(i-49)/98 for i in range(99)] + [4]
    for x in xs:
        for side, (y, z) in enumerate(corners):
            ny, nz = corners[(side+1) % 4]
            for k in range(250):
                out.write(f"v {x} {y+(ny-y)*k/250} {z+(nz-z)*k/250}\n")
    for x in xs:
        for k in range(251):
            out.write(f"vt {(x+4)/8} {k/250}\n")
    for x, y, z in normals:
        out.write(f"vn {x} {y} {z}\n")
    for side in range(4):
        out.write(f"g wall_{side}\n")
        for i in range(100):
            def corner(row, k):
                pos = row*1000 + (side*250 + k) % 1000 + 1
                return f"{pos}/{row*251+k+1}/{side+1}"
            for k in range(250):
                p, q = corner(i, k), corner(i+1, k)
                r, t = corner(i+1, k+1), corner(i, k+1)
                out.write(f"f {p} {q} {r}\nf {p} {r} {t}\n")


def panels(out, s):
    # Independent vertices on either side of each hard edge.
    half = (48+s*4, 64, 32+s*2)  # world lengths in 1/64 m
    steps = (100, 100, 75)
    faces = []
    base = 0
    for axis in range(3):
        u, v = (axis+1) % 3, (axis+2) % 3
        w, h = steps[u], steps[v]
        for sign in (-1, 1):
            normal = [sign if i == axis else 0 for i in range(3)]
            rgb = [128 + 96*n for n in normal]
            for j in range(h+1):
                for i in range(w+1):
                    p = normal.copy()
                    p[u], p[v] = 2*i/w-1, 2*j/h-1
                    xyz = [x*a/64 for x, a in zip(p, half)]
                    out.write(pack("<6f3B", *xyz, *normal, *rgb))
                    if i < w and j < h:
                        a = base + j*(w+1) + i
                        b, c, d = a+1, a+w+2, a+w+1
                        faces.extend([(a,b,c), (a,c,d)] if sign > 0 else [(a,c,b), (a,d,c)])
            base += (w+1)*(h+1)
    for face in faces:
        out.write(pack("<B3i", 3, *face))


def selection(s):
    # Two-pixel lattice with half-pixel centres for analytic projected masks.
    yield from grid(100000, 50, 50, ((-80.5+8*s)/64, -48.5/64, 16.5/64),
                    2/64, attributes(s, 1, 2, sphere=True))
    yield from grid(200000, 200, 20, (-2, -2, -1), 1/64, attributes(s, -1, 0))


def negatives():
    mesh = ply(3, XYZ + NORMAL, 1)
    verts = b"".join(pack("<6f3B", x, y, 0, 0, 0, 1, 12, 34, 56)
                     for x, y in [(0, 0), (1, 0), (0, 1)])
    tri = mesh + verts + pack("<B3i", 3, 0, 1, 2)
    yield "truncated_mesh.ply", tri[:-1]
    yield "bad_index.ply", mesh + verts + pack("<B3i", 3, 0, 1, 3)
    yield "unknown_units.ply", tri
    yield "illegal.ply", b"not a ply\n"
    yield "ambiguous.ply", ply(1, XYZ) + bytes(12)
    yield "invalid.obj", b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 4\n"
    gs = ply(1, gaussian_fields(0))
    sample = pack("<3f", 1, 2, 3) + attributes(1, 0, 1, sh3=False)
    yield "missing_transform.ply", gs + sample
    yield "truncated_gs.ply", gs + sample[:-4]
    yield "zero_quaternion.ply", gs + sample[:-16] + bytes(16)
    yield "nan.ply", gs + pack("<I", 0x7fc00000) + sample[4:]
    yield "infinite.ply", gs + sample[:24] + pack("<I", 0x7f800000) + sample[28:]
    yield "partial_sh.ply", ply(1, gaussian_fields(1)) + sample[:24] + bytes(4) + sample[24:]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    scenes = {"G01": (foliage, 1000000), "G02": (room, 1000000),
              "G03": (glass, 500000), "X02": (selection, 300000)}
    cases = [f"{scene}-{s}" for scene in [*scenes, "M03"] for s in range(1, 6)]
    cases.append("negative")
    parser.add_argument("--case", choices=cases, action="append")
    args = parser.parse_args()
    root = args.directory
    root.mkdir(parents=True, exist_ok=True)
    for name in args.case or cases:
        if name == "negative":
            (root / name).mkdir(exist_ok=True)
            for file, data in negatives():
                with (root / name / file).open("xb") as out:
                    out.write(data)
            continue
        scene, variant = name.split("-")
        s = int(variant)
        if scene == "M03":
            with (root / f"{name}.obj").open("x", encoding="ascii", newline="\n") as out:
                tube(out, s)
            continue
        if scene == "X02":
            with (root / f"{name}-mesh.ply").open("xb") as out:
                out.write(ply(51106, XYZ + NORMAL, 100000))
                panels(out, s)
        rows, n = scenes[scene]
        with (root / f"{name}.ply").open("xb") as out:
            out.write(ply(n, gaussian_fields(0 if scene == "G02" else 45)))
            out.writelines(rows(s))


if __name__ == "__main__":
    main()
