#!/usr/bin/env python3
"""Offline Beta gates on a Metal Mac. Use an empty external --out directory."""
import argparse
import csv
import gzip
import hashlib
import importlib.util
import json
import math
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from collections import Counter
from concurrent.futures import ProcessPoolExecutor
from functools import lru_cache

sys.dont_write_bytecode = True
BASE = 'ef84827082ba14d52a7fd4b87a7d3eb2b559100c'
PY = [sys.executable, '-B']
CARGO = ['--locked', '--offline']
COLORS = [(128, 32, 8), (8, 32, 128)]


# Fixed synthetic fixtures and frozen M0. These SHA-256 commitments supplement
# semantic checks, covering otherwise invisible byte changes (including unused
# attributes) and all deterministic receipt fields. See the report for scope.
PANEL_STAMP = 'b5010d5cf30eb0ee1e785e6e10b21779c19573540b3af6c69455ea7a1355e5d7'
RECEIPTS = {
    'M02-glb': '889b9692ea83c3665470d0c67a6b17ac9bbe6336d32ba249f7d8c4aa3bf4a89c',
    'M02-obj': '015c3642c0859e5e5dbabb1c3951d7fa67dfcbd186f72c21b5518b0a08a697b8',
    'M03-1-obj': '5d9dea14c8e61d7dc88fe41f2c8cc7f8588dc5a4e7d03dcef7434adad5206efe',
    'M03-2-obj': '10ccc02949f56c505209f80948817a5114c0872630ec07a310df03ae62741f25',
    'M03-3-obj': '716fd909ea8937636cfb66201c7e351588e1ba0806071aab5be3a23b2f694973',
    'M03-4-obj': 'afd4058e1e32f30832bd8b04b6a48b23f501e27e8d1a07a0b1ad72bb69d56e2c',
    'M03-5-obj': 'a2a4eacf05236c998eb42fd8f041efad003b1f26c4299583950964294cded994',
    'bad-magic': '66ae895b598b59744cbf70d2ef6e2a2db45d5c231c9f5068416ce31f905fbb4b',
    'bad-short': '66ae895b598b59744cbf70d2ef6e2a2db45d5c231c9f5068416ce31f905fbb4b',
    'conflict': '3759c57ae2c2bc5ccf647c756d54e97bef36d9350f665625204083ad29311b30',
    'deviation_max': '441e675122c8b07c7e17dc5636cf9a5572c9e66d27b2bf125be541a53baf2b75',
    'hausdorff_max': 'e7066911462d7a6cf2816d3b3cace4120e036e79ead5e3ab268f5921612afe0c',
    'missing': '65529ab6d5e1b7628449fc8e39d47155d506b21f721bbe0aa7e16875879c07f2',
    'wall_min_m': 'e7066911462d7a6cf2816d3b3cace4120e036e79ead5e3ab268f5921612afe0c',
}
TOPOLOGY = {
    'M02': '26feae376790e48526263c8cb9b06084b715da5fbb67d45325c34a2556f60011',
    'M03-1': '976c01bdc03365037dc19ba9fbfbaa8411d8afdaeee7efd3c7c107915bfdddc4',
    'M03-2': '126862373e36c5829987036867654834000b3219a413e756cdd3f16192c04579',
    'M03-3': 'db3b1c61b6419f51a063df360f72b4e8087f7bfaee402eb4e3efa340e6811724',
    'M03-4': 'a80be14dad697a06a0a109bdcfbb9c5029cf70a9405b3330399142dce3b9d619',
    'M03-5': '44fff91e5485c69dab359e70d161f025c65cad22c4b95781a6355da61c4c5599',
}
FRESH_OBJ = {
    'M01': '85412c242c67eca4000d77bc1a2b73d058e9b766001b175b718109cb5d4fe6b4',
    'M02': '88d9b19701abd6348a29e2f3a88baabbf872dfedc552c25499878682f9256b96',
}
DELIVERIES = {
    'M01': '12fb96ccc61eb670c2d80f243b9edf42ef95f3d5fff89ddf02276400e095770f',
    'M02': '755146c7e3c459b0a08957051abb4c1a290d83cb77e31ae25ab4dff9813b062e',
    'M03-1': '2b97c69e2aef91e56795fc693092dcd31e7fd0d367bda93de7053accf7d7ce7a',
    'M03-2': '1fcc46a4dd8a454687f86733ec8ec71a999410ee633bd445ad15fac2e8dcfc79',
    'M03-3': '7339b99c6094e229882bef0e4e7b4c234d96222613604018eb532e7ad3a312bb',
    'M03-4': '5dd1432fcdf41b3667d795b33b8ccbb59680e374321ed5838c8733a4b4aa340b',
    'M03-5': 'b2c4d265667fabd329cb846d1384fba6abfebf419c21bb5b1f19c3b7e24286e4',
    'g04': '5b696312f9decb0418b8f2d3457241b87344168e9cafb7ea3e0e4644a1a97e57',
}
GPU_RECEIPT = '7ac0fdc0eb58860426733c32104007b7d57395c1410c8f132c1e9fe029246487'
MAPPING = '99f34f7e0ec0551c0d9afe4b5dc230353a4898e043689b6fec7f0343c9807763'
JUDGE = '2c900a0ce0c79db3eb31bc86871bf08e5493460fad6535785a0b534db5091ef2'
# M0 digest groups by family to localize failures.
M0_PROOFS = {
    'G01': 'aabc6ba82ea30c4c03906c022c2c04a3ba5574d6c618c93b8ad2b1bf54c95311',
    'G02': 'd3af419dc94a5000cefb2121ba91a2150d40dd79c5932ef0d22394866e77fbf9',
    'G03': '02f36ce1735b3355474e26c1b8156bf48b6dd07561c44c261e8d954bba0d6b27',
    'M03': '4e76ffc42bb3e888366e59519d5450c8e216a36c4cf157d4925c4b0af16b9ea6',
    'X02': 'c8027c985e0d85ae4de3629f35f54b4043a79c9918c7bb5252413f66bec9f393',
}
PLY_SHA = 'd6956862b07f35f59cac0af2a30b2d21162b37d58b8212f619ff14528966e3d3'


def require(ok, detail):
    if not ok:
        raise ValueError(detail)


def module(path):
    spec = importlib.util.spec_from_file_location(path.stem, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def digest(data):
    return hashlib.sha256(data).hexdigest()


def stamp(data):
    return digest(json.dumps(data, sort_keys=True, allow_nan=False, separators=(',', ':')).encode())


def file_sha(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def file_set(root, files):
    return stamp({str(p.relative_to(root)): file_sha(p) for p in files if p.is_file()})


def exact_json(line):
    def unique(pairs):
        values = dict(pairs)
        require(len(values) == len(pairs), 'duplicate receipt field')
        return values
    return json.loads(line, object_pairs_hook=unique)


def check_export(row, args):
    require(row.get('key') == args['key'], 'output key')
    require(type(row['scene_rev']) is int and row['scene_rev'] == args['scene_rev'], 'output scene_rev')
    M0.check_output(row)
    expected = dict(ok=True, scene='unchanged', changed=0, at=args['at'], file='published',
                    staged_readback='passed', readback='passed', path=args['q']['path'],
                    verify=args['q']['verify'], key=args['key'], scene_rev=args['scene_rev'])
    require(stamp(row) == stamp(expected), 'output receipt')


def dump(path, data):
    path.write_text(json.dumps(data, indent=2, allow_nan=False) + '\n')


def unpack_glb(blob):
    magic, version, size, n, kind = struct.unpack_from('<4sIII4s', blob)
    require((magic, version, size, kind) == (b'glTF', 2, len(blob), b'JSON') and n % 4 == 0,
            'GLB header')
    doc = json.loads(blob[20:20+n])
    length, kind = struct.unpack_from('<I4s', blob, 20+n)
    require(kind == b'BIN\0' and length == len(blob)-28-n and length % 4 == 0
            and 0 <= length-doc['buffers'][0]['byteLength'] < 4, 'GLB chunk')
    return doc, blob[28+n:]


def pack_glb(doc, binary):
    doc['buffers'] = [dict(byteLength=len(binary))]
    header = json.dumps(doc, separators=(',', ':')).encode()
    header += b' ' * (-len(header) % 4)
    binary += bytes(-len(binary) % 4)
    return (struct.pack('<4sIII4s', b'glTF', 2, 28+len(header)+len(binary), len(header), b'JSON')
            + header + struct.pack('<I4s', len(binary), b'BIN\0') + binary)


def add_view(doc, binary, raw):
    binary.extend(bytes(-len(binary) % 4))
    doc['bufferViews'].append(dict(buffer=0, byteOffset=len(binary), byteLength=len(raw)))
    binary.extend(raw)
    return len(doc['bufferViews']) - 1


def floats(doc, binary, values, kind, **extras):
    cols = int(kind[-1])
    raw = b''.join(struct.pack('<' + 'f'*cols, *v) for v in values)
    doc['accessors'].append(dict(bufferView=add_view(doc, binary, raw), componentType=5126,
                                 count=len(raw)//(4*cols), type=kind, **extras))
    return len(doc['accessors'])-1


def m01(pictures):
    # Three stacked sheets. Each has one designed rim and one missing quad.
    doc = dict(asset=dict(version='2.0'), accessors=[], bufferViews=[], images=[],
               textures=[dict(source=i) for i in range(2)], meshes=[dict(primitives=[])],
               materials=[dict(pbrMetallicRoughness=dict(baseColorTexture=dict(index=i)))
                          for i in range(2)], nodes=[dict(mesh=0)], scene=0, scenes=[dict(nodes=[0])])
    binary = bytearray()
    for image in pictures:
        doc['images'].append(dict(bufferView=add_view(doc, binary, image), mimeType='image/png'))
    xyz, uv, normals, runs = [], [], [], []
    for layer in range(3):
        start = len(xyz)
        sign = -1 if layer == 1 else 1
        for y in range(201):
            for x in range(251):
                xyz.append((x/256, y/256, -layer/8))
                uv.append((x/250, y/200))
                normals.append((0, 0, sign))
        indices = []
        for y in range(200):
            for x in range(250):
                if (x, y) == (100, 100):
                    continue
                a = start + y*251+x
                for tri in [(a, a+1, a+252), (a, a+252, a+251)]:
                    if sign < 0:
                        tri = tri[0], tri[2], tri[1]
                    indices.extend(tri)
        if layer == 0:
            # A single detached corner, exact duplicate and zero-area triangle.
            for table in (xyz, uv, normals):
                table.append(table[252])
            indices[2] = len(xyz)-1
            indices.extend(indices[12:15] + [4, 5, 6])
        runs.append((layer % 2, indices))
    # Inward closed component exercises the outward decision too.
    a = len(xyz)
    xyz.extend([(2, 0, 0), (3, 0, 0), (2, 1, 0), (2, 0, 1)])
    uv.extend([(0, 0), (1, 0), (0, 1), (1, 1)])
    normals.extend([(-1/math.sqrt(3),)*3, (1, 0, 0), (0, 1, 0), (0, 0, 1)])
    runs[-1][1].extend(a+i for i in [0, 1, 2, 0, 3, 1, 0, 2, 3, 1, 3, 2])
    attrs = dict(POSITION=floats(doc, binary, xyz, 'VEC3', min=[0, 0, -.25], max=[3, 1, 1]),
                 NORMAL=floats(doc, binary, normals, 'VEC3'),
                 TEXCOORD_0=floats(doc, binary, uv, 'VEC2'))
    for mat, indices in runs:
        raw = struct.pack(f'<{len(indices)}I', *indices)
        doc['accessors'].append(dict(bufferView=add_view(doc, binary, raw), componentType=5125,
                                     count=len(indices), type='SCALAR'))
        doc['meshes'][0]['primitives'].append(dict(attributes=attrs, material=mat,
                                                  indices=len(doc['accessors'])-1))
    return pack_glb(doc, binary)


def m02(generator):
    # Q3 grid plus a nonconstant normal field, shared across all four charts.
    doc, raw = unpack_glb(generator.generate())
    binary = bytearray(raw)

    def normals():
        for y in range(501):
            for x in range(1001):
                vec = ((500-x)/4096, (250-y)/4096, 1)
                yield tuple(t/math.hypot(*vec) for t in vec)
    idx = floats(doc, binary, normals(), 'VEC3')
    for p in doc['meshes'][0]['primitives']:
        p['attributes']['NORMAL'] = idx
    return pack_glb(doc, binary)


def view(doc, data, index):
    v = doc['bufferViews'][index]
    start = v.get('byteOffset', 0)
    require(v['buffer'] == 0 and 0 <= start <= len(data)-v['byteLength'], 'buffer range')
    return memoryview(data)[start:start+v['byteLength']]


def accessor(doc, data, index, kind):
    a = doc['accessors'][index]
    raw = view(doc, data, a['bufferView'])
    fmt = {'SCALAR': 'I', 'VEC2': 'ff', 'VEC3': 'fff'}[kind]
    require(a['type'] == kind and a['componentType'] == (5125 if kind == 'SCALAR' else 5126)
            and not a.get('byteOffset', 0) and len(raw) == a['count']*len(fmt)*4, 'accessor')
    return raw.cast(fmt[0])


def make_bundle(path, blob, pictures):
    # Preserve POSITION sharing and per-chart UV indices. OBJ export needs a pinned source MTL.
    doc, data = unpack_glb(blob)
    path.mkdir()
    mtl = ''
    for i, png in enumerate(pictures):
        (path/f'{i}.png').write_bytes(png)
        mtl += f'newmtl m{i}\nKd 1 1 1\nmap_Kd {i}.png\n'
    (path/'in.mtl').write_text(mtl)
    prims = doc['meshes'][0]['primitives']
    attributes = prims[0]['attributes']
    with (path/'in.obj').open('w') as f:
        f.write('mtllib in.mtl\n')
        for label, attr in [('v', 'POSITION'), ('vn', 'NORMAL')]:
            for x, y, z in struct.iter_unpack('<fff', accessor(doc, data, attributes[attr], 'VEC3')):
                f.write(f'{label} {x} {y} {z}\n')
        offsets = {}
        count = 0
        for p in prims:
            idx = p['attributes']['TEXCOORD_0']
            if idx not in offsets:
                offsets[idx] = count
                for u, v in struct.iter_unpack('<ff', accessor(doc, data, idx, 'VEC2')):
                    f.write(f'vt {u} {v}\n')
                    count += 1
        for p in prims:
            offset = offsets[p['attributes']['TEXCOORD_0']]
            f.write(f"usemtl m{p['material']}\n")
            for tri in struct.iter_unpack('<III', accessor(doc, data, p['indices'], 'SCALAR')):
                # M01's detached position is still on the same UV/normal island.
                def ref(k):
                    attr = 252 if path.parent.name == 'M01' and k == 251*201 else k
                    return f'{k+1}/{attr+1+offset}/{attr+1}'
                f.write('f ' + ' '.join(map(ref, tri)) + '\n')


def pixels(image, mat):
    require(image.startswith(b'\x89PNG\r\n\x1a\n'), 'PNG signature')
    cursor = 8
    for expected in (b'IHDR', b'IDAT', b'IEND'):
        n, kind = struct.unpack_from('>I4s', image, cursor)
        cursor += 8
        block = image[cursor:cursor+n]
        crc, = struct.unpack_from('>I', image, cursor+n)
        require(kind == expected and zlib.crc32(kind+block) == crc, 'PNG CRC')
        if kind == b'IHDR':
            require(struct.unpack('>2I5B', block) == (4096, 2048, 8, 2, 0, 0, 0), 'PNG layout')
        elif kind == b'IDAT':
            raw = zlib.decompress(block)
        else:
            require(not n and cursor+4 == len(image), 'PNG trailer')
        cursor += n+4
    row = (bytes(COLORS[mat])*64 + b'\xff'*192)*32
    require(raw == (b''.join([b'\0'+row[192:]+row[:192]]*64+[b'\0'+row]*64))*16, 'PNG pixels')
    return raw


def glb_faces(blob, pictures):
    doc, binary = unpack_glb(blob)
    require(doc['scenes'][doc['scene']]['nodes'] == [0] and len(doc['nodes']) == 1
            and doc['nodes'][0]['mesh'] == 0 and doc['nodes'][0].get('matrix') ==
            [int(i % 5 == 0) for i in range(16)], 'GLB scene')
    require(len(doc['materials']) == len(doc['images']) == len(doc['textures']) == 2, 'GLB library')
    for mat, spec in enumerate(doc['materials']):
        tex = spec['pbrMetallicRoughness']['baseColorTexture']
        img = doc['images'][doc['textures'][tex['index']]['source']]
        require(tex.get('texCoord', 0) == 0 and img['mimeType'] == 'image/png'
                and view(doc, binary, img['bufferView']) == pictures[mat], 'GLB texture')
    for p in doc['meshes'][0]['primitives']:
        attrs = p['attributes']
        pos = accessor(doc, binary, attrs['POSITION'], 'VEC3')
        uv = accessor(doc, binary, attrs['TEXCOORD_0'], 'VEC2')
        normal = accessor(doc, binary, attrs['NORMAL'], 'VEC3')
        require(len(pos) == len(normal) == len(uv)*3//2 and p.get('mode', 4) == 4, 'GLB attributes')
        for tri in struct.iter_unpack('<III', accessor(doc, binary, p['indices'], 'SCALAR')):
            require(len(set(tri)) == 3 and max(tri) < len(pos)//3, 'GLB face index')
            yield [(pos[3*i], pos[3*i+1], pos[3*i+2], uv[2*i], uv[2*i+1],
                    normal[3*i], normal[3*i+1], normal[3*i+2], p['material']) for i in tri]


def obj_faces(path, pictures):
    from array import array
    tables = {label: array('f') for label in ('v', 'vt', 'vn')}
    with (path/'model.obj').open() as f:
        require(f.readline().split() == ['mtllib', 'materials.mtl'], 'OBJ library')
        lib = {}
        for line in (path/'materials.mtl').read_text().splitlines():
            op, *args = line.split()
            if op == 'newmtl':
                name, = args
            elif op == 'map_Kd':
                image, = args
                require(name not in lib and image in ('textures/0.png', 'textures/1.png'), 'MTL map')
                lib[name] = pictures.index((path/image).read_bytes())
            else:
                require(op == 'Kd' and list(map(float, args)) == [1, 1, 1], 'MTL multiplier')
        require(lib == {'m0': 0, 'm1': 1}, 'OBJ texture')
        for line in f:
            op, *args = line.split()
            if op in tables:
                require(len(args) == (2 if op == 'vt' else 3), 'OBJ attribute')
                tables[op].extend(map(float, args))
            elif op == 'usemtl':
                mat = lib[args[0]]
            else:
                require(op == 'f' and len(args) == 3, 'OBJ face')
                face = []
                positions = set()
                for ref in args:
                    i, j, k = map(int, ref.split('/'))
                    require(0 < i <= len(tables['v'])//3 and 0 < j <= len(tables['vt'])//2
                            and 0 < k <= len(tables['vn'])//3 and i not in positions, 'OBJ index')
                    positions.add(i)
                    face.append((*tables['v'][3*i-3:3*i], *tables['vt'][2*j-2:2*j],
                                 *tables['vn'][3*k-3:3*k], mat))
                yield face


def aligned(a, b):
    require(a[:3] == b[:3] and a[-1] == b[-1], 'position/material')
    require(a[3:5] == b[3:5], 'island UV')
    require(math.dist(a[5:8], b[5:8]) <= 2e-7, 'normal')


def regular_panel_face(row):
    # Physical rows 99998 and 99999 were removed, then six caps appended.
    if row < 299994:
        layer, local = divmod(row, 99998)
        first = ((0, 100000, 199998)[layer]+local)*3
        return tuple(source_vertex(layer, first+i) for i in range(3))
    if row < 299998:
        a, b, c, d = (2, 0, 0), (3, 0, 0), (2, 1, 0), (2, 0, 1)
        return ((a, c, b), (a, b, d), (a, d, c), (b, c, d))[row-299994]
    layer, half = divmod(row-299998, 2)
    return patch_vertices(layer)[half]


class Surface:
    """Oriented triangles on geometric vertices, welding only exact chart copies."""

    def __init__(self):
        self.vertices = {}
        self.integer = []
        self.triangles = set()
        self.edges = {}
        self.hash = hashlib.sha256()

    def add(self, xyz, panel=False):
        row = len(self.triangles)
        if panel:
            require(xyz == regular_panel_face(row), 'M01 face geometry')
        ids = []
        for point in xyz:
            i = self.vertices.setdefault(point, len(self.vertices))
            if i == len(self.integer):
                # Every finite binary32 coordinate is an integer multiple of 2^-149.
                self.integer.append(tuple(int(v * (1 << 149)) for v in point))
            ids.append(i)
        a, b, c = ids
        require(a != b and b != c and c != a, 'coincident face vertices')
        (x, y, z), (u, v, w), (r, s, t) = (self.integer[i] for i in ids)
        u, v, w, r, s, t = u-x, v-y, w-z, r-x, s-y, t-z
        normal = (v*t-w*s, w*r-u*t, u*s-v*r)
        require(any(normal), 'zero area')
        face = tuple(sorted(ids))
        require(face not in self.triangles, 'duplicate face')
        self.triangles.add(face)
        # Every interior edge must occur exactly twice in opposite directions.
        for i, j, k in ((a, b, c), (b, c, a), (c, a, b)):
            require((i, j) not in self.edges, 'nonmanifold or winding')
            self.edges[i, j] = k
        self.hash.update(struct.pack('<9f', *xyz[0], *xyz[1], *xyz[2]))
        return normal

    def finish(self, faces, rings, panel=False):
        require(len(self.triangles) == faces, 'surface face count')
        boundary = {}
        starts = {}
        degree = Counter()
        for i, j in self.edges:
            degree[i] += 1
            starts[i] = j
            if (j, i) not in self.edges:
                require(i not in boundary, 'branched boundary')
                boundary[i] = j
        require(set(boundary) == set(boundary.values()), 'open boundary chain')
        # A vertex link must be one path (rim) or one cycle (interior).
        for i, count in degree.items():
            j = start = boundary.get(i, starts[i])
            for step in range(count):
                j = self.edges.get((i, j))
                require(j is not None and (j != start or step == count-1), 'disconnected fan')
            require(((i, j) not in self.edges) if i in boundary else j == start, 'vertex link')
        loops = []
        while boundary:
            i = next(iter(boundary))
            size = 0
            while i in boundary:
                i = boundary.pop(i)
                size += 1
            loops.append(size)
        require(sorted(loops) == rings, 'boundary cycles')
        if panel:
            # The ordered face oracle fixes each rim and the four outward tetrahedron faces.
            require(len(self.vertices) == 151357, 'M01 vertex count')
            tetra = [i for p, i in self.vertices.items() if p[0] >= 2]
            require(len(tetra) == 4 and all(degree[i] == 3 for i in tetra)
                    and all((i, j) in self.edges for i in tetra for j in tetra if i != j),
                    'closed tetrahedron')
        return dict(vertices=len(self.vertices), faces=faces, boundary_edges=sum(loops),
                    rings=sorted(loops), geometry_sha=self.hash.hexdigest())


def validate_mesh(path, pictures, rgb, oracle=None):
    glb = glb_faces((path/'out.glb').read_bytes(), pictures)
    obj = obj_faces(path/'pkg', pictures)
    expected = struct.iter_unpack('<8fI', oracle.read_bytes()) if oracle else None
    counts, hits = Counter(), Counter()
    surface = Surface()
    total = 0
    max_normal = 0.
    for face, other in zip(glb, obj, strict=True):
        total += 1
        # aligned() below compares every OBJ position to this GLB triangle
        # in the same order, so the common graph proves both serializations.
        surface.add(tuple(point[:3] for point in face), panel=not oracle)
        a, b, c = face
        counts[a[-1]] += 1
        if oracle:
            for i in (0, 3):
                require((b[i]-a[i])*(c[i+1]-a[i+1]) > (b[i+1]-a[i+1])*(c[i]-a[i]), 'flip')
        for item, twin in zip(face, other, strict=True):
            x, y, z, u, v, nx, ny, nz, mat = item
            aligned(item, twin)
            if oracle:
                ref = next(expected)
                aligned(item, ref)
                max_normal = max(max_normal, math.dist(item[5:8], ref[5:8]))
            elif x < 2:
                layer = -8*z
                require(layer in (0, 1, 2) and mat == layer % 2 and x*256 == round(x*256)
                        and y*256 == round(y*256) and abs(u-x*256/250) < 4e-8
                        and abs(v-y*256/200) < 4e-8 and (nx, ny, nz) == (0, 0, 1-2*mat),
                        'M01 panel or cap')
            else:
                ref = {(2, 0, 0): (0, 0, *([-1/math.sqrt(3)]*3)),
                       (3, 0, 0): (1, 0, 1, 0, 0), (2, 1, 0): (0, 1, 0, 1, 0),
                       (2, 0, 1): (1, 1, 0, 0, 1)}[x, y, z]
                require(mat == 0 and math.dist(item[3:8], ref) < 1e-7, 'outward component')
            max_normal = max(max_normal, math.dist(item[5:8], twin[5:8]))
            require(0 <= u <= 1 and 0 <= v <= 1, 'UV range')
            i, j = min(int(u*4096), 4095), min(int(v*2048), 2047)
            offset = j*(4096*3+1)+1+i*3
            color = (i//64+j//64) % 2
            require(rgb[mat][offset:offset+3] == (bytes(COLORS[mat]) if color else b'\xff'*3),
                    'texel')
            hits[2*mat+color] += 1
    require(total == (250000 if oracle else 300004) and len(hits) == 4, 'face count')
    require(expected is None or next(expected, None) is None, 'short output')
    topology = surface.finish(total, [3000] if oracle else [900]*3, panel=not oracle)
    return dict(topology=topology, faces=total, materials=counts, corners=3*total, texels=hits,
                max_normal_delta=max_normal, glb=digest((path/'out.glb').read_bytes()),
                obj=digest((path/'pkg/model.obj').read_bytes()))


def gaussian_data(path, count):
    header, data = path.read_bytes().split(b'end_header\n', 1)
    lines = header.decode('ascii').splitlines()
    fields = ['x', 'y', 'z']
    for name, n in [('f_dc', 3), ('f_rest', 45), ('opacity', 1), ('scale', 3), ('rot', 4)]:
        fields.extend(name if n == 1 else f'{name}_{k}' for k in range(n))
    require([s for s in lines if not s.startswith('comment ')] ==
            ['ply', 'format binary_little_endian 1.0', f'element vertex {count}'] +
            ['property float '+s for s in fields] and len(data) == count*236, 'SH3 layout')
    return data


def spz(path):
    packed = (path/'pruned.spz').read_bytes()
    inflater = zlib.decompressobj(31)
    payload = inflater.decompress(packed) + inflater.flush()
    require(inflater.eof and not inflater.unused_data, 'gzip member')
    header = struct.unpack_from('<4sII4B', payload)
    magic, version, n, degree, frac, flags, pad = header
    require(header == (b'NGSP', 2, 800000, 3, 12, 0, 0) and len(payload) == 16+64*n, 'SPZ header')
    raw = memoryview(payload)[16:]
    original = gaussian_data(path/'source.ply', 1000000)
    decoded = gaussian_data(path/'decoded.ply', n)
    retained = (path/'retained.u32le').read_bytes()
    require(len(retained) == 4*n, 'mask size')
    limits = dict(position=.5/2**frac+1e-6, dc=1/76.5, band1=4.5/128, band23=8.5/128,
                  alpha=1/510, scale=1/32, xyz=1/255, degrees=13.5, readback=1e-6)
    peak = dict.fromkeys(limits, 0.)
    prev = -1
    fields = struct.Struct('<59f')
    indices = [6+15*c+k for k in range(15) for c in range(3)]
    for i, (row,) in enumerate(struct.iter_unpack('<I', retained)):
        require(prev < row < 1000000, 'retained order')
        prev = row
        a = fields.unpack_from(original, row*236)
        b = fields.unpack_from(decoded, i*236)
        require(all(map(math.isfinite, a+b)), 'nonfinite PLY')
        xyz = [int.from_bytes(raw[j:j+3], 'little', signed=True)/2**frac
               for j in range(i*9, i*9+9, 3)]
        alpha = raw[9*n+i]/255
        dc = [(raw[10*n+3*i+j]/255-.5)/.15 for j in range(3)]
        scale = [raw[13*n+3*i+j]/16-10 for j in range(3)]
        rot = [raw[16*n+3*i+j]/127.5-1 for j in range(3)]
        w = math.sqrt(max(0., 1-sum(x*x for x in rot)))
        norm = math.hypot(w, *rot)
        q = [x/norm for x in [w, *rot]]
        require(0 < alpha < 1 and a[55:] == (1, 0, 0, 0), 'fixture quaternion/alpha')
        peak['alpha'] = max(peak['alpha'], abs(alpha-1/(1+math.exp(-a[51]))))
        peak['degrees'] = max(peak['degrees'], math.degrees(2*math.acos(q[0])))
        peak['xyz'] = max(peak['xyz'], *map(abs, rot))
        for key, k, vals in [('position', 0, xyz), ('dc', 3, dc), ('scale', 52, scale)]:
            peak[key] = max(peak[key], *(abs(a[k+j]-v) for j, v in enumerate(vals)))
        calc = xyz + dc + [0.]*45 + [math.log(alpha/(1-alpha))] + scale + q
        for j, k in enumerate(indices):
            code = raw[19*n+45*i+j]
            step = 8 if j < 9 else 16
            require(code % step == 0, 'SH bucket')
            calc[k] = (code-128)/128
            key = 'band1' if j < 9 else 'band23'
            peak[key] = max(peak[key], abs(a[k]-calc[k]))
        peak['readback'] = max(peak['readback'], *(abs(x-y) for x, y in zip(b, calc, strict=True)))
    require(all(peak[k] <= v for k, v in limits.items()), peak)
    return dict(magic=magic.decode(), version=version, rows=n, degree=degree, fraction=frac,
                flags=flags, padding=pad, maxima=peak, limits=limits, bytes=len(packed),
                inflated=len(payload), retained_sha=digest(retained), sha=digest(packed))


def execute(label, command, cwd=None, requests=None, **env):
    print(label, flush=True)
    log = OUT/(label+'.log')
    print(json.dumps([label, str(cwd or ROOT), list(map(str, command)), env]),
          file=COMMANDS, flush=True)
    with tempfile.TemporaryFile() as capture, tempfile.TemporaryFile() as source:
        if requests:
            for request in requests:
                source.write((json.dumps(request)+'\n').encode())
            source.seek(0)
        done = threading.Event()
        peak = 0

        def monitor():
            nonlocal peak
            while not done.is_set():
                peak = max(peak, M0.process_tree_rss_kib(child.pid))
                done.wait(.05)

        start = time.monotonic_ns()
        with subprocess.Popen(command, cwd=cwd or ROOT, env=dict(os.environ, **env),
                              stdin=source, stdout=capture, stderr=subprocess.STDOUT) as child:
            probe = threading.Thread(target=monitor)
            probe.start()
            try:
                _, status, usage = os.wait4(child.pid, 0)
                child.returncode = os.waitstatus_to_exitcode(status)
                elapsed_ns = time.monotonic_ns()-start
            finally:
                done.set()
                probe.join()
        capture.seek(0)
        raw = capture.read()
        CAPTURES[log] = digest(raw)
        log.write_bytes(raw)
    METRICS[label] = dict(pid=child.pid, elapsed_ns=elapsed_ns, elapsed_ms=elapsed_ns/1e6,
                          tree_kib=peak, wait4_bytes=usage.ru_maxrss)
    process_ns(METRICS[label])
    require(child.returncode == 0, (label, child.returncode, log.read_text()[-1000:]))
    return log.read_text()


def eval_plan(key, *ops):
    return dict(tool='eval', args=dict(key=key, p=[dict(op=op, args=args) for op, *args in ops]))


def inspect(topic=None):
    args = dict(topic=topic, id='m1') if topic and topic.startswith('mesh.') else {}
    if topic:
        args.update(topic=topic)
    return dict(tool='inspect', args=args)


def load(obj, fresh=False):
    if obj:
        return eval_plan('load', ('load', 'pkg/model.obj' if fresh else 'src/in.obj',
                                  'mesh', 'obj-bundle-v1'))
    return eval_plan('load', ('load', 'out.glb' if fresh else 'in.glb', 'mesh'))


def export(obj, rev, fresh=False):
    dest = ('copy' if obj else 'copy.glb') if fresh else ('pkg' if obj else 'out.glb')
    return dict(tool='output', args=dict(key='out', kind='export', at=dict(m1=rev), scene_rev=rev-1,
                                         q=dict(path=dest, verify='obj-bundle-v1' if obj else 'mesh-v1')))


def cli(label, path, calls, rejects=None):
    requests = [dict(session='beta', **r) for r in calls]
    dump(OUT/(label+'.requests.json'), requests)
    lines = execute(label, [BIN/'energon'], path, requests).splitlines()
    rows = [exact_json(line) for line in lines]
    require(len(rows) == len(calls), 'missing or extra receipt')
    for i, (row, call) in enumerate(zip(rows, calls)):
        if rejects and i in rejects:
            code, scene, step = rejects[i]
            require(row['ok'] is False and row['code'] == code and row['changed'] == 0
                    and row['step'] == row['first_error_step'] == step and row['scene'] == scene
                    and row['recovery'] and 'tx' not in row, row)
            continue
        require(row['ok'] is True and 'code' not in row, row)
        args = call['args']
        if call['tool'] == 'output':
            check_export(row, args)
        elif call['tool'] == 'eval':
            if args['key'] == 'load':
                require(stamp(row) == stamp(dict(ok=True, scene='unchanged', changed=0)), 'load receipt')
            else:
                rev = 1 if args['key'] == 'cut' else args['p'][0]['args'][1]
                require(row['scene'] == 'committed' and row['changed'] > 0
                        and row['rev'] == rev and row['tx'] == f't{rev}'
                        and row['revisions'] == {'m1': rev+1}, row)
        elif args.get('topic') != 'mesh.remesh':
            require(row['topic'] == args.get('topic', 'core'), row)
    if label in RECEIPTS:
        require(stamp(rows) == RECEIPTS[label], label+' complete receipts')
    return rows


def patch_vertices(layer):
    # The missing quad is at (100, 100). The middle plate has reverse winding.
    a, b, c, d = [(x/256, y/256, -layer/8) for x, y in
                  [(100, 101), (100, 100), (101, 100), (101, 101)]]
    if layer == 1:
        a, c = c, a
    return [(a, b, c), (a, c, d)]


def source_vertex(layer, source):
    # Invert m01's physical face layout before tombstones are compacted.
    require(type(source) is int, 'M01 corner index')
    face, corner = divmod(source, 3)
    local = face - (0, 100000, 199998)[layer]
    require(0 <= local < 99998, 'M01 corner layer')
    cell, half = divmod(local, 2)
    y, x = divmod(cell + (cell >= 25100), 250)
    if layer == 1:
        corner = (-corner) % 3
    dx, dy = (((0, 0), (1, 0), (1, 1)), ((0, 0), (1, 1), (0, 1)))[half][corner]
    return ((x+dx)/256, (y+dy)/256, -layer/8)


def check_steps(tx, expected):
    steps = tx['repairs']
    require(type(tx['changed']) is int and len(steps) == len(expected)
            and all(type(step['changed']) is int for step in steps)
            and sum(step['changed'] for step in steps) == tx['changed'], 'M01 changed sum')
    for i, (step, spec) in enumerate(zip(steps, expected, strict=True)):
        # Compare JSON types too. In Python, False and 0.0 both equal 0.
        fields = {k: v for k, v in step.items() if k != 'boundaries'}
        require(json.dumps(fields, sort_keys=True) == json.dumps(spec, sort_keys=True)
                and ('boundaries' in step) == (i == len(steps)-1), 'M01 repair step')


def panel_checks(rows):
    _, initial, first, fill, health, wall, distance, output = rows
    for row, rev in [(initial, 0), (health, 2), (wall, 2), (distance, 2), (output, 2)]:
        require(type(row['scene_rev']) is int and row['scene_rev'] == rev, 'M01 scene_rev')
    require(output.get('key') == 'out', 'output key')
    require(initial['src'] == 'm1@1' and initial['faces'] == 300000
            and initial['duplicate_faces'] == initial['degenerate_faces'] == 1, initial)
    check_steps(first, [
        dict(step=2, changed=3, duplicates=1, degenerate=1, welds=1, rejected_welds=0, split_vertices=0),
        dict(step=3, changed=4, unrepaired=dict(non_orientable=0, insufficient_evidence=299994)),
        dict(step=4, changed=0)])
    check_steps(fill, [dict(step=3, changed=6)])
    before = first['repairs'][-1]['boundaries']
    after = fill['repairs'][0]['boundaries']
    require(len({v['id'] for v in before}) == len(before) == len(after) == 6, fill)
    for i, (a, b) in enumerate(zip(before, after)):
        require(a['status'] == 'preserved' and all(a[k] == b[k] for k in ('id', 'bounds_bits', 'edges')),
                (a, b))
        if i < 3:
            require(a['edges'] == 900 and a == b, b)
        else:
            layer = i-3
            start = 300000 + 2*layer
            require(a['edges'] == 4 and b['status'] == 'closed' and b['faces'] == [start, start+2], b)
            corners = [tuple(source_vertex(layer, v) for v in tri) for tri in b['corner_sources']]
            require(corners == patch_vertices(layer), 'M01 corner geometry')
    M0.check_health(health, 'm1@3', 300004, 2700, 3, 3*250*200/256**2+1.5+math.sqrt(3)/2)
    require(health['self_intersections'] == dict(quality='measured', value=0)
            and health['self_intersection_pairs'] == [] and health['volume_m3']['reason'] == 'open', health)
    for r, topic, method in [(wall, 'wall', 'centroid_inward_first_exit_v1'),
                             (distance, 'distance', 'centroid_to_surface_v1')]:
        require(r['topic'] == 'mesh.'+topic and r['method'] == method and r['version'] == 1
                and r['unit'] == 'm' and r['frame'] == 'world RH +Y'
                and r['coverage'] == 'live faces, zero-based physical rows'
                and r['quality'] == 'sampled' and r['bounds'] is None and r['src'] == 'm1@3',
                'M01 sampling identity')
    w = wall['value']
    require(w['live'] == health['faces'] == 300004, 'M01 wall live')
    require(w['live'] == sum(w[k] for k in ('degenerate', 'open', 'unoriented', 'rays'))
            and w['rays'] == sum(w[k] for k in ('hits', 'misses', 'ambiguous'))
            and w['open'] == 300000 and w['hits'] == w['rays'] == 4
            and w['degenerate'] == w['unoriented'] == w['misses'] == w['ambiguous'] == 0,
            'M01 wall buckets')
    require(w['minimum']['distance_m'] == 1/3 and w['minimum']['source_face'] == 299998
            and w['minimum']['target_face'] == 299999 and w['direction'] == [1, 0, 0],
            'M01 wall minimum')
    d = distance['value']
    require(d['target'] == distance['src'] == 'm1@3' and d['reference'] == initial['src'] == 'm1@1',
            'M01 distance identity')
    for key, n in [('a_to_b', 299999), ('b_to_a', 300004), ('symmetric', 600003)]:
        v = d[key]
        s = v['statistics']
        require(v['samples'] == n and v['uncovered'] == 0 and v['degenerate'] == int(key != 'b_to_a')
                and v['live'] == n+v['degenerate']+v['uncovered'], 'M01 distance samples')
        require(s['direction'] == ('a_to_b' if key == 'a_to_b' else 'b_to_a')
                and s['witness']['distance_m'] == s['max_m'] and s['p95_m'] == 0
                and 0 <= s['rms_m'] <= s['max_m']
                and abs(s['max_m']-(0 if key == 'a_to_b' else 1/768)) < 1e-12, 'M01 distance stats')
    for k in ('live', 'degenerate', 'samples', 'uncovered'):
        require(d['symmetric'][k] == d['a_to_b'][k]+d['b_to_a'][k], 'M01 distance pool')
    pooled(*[(d[k]['statistics']['max_m'], d[k]['statistics']['p95_m'])
             for k in ('a_to_b', 'b_to_a', 'symmetric')])
    require(stamp(rows[:-1]) == PANEL_STAMP, 'M01 complete diagnostic receipts')
    return dict(boundaries=after, distance=d, wall=w, repair=first['repairs'][:2],
                steps=[[{k: v for k, v in step.items() if k != 'boundaries'} for step in tx['repairs']]
                       for tx in (first, fill)], changed=[first['changed'], fill['changed']])


def repair_plan(source, output):
    return [source, inspect('mesh.health'),
            eval_plan('repair', ('on', 'm1', 1), ('mesh.repair',), ('mesh.orient',),
                      ('mesh.fill_holes', 'list')),
            eval_plan('fill', ('on', 'm1', 2), ('select', 'vertex', 'x<0.5m'), ('mesh.fill_holes',)),
            inspect('mesh.health'), inspect('mesh.wall'), inspect('mesh.distance'), output]


def check_ply(raw, points):
    header, payload = raw.split(b'end_header\n', 1)
    n = len(points)
    require(header == (f'ply\nformat binary_little_endian 1.0\nelement vertex {n}\n'
                       'property float x\nproperty float y\nproperty float z\nelement face 300004\n'
                       'property list uchar int vertex_indices\n').encode()
            and len(payload) == n*12+300004*13
            and set(struct.iter_unpack('<fff', payload[:n*12])) == points, 'PLY position drift')
    faces = struct.iter_unpack('<Biii', memoryview(payload)[n*12:])
    xyz = list(struct.iter_unpack('<fff', payload[:n*12]))
    surface = Surface()
    for arity, a, b, c in faces:
        require(arity == 3 and 0 <= a < n and 0 <= b < n and 0 <= c < n, 'PLY face index')
        require(a != b and b != c and c != a, 'PLY repeated vertex')
        surface.add((xyz[a], xyz[b], xyz[c]), panel=True)
    topology = surface.finish(300004, [900]*3, panel=True)
    require(digest(raw) == PLY_SHA, 'PLY bytes')
    return dict(vertices=n, max_drift=0, payload_sha=digest(payload), topology=topology)


def ply_repair(blob):
    doc, data = unpack_glb(blob)
    primitives = doc['meshes'][0]['primitives']
    pos = accessor(doc, data, primitives[0]['attributes']['POSITION'], 'VEC3')
    triangles = (tri for p in primitives for tri in
                 struct.iter_unpack('<III', accessor(doc, data, p['indices'], 'SCALAR')))
    M0.write_mesh(WORK/'in.ply', len(pos)//3, 300000, struct.iter_unpack('<fff', pos), triangles)
    output = export(False, 3)
    output['args']['q']['path'] = 'out.ply'
    rows = cli('M01-ply', WORK, repair_plan(eval_plan('load', ('load', 'in.ply', 'mesh')), output))
    proof = panel_checks(rows)
    proof.update(check_ply((WORK/'out.ply').read_bytes(), set(struct.iter_unpack('<fff', pos))))
    fresh = cli('M01-ply-fresh', WORK, [eval_plan('load', ('load', 'out.ply', 'mesh')),
                                         inspect('mesh.health')])
    expected = dict(rows[4], src='m1@1', scene_rev=0, deviation_max=dict(
        method='vertex_bidirectional_v1', version=1, unit='m', quality='bounded',
        bounds=[0, 0], witness='axis_extrema_barycentric_l1_v1'))
    require(fresh[1] == expected, 'PLY fresh health')
    proof['fresh_health'] = fresh[1]
    return proof


def mesh_run(name, blob, pictures, rgb, oracle=None):
    path = WORK/name
    path.mkdir()
    (path/'in.glb').write_bytes(blob)
    make_bundle(path/'src', blob, pictures)
    result = dict(source_sha=digest(blob))
    on = ('on', 'm1', 1)
    for obj in (False, True):
        label = name+('-obj' if obj else '-glb')
        if oracle:
            rows = cli(label, path, [load(obj), eval_plan('simplify', on, ('mesh.simplify', 250000)),
                                     export(obj, 2)])
            q, = rows[1]['simplifications']
            locks = q['locked_edges']
            require(q['step'] == 2 and q['input_faces']-2*q['changed'] == q['reachable_faces']
                    and sum(q['blocked'].values()) == 0 and locks['total'] == 4500, 'QEM accounting')
            require(q['input_faces'] == 1000000 and q['reachable_faces'] == q['target'] == 250000
                    and rows[1]['changed'] == q['changed'] == 375000 and q['conflict'] is False
                    and locks['uv'] == [1500] and locks['material'] == 500, q)
            result[label] = q
        else:
            rows = cli(label, path, repair_plan(load(obj), export(obj, 3)))
            result[label] = panel_checks(rows)
        cli(label+'-fresh', path, [load(obj, True), export(obj, 1, True)])
    require(result[name+'-obj'] == result[name+'-glb'], 'format divergence')
    require((path/'copy.glb').read_bytes() == (path/'out.glb').read_bytes(), 'fresh GLB')
    result.update(validate_mesh(path, pictures, rgb, oracle))
    for a, b in zip(obj_faces(path/'pkg', pictures), obj_faces(path/'copy', pictures), strict=True):
        for x, y in zip(a, b, strict=True):
            aligned(x, y)
    result['fresh_obj'] = digest((path/'copy/model.obj').read_bytes())
    require(result['fresh_obj'] == FRESH_OBJ[name], name+' fresh OBJ bytes')
    for item in ('materials.mtl', 'textures/0.png', 'textures/1.png'):
        require((path/'pkg'/item).read_bytes() == (path/'copy'/item).read_bytes(), 'fresh OBJ companion')
    if oracle:
        result['controls'] = mesh_controls(path)
    else:
        result['ply'] = ply_repair(blob)
        require(result['ply']['topology'] == result['topology'], 'M01 cross-format surface')
        for key in ('boundaries', 'steps', 'changed', 'distance', 'wall'):
            require(result['ply'][key] == result['M01-glb'][key], 'PLY repair '+key)
    return result


def mesh_controls(path):
    blob = (path/'out.glb').read_bytes()
    bad = {}
    for name, data in [('short', blob[:-1]), ('magic', b'FAIL'+blob[4:])]:
        (path/'bad.glb').write_bytes(data)
        bad[name], = cli('bad-'+name, path, [eval_plan('load', ('load', 'bad.glb', 'mesh'))],
                         {0: ('bad_args', 'aborted', 1)})
        require('GLB' in bad[name]['detail'], bad[name])
    (path/'copy/textures/0.png').unlink()
    bad['missing'], = cli('missing', path, [eval_plan('load', ('load', 'copy/model.obj', 'mesh',
                                                               'obj-bundle-v1'))], {0: ('io_failed', 'aborted', 1)})
    (path/'copy.glb').unlink()
    rows = cli('conflict', path, [load(False, True), inspect(), inspect('history'),
               eval_plan('fail', ('on', 'm1', 1), ('mesh.simplify', 1)), inspect(), inspect('history'),
               export(False, 1, True)],
               {3: ('target_conflict', 'aborted', 2)})
    q, = rows[3]['simplifications']
    require(rows[1:3] == rows[4:6] and q['conflict'] is True and q['reachable_faces'] > 1, rows[3])
    bad['conflict'] = rows[3]
    require((path/'copy.glb').read_bytes() == blob, 'conflict changed attributes')
    return bad


def island_control(path, pictures):
    original = (path/'out.glb').read_bytes()
    doc, data = unpack_glb(original)
    binary = bytearray(data)
    p = doc['meshes'][0]['primitives'][0]
    pos = accessor(doc, binary, p['attributes']['POSITION'], 'VEC3')
    uv = accessor(doc, binary, p['attributes']['TEXCOORD_0'], 'VEC2')
    ids = accessor(doc, binary, p['indices'], 'SCALAR')
    a = ids[0]
    b = next(i for i in ids if pos[3*i]*512 > 250 and abs(uv[2*i]-uv[2*a]) > .1)
    require(pos[3*a]*512 < 250, 'expected first chart')
    for j in [0, 1]:
        uv[2*a+j], uv[2*b+j] = uv[2*b+j], uv[2*a+j]
    changed = pack_glb(doc, binary)
    try:
        aligned(next(glb_faces(original, pictures))[0], next(glb_faces(changed, pictures))[0])
    except ValueError as error:
        require(str(error) == 'island UV', error)
        return dict(vertices=[a, b], sha=digest(changed), rejected=str(error))
    raise ValueError('cross-chart swap accepted')


def strict_controls():
    fan = ("v 0 0 0\nv 4 0 0\nv 4 4 0\nv 0 4 0\nv 2 2 0\n"
           "f 1 2 5\nf 2 3 5\nf 3 4 5\nf 4 1 5\n")
    box = ("v 0 0 0\nv 6 0 0\nv 6 6 0\nv 0 6 0\nv 0 0 1\nv 6 0 1\nv 6 6 1\nv 0 6 1\n"
           "f 1 3 2\nf 1 4 3\nf 5 6 7\nf 5 7 8\nf 1 2 6\nf 1 6 5\nf 2 3 7\nf 2 7 6\n"
           "f 3 4 8\nf 3 8 7\nf 4 1 5\nf 4 5 8\n")
    result = {}
    for metric, op, limit in [('deviation_max', '<=', 0), ('hausdorff_max', '<=', '20m'),
                              ('wall_min_m', '>=', '1mm')]:
        local = metric == 'deviation_max'
        (WORK/'plate.obj').write_text(fan if local else box)
        edits = [('select', 'vertex', 'y==2m'), ('move_x', 'selection', 1)] if local else [('move_x', 1)]
        test = eval_plan('strict', ('on', 'm1', 1), *edits, ('assert', metric, op, limit))
        test['args']['output'] = dict(key='out', kind='export', q=dict(path='blocked.obj', verify='mesh-v1'))
        before = [inspect(), inspect('history'), inspect('mesh.health')]
        rows = cli(metric, WORK, [eval_plan('load', ('load', 'plate.obj', 'mesh')), *before, test, *before],
                   {4: ('indeterminate', 'rolled_back', len(edits)+2)})
        require(rows[1:4] == rows[5:] and not (WORK/'blocked.obj').exists(), metric)
        result[metric] = rows[4]
    return result


def number(text, field):
    return float(re.search(r'\b'+field+r'([0-9.eE+-]+)', text)[1])


def tube_file(file, faces, final):
    # OBJ output compacts the physical ids. Compare the dereferenced binary32
    # corner attributes and face group, preserving orientation and multiplicity.
    tables = {k: [] for k in ('v', 'vt', 'vn')}
    exterior, groups = Counter(), set()
    graph = Surface()
    count = 0
    with file.open() as stream:
        for line in stream:
            op, *args = line.split()
            if op in tables:
                fmt = '<2f' if op == 'vt' else '<3f'
                tables[op].append(struct.unpack(fmt, struct.pack(fmt, *map(float, args))))
            elif op == 'g':
                group, = args
                groups.add(group)
            else:
                require(op == 'f' and len(args) == 3, 'M03 triangle')
                corners = []
                for ref in args:
                    ids = list(map(int, ref.split('/')))
                    require(len(ids) == 3 and min(ids) > 0, 'M03 index')
                    corners.append(tuple(t[i-1] for t, i in zip(tables.values(), ids)))
                xyz, uv, normals = zip(*corners)
                if any(abs(p[0]) > .5 for p in xyz):
                    exterior[group, b''.join(struct.pack('<3f2f3f', *p, *u, *n)
                                             for p, u, n in corners)] += 1
                if final:
                    normal = graph.add(xyz)
                    a, b, c = uv
                    require((b[0]-a[0])*(c[1]-a[1]) > (b[1]-a[1])*(c[0]-a[0])
                            and all(sum(x*y for x, y in zip(n, normal)) > 0 for n in normals),
                            'M03 face orientation')
                count += 1
    require(count == faces and groups == {f'wall_{k}' for k in range(4)}
            and len(exterior) == exterior.total() == 6000, 'M03 exterior')
    return exterior, graph.finish(faces, [2000, 2000]) if final else None


def remesh_delivery(name, asset, result, log):
    path = WORK/name
    path.mkdir()
    shutil.copyfile(asset, path/'in.obj')
    with asset.open() as stream:
        selected = [i for i, line in enumerate(x for x in stream if x.startswith('v '))
                    if abs(float(line.split()[1])) <= .5]

    def output(key, rev):
        call = export(False, rev)
        call['args']['key'] = key
        call['args']['q']['path'] = key+'.obj'
        return call

    calls = [eval_plan('cut', ('load', 'in.obj', 'mesh'), ('mesh.clip_box', [-1, -2, -2], [1, 2, 2])),
             output('cutfile', 2),
             eval_plan('local', ('on', 'm1', 2), ('select', 'vertex', selected),
                       ('mesh.remesh', result['D']*.005)),
             dict(tool='inspect', args=dict(topic='mesh.remesh', id='local')),
             inspect('mesh.health'), output('remesh', 3)]
    cut, _, edit, report, health, _ = cli(name+'-obj', path, calls)
    check_cut(cut)
    r, = report['remeshes']
    require(r['status'] == 'round_limit' and r['step'] == 3 and r['rounds'] == 12
            and r['editable'] == result['total'] and r['in_range'] == result['good']
            and edit['changed'] == sum(r[k] for k in ('splits', 'collapses', 'flips', 'moves')),
            'M03 edit counts')
    for key, value in r.items():
        if key not in ('step', 'status'):
            require(re.search(r'\b'+key+r': (\d+)\b', log)[1] == str(value), 'M03 report '+key)
    faces = r['selected_faces']+6000
    require(faces == result['BA']['samples'] == 202000+2*(r['splits']-r['collapses'])
            and health['scene_rev'] == 2 and health['self_intersections'] == dict(quality='measured', value=0),
            'M03 face counts')
    M0.check_health(health, 'm1@3', faces, 4000, 2, 12+int(name[-1]))
    before, _ = tube_file(path/'cutfile.obj', 202000, False)
    after, surface = tube_file(path/'remesh.obj', faces, True)
    require(before == after, 'M03 exterior attributes')
    result.update(topology=surface, exterior=len(after), remesh=r,
                  obj=digest((path/'remesh.obj').read_bytes()))


def check_cut(edit):
    require(edit['clips'] == [dict(step=2, clipped_faces=4000, removed_faces=0, new_vertices=4000,
                                  removed_vertices=2000, faces=202000, vertices=103000)]
            and edit['changed'] == 10000, 'M03 clip counts')


def process_ns(row):
    # ps can miss a short child, or include descendants absent from wait4.
    ns = row['elapsed_ns']
    require(all(type(row[k]) is int and row[k] > 0 for k in ('pid', 'elapsed_ns', 'wait4_bytes'))
            and type(row['tree_kib']) is int and row['tree_kib'] >= 0
            and row['elapsed_ms'] == ns/1e6, 'process measurements')
    return ns


def mesh_times(name, log, outer_ns):
    fields = re.findall(r'^(simplify|clip|clip_remesh)_ns=([^\n]*)$', log, re.M)
    expected = ['simplify'] if name == 'M02' else ['clip', 'clip_remesh']
    require([key for key, _ in fields] == expected and all(
        re.fullmatch(r'[1-9][0-9]{0,19}', v) and int(v) < 2**64 for _, v in fields), 'mesh timing')
    times = [int(v) for _, v in fields]
    # Both clip readings use the same Instant. Compare before rounding to ms.
    require(times[0] <= times[-1], 'M03 cumulative timing')
    require(times[-1] <= outer_ns, 'mesh process duration')
    return times


def statistics(n, maximum, rms, p95):
    require(n > 0 and 0 <= p95 <= maximum < math.inf and 0 <= rms <= maximum
            and (n >= 20 or p95 == maximum), 'sample order statistics')


def pooled(a, b, total):
    # A pooled nearest-rank quantile lies between the two directional ones.
    require(total[0] == max(a[0], b[0]) and min(a[1], b[1]) <= total[1] <= max(a[1], b[1]),
            'pooled maximum or P95')


def topology(name, asset, **env):
    log = execute(name, [BIN/'examples/topology_evidence', asset], **env)
    times = mesh_times(name, log, process_ns(METRICS[name]))
    d = number(log, 'D=')
    uv_stats = []
    result = dict(D=d)
    for direction in ['AB', 'BA', 'pool']:
        line, = [s for s in log.splitlines() if s.startswith(direction+' Coverage')]
        dist, uv = line.split(' Observations ')
        r = dict(samples=int(number(dist, 'samples: ')), maximum=number(dist, 'distance_m: '),
                 rms=number(dist, 'rms_m: '), p95=number(dist, 'p95_m: '), uv95=number(uv, 'p95: '))
        statistics(r['samples'], r['maximum'], r['rms'], r['p95'])
        uv_max = number(uv, 'texels: ')
        statistics(r['samples'], uv_max, number(uv, 'rms: '), r['uv95'])
        uv_stats.append((uv_max, r['uv95']))
        r['pct'] = 100*r['p95']/d
        require(r['samples'] > 0 and r['samples'] == number(dist, 'live: ') == number(uv, 'samples: ')
                == number(uv, 'live: ') and number(uv, 'missing: ') == number(uv, 'ambiguous: ') == 0
                and 0 <= r['pct'] <= .15 and 0 <= r['uv95'] <= 1 and 0 <= r['rms'] <= r['maximum'], r)
        result[direction] = r
    pooled(*uv_stats)
    pooled(*[(result[k]['maximum'], result[k]['p95']) for k in ('AB', 'BA', 'pool')])
    require('self_intersections: Measured(0)' in log and 'non_manifold_edges: 0' in log
            and 'non_manifold_vertices: []' in log and 'inconsistent_winding_edges: 0' in log, name)
    if name == 'M02':
        controls = log.split('M02 control ')
        require(len(controls) == 3 and 'input=1000000 output=250000' in log and 'marked: 1500' in log
                and 'uv_flips=0' in log and 'target=1 reachable=' in log and 'conflict=true' in log, name)
        result.update(offset_m=number(controls[1], 'p95_m: '), offset_uv=number(controls[2], 'p95: '),
                      simplify_ms=times[0]/1e6)
        require(result['offset_m'] > .0015*d and result['offset_uv'] > 1, 'offset controls')
    else:
        good, total = map(int, re.search(r'exterior=6000 strict=(\d+)/(\d+)', log).groups())
        result.update(good=good, total=total, ratio=good/total, drift=number(log, 'drift_pct='),
                      clip_ms=times[0]/1e6, remesh_ms=times[1]/1e6)
        require(name+' h=' in log and 0.9 <= good/total <= 1 and 0 <= result['drift'] <= .05, result)
        remesh_delivery(name, asset, result, log)
    require(result['pool']['samples'] == result['AB']['samples']+result['BA']['samples']
            and result['AB']['samples'] == (1000000 if name == 'M02' else 202000)
            and (name != 'M02' or result['BA']['samples'] == 250000), 'sample totals')
    # Keep every witness, lock, direction and bucket. Only timing varies by run.
    stable = re.sub(r'^(simplify|clip|clip_remesh)_ns=[0-9]+$', r'\1_ns=*', log, flags=re.M)
    require(digest(stable.encode()) == TOPOLOGY[name], name+' complete topology receipt')
    return result


def rust_test(label, package, target, *filters, **env):
    # Run the test process directly so wait4 does not measure Cargo or rustc.
    selector = ['--test', target] if target else ['--lib']
    build = execute(label+'-build', ['cargo', 'test', *CARGO, '--release', '-p', package,
                                     *selector, '--no-run', '--message-format=json'])
    executables = [r['executable'] for r in (json.loads(s) for s in build.splitlines()
                   if s.startswith('{')) if r.get('executable') and r['profile']['test']]
    exe, = executables
    return execute(label, [exe, '--include-ignored', '--test-threads=1', '--nocapture', *filters],
                   WORK, **env)


SIDE = 768
STAGES = ('original', 'pruned', 'decoded')
PAIRS = (('prune', 0, 1), ('spz', 1, 2), ('total', 0, 2))


def frame_scores(images):
    # Peak-one linear RGB, full frame including mirrored borders. Share the
    # first/second moments across the three pairs, keeping only 11 scanlines.
    lut = [c/12.92 if c <= .04045 else ((c+.055)/1.055)**2.4
           for c in (i/255 for i in range(256))]
    weights = [math.exp(-.5*(i/1.5)**2) for i in range(-5, 6)]
    norm = sum(weights)
    w0, w1, w2, w3, w4, w5 = [w/norm for w in weights[:6]]

    def blur(lines):
        # Each pair of taps has the same weight.
        return [w0*(a+k) + w1*(b+j) + w2*(c+i) + w3*(d+h) + w4*(e+g) + w5*f
                for a, b, c, d, e, f, g, h, i, j, k in zip(*lines)]

    def horizontal(row):
        padded = row[5:0:-1] + row + row[-2:-7:-1]
        return blur([padded[i:i+SIDE] for i in range(11)])

    def mirror(y):
        return min(abs(y), 2*(SIDE-1)-y)

    sse, scores = [0.]*3, [0.]*3
    for channel in range(3):
        @lru_cache(maxsize=11)
        def scan(y):
            start = y*SIDE*4+channel
            rgb = [[lut[v] for v in im[start:start+SIDE*4:4]] for im in images]
            products = [[v*v for v in row] for row in rgb]
            products.extend([a*b for a, b in zip(rgb[i], rgb[j])] for _, i, j in PAIRS)
            return [horizontal(row) for row in rgb+products]

        for y in range(SIDE):
            rows = [scan(mirror(t)) for t in range(y-5, y+6)]
            planes = [blur(lines) for lines in zip(*rows)]
            for k, (_, i, j) in enumerate(PAIRS):
                total = scores[k]
                for a, b, aa, bb, ab in zip(planes[i], planes[j], planes[i+3],
                                            planes[j+3], planes[k+6]):
                    lum = (2*a*b+.0001)/(a*a+b*b+.0001)
                    contrast = (2*(ab-a*b)+.0009)/((aa-a*a)+(bb-b*b)+.0009)
                    total += lum*contrast
                scores[k] = total
        scan.cache_clear()
        for k, (_, i, j) in enumerate(PAIRS):
            error = sse[k]
            for a, b in zip(images[i][channel::4], images[j][channel::4]):
                delta = lut[a]-lut[b]
                error += delta*delta
            sse[k] = error
    result = {}
    n = 3*SIDE*SIDE
    for k, (name, _, _) in enumerate(PAIRS):
        result[name+'_psnr'] = -10*math.log10(sse[k]/n) if sse[k] else math.inf
        result[name+'_ssim'] = min(1., max(-1., scores[k]/n))
    return result


def read_view(job):
    path, view_id = job
    images = [(path/f'{view_id}-{stage}.rgba').read_bytes() for stage in STAGES]
    require(all(len(im) == SIDE*SIDE*4 for im in images), 'GPU frame size')
    return frame_scores(images), [digest(im) for im in images]


def check_scores(view, measured):
    errors = {}
    for group, _, _ in PAIRS:
        for metric, floor, tolerance in [('psnr', 32, 1e-10), ('ssim', .97, 1e-12)]:
            key = group+'_'+metric
            actual, reported = measured[key], float(view[key])
            require(math.isfinite(actual) and actual >= floor and (metric != 'ssim' or actual <= 1), f"{view['view']} {key} pixels")
            require(math.isfinite(reported) and reported >= floor
                    and (metric != 'ssim' or reported <= 1), f"{view['view']} {key} CSV")
            errors[key] = abs(actual-reported)
            require(errors[key] <= tolerance, f"{view['view']} {key} mismatch")
    return errors


def verify_frames(path, views, frames):
    start = time.monotonic()
    independent, errors = [], []
    jobs = [(path, v['view']) for v in views]
    with ProcessPoolExecutor(max_workers=min(6, os.cpu_count() or 1)) as pool:
        for view, (scores, hashes) in zip(views, pool.map(read_view, jobs), strict=True):
            errors.append(check_scores(view, scores))
            independent.append(dict(view=view['view'], **scores))
            for stage, sha in zip(STAGES, hashes, strict=True):
                frames[view['view']+'-'+stage]['rgba'] = sha
    # Scores exclude alpha and are subject to rounding. Bind every byte too:
    # SHA-256 over the sorted frame names' binary digests on the reference Mac.
    fingerprint = digest(b''.join(bytes.fromhex(frames[key]['rgba']) for key in sorted(frames)))
    require(fingerprint == 'd732ad12bed8c1f0196c42f7fea23b41b6524afc5e8566c120fc5df1bd7a2571',
            'G04 frame fingerprint')
    worst = {m: max(v for row in errors for k, v in row.items() if k.endswith('_'+m))
             for m in ('psnr', 'ssim')}
    return dict(views=independent, max_abs_error=worst, fingerprint=fingerprint,
                seconds=time.monotonic()-start)


def gpu_envelope(gpu):
    uploads = [row['upload'] for row in gpu['frames'].values()]
    views = gpu['independent']['views']
    require(len(uploads) == 18 and all(type(n) is int and n > 0 for n in uploads)
            and [v['view'] for v in views] == HOLDOUT, 'GPU population')
    bounds = {}
    for pair, _, _ in PAIRS:
        for metric in ('psnr', 'ssim'):
            key = pair+'_'+metric
            scores = [view[key] for view in views]
            bounds[key] = [min(scores), max(scores)]
    return dict(total=sum(uploads), maximum=max(uploads), ranges=bounds)


def check_envelope(gpu, envelope):
    maximum, total = envelope['maximum'], envelope['total']
    require(0 < maximum <= total <= 18*maximum, 'GPU upload bounds')
    require(envelope == gpu_envelope(gpu), 'GPU frame aggregates')


def check_observations(report, out):
    metrics = report['metrics']
    labels = [exact_json(line)[0] for line in (out/'commands.jsonl').read_text().splitlines()]
    require(set(labels) == set(metrics) and len(labels) == len(metrics), 'process inventory')
    for row in metrics.values():
        process_ns(row)
    for name in ('M02', *report['M03']):
        times = mesh_times(name, (out/(name+'.log')).read_text(), process_ns(metrics[name]))
        data = report['QEM'] if name == 'M02' else report['M03'][name]
        keys = ['simplify_ms'] if name == 'M02' else ['clip_ms', 'remesh_ms']
        require([data[k] for k in keys] == [ns/1e6 for ns in times], 'mesh timing report')
    gpu = report['G04']
    check_envelope(gpu, report['gpu_summary'])
    log = (out/'G04.log').read_text()
    check_gpu_log(log, (out/'views.csv').read_text(), process_ns(metrics['G04']))
    require(gpu['seconds'] == number(log, 'prune elapsed '), 'G04 prune time')
    require(report['M0']['protocol_seconds'] == check_protocol(
        (out/'protocol.log').read_text(), process_ns(metrics['protocol'])), 'protocol time')
    check_l3((out/'L3.log').read_text(), process_ns(metrics['L3']))
    check_quota((out/'L4.log').read_text(), pid=metrics['L4']['pid'], outer_ns=process_ns(metrics['L4']))
    routes = {}
    with gzip.open(out/'m0.jsonl.gz') as stream:
        for line in stream:
            record = exact_json(line)
            render = record['case'].startswith('X02')
            serial_calls(record, render)
            routes.setdefault(record['case'], {})[record['route']] = route_metrics(record)
    require(routes == report['routes'], 'M0 process report')


CROSS_FAULTS = {
    'duration': 'L3 serial duration', 'redo-duration': 'L3 serial duration',
    'empty': 'empty latency group', 'singleton': 'L3 latency',
    'reverse': 'M03 cumulative timing', 'mesh-outer': 'mesh process duration',
    'history-clock': 'nested clock duration', 'quota-clock': 'outer process duration',
    'gpu-clock': 'nested clock duration', 'protocol-clock': 'outer process duration',
    'serial': 'M0 serial duration', 'monitor': 'M0 RSS monitor',
    'upload': 'GPU upload bounds', 'score-range': 'GPU frame aggregates',
    'process-clock': 'process measurements', 'route-peak': 'M0 process report',
    'quantile': 'sample order statistics', 'pool': 'pooled maximum or P95',
}


def cross_fault(case, out, work):
    # Each probe changes only its private inputs. Never compare with a capture.
    if case in ('duration', 'redo-duration', 'history-clock'):
        text = (out/'L3.log').read_text()
        result = check_l3(text)
        if case == 'history-clock':
            text = re.sub(r'finished in [0-9.]+s', 'finished in 0.01s', text)
        else:
            direction = 'undo' if case == 'duration' else 'redo'
            cap = result['lower_ns'][direction]//1_000_000
            require(cap > 1, 'latency control setup')
            prefix = 'redo='+('false' if direction == 'undo' else 'true')+' checked_steps=1000 ms='
            text = re.sub(prefix+r'\d+', prefix+str(cap-1), text)
        print(text, flush=True)
        check_l3(text)
    elif case in ('singleton', 'empty'):
        latency_floor(int(case == 'singleton'), 1, 2)
    elif case in ('reverse', 'mesh-outer'):
        name = 'M03-1' if case == 'reverse' else 'M02'
        text = (out/(name+'.log')).read_text()
        end = mesh_times(name, text, 2**64)[-1]
        if case == 'reverse':
            equal = re.sub(r'clip_ns=\d+', 'clip_ns='+str(end), text)
            require(mesh_times(name, equal, end) == [end, end], 'M03 equality')
            text = re.sub(r'clip_ns=\d+', 'clip_ns='+str(end+1), text)
        print(text, flush=True)
        mesh_times(name, text, end if case == 'reverse' else end-1)
    elif case == 'quota-clock':
        check_quota((out/'L4.log').read_text(), outer_ns=1)
    elif case == 'protocol-clock':
        check_protocol((out/'protocol.log').read_text(), 1)
    elif case == 'gpu-clock':
        text = re.sub(r'finished in [0-9.]+s', 'finished in 0.01s', (out/'G04.log').read_text())
        check_gpu_log(text, (out/'views.csv').read_text())
    elif case in ('serial', 'monitor'):
        with gzip.open(out/'m0.jsonl.gz') as stream:
            sample = exact_json(next(stream))
        serial_calls(sample, True)
        if case == 'serial':
            sample['elapsed_ms'] = max(sample['call_ms'])
        else:
            sample['sampled_tree_peak_kib'] = None
        serial_calls(sample, True)
    elif case == 'quantile':
        statistics(20, 1, .5, 1.01)
    elif case == 'pool':
        pooled((2, 1), (3, 2), (3, 2.1))
    else:
        report = exact_json((work/'observed.json').read_bytes())
        envelope = report['gpu_summary']
        if case == 'upload':
            envelope['total'] = envelope['maximum']-1
        elif case == 'score-range':
            envelope['ranges']['total_psnr'][0] += .01
        elif case == 'process-clock':
            report['metrics']['M01-ply']['elapsed_ns'] += 1
        elif case == 'route-peak':
            next(iter(next(iter(report['routes'].values())).values()))['rss_kib'] += 1
        check_observations(report, out)


def inject_fault(case, out, work, repo):
    # Only touch private copies. An unguarded validator exception must reach
    # the subprocess exit, exactly as it would in a normal replay.
    out, work = Path(out), Path(work)
    if case in CROSS_FAULTS:
        cross_fault(case, out, work)
    elif case in ('peak', 'early', 'postcapture'):
        ledger_fault(case, out)
    elif case in ('hotcase', 'coldcase'):
        history_fault(case, out, work, repo)
    elif case == 'black':
        view = next(v for v in csv.DictReader((out/'views.csv').read_text().splitlines())
                    if v['view'] == 'nz')
        with tempfile.TemporaryDirectory(dir=work) as tmp:
            for stage in STAGES:
                name = f'nz-{stage}.rgba'
                shutil.copyfile(work/'g04'/name, Path(tmp)/name)
            (Path(tmp)/'nz-decoded.rgba').write_bytes(bytes([0, 0, 0, 255])*SIDE**2)
            scores, _ = read_view((Path(tmp), 'nz'))
            print(scores, flush=True)
            check_scores(view, scores)
    elif case in ('index', 'zero', 'middle', 'cap'):
        raw = bytearray((work/'out.ply').read_bytes())
        start = raw.index(b'end_header\n') + len(b'end_header\n')
        n = 151357
        points = set(struct.iter_unpack('<fff', raw[start:start+12*n]))
        first = start+12*n+1
        require(digest(raw) == PLY_SHA, 'pristine PLY')
        if case == 'index':
            struct.pack_into('<i', raw, first, n)
        else:
            row, offset = {'zero': (0, 4), 'middle': (150002, 8), 'cap': (300003, 8)}[case]
            base = first+13*row
            require(raw[base] != raw[base+offset]
                    and raw[base+1:base+4] == raw[base+offset+1:base+offset+4], 'PLY fault setup')
            raw[base+offset] = raw[base]
        check_ply(raw, points)
    else:
        global M0
        M0 = module(Path(repo)/'benchmarks/m0/replay_m0_h2.py')
        rows = [json.loads(line) for line in (out/'M01-ply.log').read_text().splitlines()]
        panel_checks(rows)
        if case == 'count':
            rows[2]['repairs'][0]['changed'] = 0
        elif case == 'scene':
            rows[-1]['scene_rev'] = 99
        elif case == 'source':
            rows[3]['repairs'][0]['boundaries'][3]['corner_sources'][0][0] = 0
        elif case == 'identity':
            rows[6]['value']['target'] = 'm1@1'
        elif case == 'reference':
            rows[6]['value']['reference'] = 'm1@3'
        elif case == 'samples':
            rows[6]['value']['symmetric']['samples'] -= 1
        elif case == 'direction':
            rows[6]['value']['a_to_b']['statistics']['direction'] = 'a_to_a'
        elif case == 'live':
            rows[5]['value']['live'] = 300001
        elif case == 'bucket':
            rows[5]['value']['open'] += 1
        elif case in ('key', 'absent'):
            args = json.loads((out/'M01-ply.requests.json').read_text())[-1]['args']
            check_export(rows[-1], args)
            if case == 'absent':
                del rows[-1]['key']
            else:
                rows[-1]['key'] = 'oux'
            check_export(rows[-1], args)
        panel_checks(rows)


def delivery_controls():
    faults = dict(peak='L3 disk quota', early='L3 disk quota', postcapture='L3 capture',
                  hotcase='hot tx pages', coldcase='cold tx pages',
                  count='M01 changed sum', scene='M01 scene_rev', source='M01 corner geometry',
                  index='PLY face index', black='nz spz_psnr pixels',
                  zero='PLY repeated vertex', middle='PLY repeated vertex', cap='PLY repeated vertex',
                  identity='M01 distance identity', reference='M01 distance identity',
                  samples='M01 distance samples', direction='M01 distance stats',
                  live='M01 wall live', bucket='M01 wall buckets', key='output key', absent='output key')
    return run_faults(faults)


def run_faults(faults):
    exits = {}
    for case, message in faults.items():
        cmd = [*PY, '-c', 'import runpy,sys; runpy.run_path(sys.argv[1])["inject_fault"](*sys.argv[2:])',
               Path(__file__).resolve(), case, OUT, WORK, ROOT]
        proc = subprocess.run(cmd, cwd=WORK, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        (OUT/f'fault-{case}.log').write_text(proc.stdout)
        require(proc.returncode == 1 and not re.search(r'^PASS', proc.stdout, re.M)
                and not (WORK/'results.json').exists() and not (OUT/'results.json').exists()
                and proc.stdout.rstrip().endswith('ValueError: '+message),
                (case, proc.returncode, proc.stdout))
        exits[case] = dict(exit=proc.returncode, error=message)
    return exits


HOLDOUT = ['px', 'nx', 'py', 'ny', 'pz', 'nz']
TRAIN = ['ppp', 'ppn', 'pnp', 'pnn', 'npp', 'npn', 'nnp', 'nnn']


def check_cameras(manifest, rotated):
    require(set(manifest) == {'version', 'statistical', 'holdout'}
            and type(manifest['version']) is int and manifest['version'] == 1, 'camera schema')

    def cross(a, b):
        return [a[i-2]*b[i-1]-a[i-1]*b[i-2] for i in range(3)]

    def unit(v):
        return [x/math.hypot(*v) for x in v]

    def dot(a, b):
        return sum(x*y for x, y in zip(a, b, strict=True))

    # Rebuild the octants, axial views and rotated holdouts from their IDs.
    c, t = math.cos(.37), math.sin(.37)/math.sqrt(3)
    d = (1-c)/3
    rotation = [[d+c, d-t, d+t], [d+t, d+c, d-t], [d-t, d+t, d+c]]
    for group, ids in [('statistical', TRAIN), ('holdout', HOLDOUT)]:
        for name, item in zip(ids, manifest[group], strict=True):
            cam = item['camera']
            require(set(item) == {'id', 'camera'} and item['id'] == name and
                    dict(cam, world_to_view=None) == dict(world_to_view=None, width=SIDE, height=SIDE,
                    near_m=1, far_m=17, projection=dict(kind='orthographic', height_m=1.8)), 'camera')
            if group == 'statistical':
                back = unit([1 if v == 'p' else -1 for v in name])
            else:
                back = [0, 0, 0]
                back['xyz'.index(name[1])] = 1 if name[0] == 'p' else -1
            right = unit(cross([0, 0, 1] if abs(back[1]) == 1 else [0, 1, 0], back))
            basis = [right, cross(back, right), back]
            if group == 'holdout' and rotated:
                basis = [[dot(row, col) for col in zip(*rotation)] for row in basis]
            shift = [dot(row, [-.4, -.4, -.5]) for row in basis]
            shift[2] -= 9
            matrix = [list(v)+[0] for v in zip(*basis)]+[shift+[1]]
            require(all(type(a) in (int, float) and abs(a-b) <= 4e-15
                        for u, v in zip(cam['world_to_view'], matrix, strict=True)
                        for a, b in zip(u, v, strict=True)), 'camera transform')


def check_gpu_log(log, table, outer_ns=None):
    lines = log.split('\n')
    cases = ['alias_or_reduced_resolution_never_reaches_hardware',
             'corrupt_cold_page_is_a_storage_error_before_render',
             'high_detail_stops_before_holdout_and_preserves_redo',
             'oversize_or_clipped_sh_fails_without_publication',
             'racing_edit_wins_without_a_partial_prune',
             'small_batch_caps_eleven_at_one_row_per_check',
             'small_batch_rejects_nine_active_rows_without_touching_history',
             'small_batch_signed_zero_preserves_colored_rows_and_spz']
    require(len(lines) == 49 and lines[:2] == ['', 'running 9 tests']
            and lines[2:4]+lines[39:45] == [f'test {x} ... ok' for x in cases]
            and lines[38] == 'ok' and lines[45] == lines[47] == lines[48] == ''
            and lines[4].startswith('test g04_million ... frame '), 'G04 tests')
    timing = re.fullmatch(r'prune elapsed ([0-9]+)(?:\.([0-9]{1,9}))?s', lines[22])
    require(timing, 'G04 elapsed')
    prune_ns = int(timing[1])*10**9+int((timing[2] or '').ljust(9, '0'))
    require(prune_ns > 0, 'G04 elapsed')
    harness_time(lines[46], 9, 0, prune_ns, outer_ns)
    require(table == '\n'.join(lines[23:31]) and lines[30] == '', 'G04 CSV vs process')
    views = list(csv.DictReader(table.splitlines()))
    columns = ['view', 'backend']+[x+'_covered' for x in STAGES]+[
        pair+'_'+metric for pair, _, _ in PAIRS for metric in ('psnr', 'ssim')]
    coverage = [(340054, 340053, 340125), (342958, 342957, 342745), (337335, 337334, 337401)]
    for i, (name, view) in enumerate(zip(HOLDOUT, views, strict=True)):
        require(list(view) == columns and view['view'] == name and view['backend'] == 'Metal'
                and tuple(int(view[s+'_covered']) for s in STAGES) == coverage[i//2], 'G04 view')
        for pair, _, _ in PAIRS:
            require(32 <= float(view[pair+'_psnr']) < math.inf and .97 <= float(view[pair+'_ssim']) <= 1,
                    'G04 CSV thresholds')
    batches = re.findall(r'removed: (\d+), statistical_view: "(\w+)", pruning: Quality '
                         r'\{ psnr_db: ([0-9.]+), ssim: ([0-9.]+)', lines[31])
    require(lines[31].startswith('PLY 236001478 SPZ 51203944 batches [')
            and [(int(n), name) for n, name, _, _ in batches] == [(100000, 'pnn'), (200000, 'npp')]
            and all(name in TRAIN and 32 <= float(p) < math.inf and .97 <= float(s) <= 1
                    for _, name, p, s in batches), 'G04 batch')
    audit = re.findall(r'rotated (\w+) ([0-9.]+) ([0-9.]+)', log)
    require([x[0] for x in audit] == HOLDOUT and all(32 <= float(p) < math.inf and .97 <= float(s) <= 1
                                                     for _, p, s in audit), 'G04 rotated')
    frames = {}
    expected = [(i, s) for i in HOLDOUT for s in STAGES]
    actual = re.findall(r'frame (\w+) (\w+) (\d+) (\d+) (\d+)', log)
    for key, (view_id, stage, count, refs, upload) in zip(expected, actual, strict=True):
        count, refs, upload = map(int, (count, refs, upload))
        require((view_id, stage) == key and count == (1000000 if stage == 'original' else 800000)
                and 0 < refs <= count*48*48 and upload == count*64+80+4*(48*48+1+refs), 'GPU frame')
        buffers = max(count*(64+48+16+16)+80, 48*count+upload-count*64+2*768*768*12)
        frames[view_id+'-'+stage] = dict(upload=upload, buffers=buffers, refs=refs)
    # Additional fixed Metal reference, independent of this run's captures.
    stable = re.sub(r'prune elapsed [0-9.]+s', 'prune elapsed *', log)
    stable = re.sub(r'finished in [0-9.]+s', 'finished in *', stable)
    require(digest(stable.encode()) == GPU_RECEIPT, 'G04 complete receipt')
    return views, batches, audit, frames


def gpu():
    path = WORK/'g04'
    log = rust_test('G04', 'energon-gpu', 'pruning', ENERGON_L5='1', ENERGON_L2_EVIDENCE_DIR=str(path))
    views, batches, audit, frames = check_gpu_log(log, (path/'views.csv').read_text(), process_ns(METRICS['G04']))
    captured('G04', log)
    src = path/'source.ply'
    require(digest(src.read_bytes()) == '0f12030444a189b240f88746ff50381487a7ed6fe27c46e07e7b8d039fe27fc2',
            'G04 fixture')
    for name in ['views.csv', 'cameras.json', 'rotated.json']:
        shutil.copyfile(path/name, OUT/name)
    for name in ('cameras.json', 'rotated.json'):
        check_cameras(exact_json((path/name).read_bytes()), name == 'rotated.json')
    independent = verify_frames(path, views, frames)
    codec = spz(path)
    size = src.stat().st_size
    require(codec['bytes']*10 <= size*3 and codec['rows'] == 1000000-int(batches[-1][0])
            and f"PLY {size} SPZ {codec['bytes']} batches" in log, codec)
    result = dict(views=views, independent=independent, batches=batches, rotated=audit, frames=frames,
                  seconds=number(log, 'prune elapsed '), codec=codec, ply_bytes=size,
                  source_sha=digest(src.read_bytes()), ratio=codec['bytes']/size)
    check_gpu_report(result)
    return result


def history():
    log = rust_test('L3', 'energon-domain', 'unique_page_spill',
                    'async_thousand_gaussian_edits_with_visibility_undo_redo')
    result = check_l3(log, process_ns(METRICS['L3']))
    captured('L3', log)
    quota = rust_test('L4', 'energon-core', None, 'l4_', '::l4::', 'async_exact_watermark',
                      'async_failures_retain_retry')
    result.update(check_quota(quota, WORK, METRICS['L4']['pid'], process_ns(METRICS['L4'])))
    captured('L4', quota)
    cold = execute('cold', [*PY, ROOT/'tools/test_cold_history.py', BIN, OUT/'cold'])
    routes = [exact_json(s) for s in captured('cold', cold).splitlines()]
    check_cold(routes)
    raw = execute('eof', [*PY, ROOT/'tools/test_cold_eof.py', BIN])
    eof = [exact_json(line) for line in captured('eof', raw).splitlines()]
    check_eof(eof, module(ROOT/'tools/test_cold_history.py'))
    return dict(result, routes=routes, eof=eof)


def check_eof(rows, tool):
    expected = []
    for binary in ('energon', 'energon-mcp'):
        for mode in ('normal', 'repaired', 'blocked', 'broken_multi'):
            writes = 3 if mode == 'repaired' else 1
            depth = 9215+writes
            failed = int(mode in ('blocked', 'broken_multi'))
            sessions = 2 if mode == 'broken_multi' else 1
            error = ('cold_io: could not delete session spill files\n'
                     'cold_io: session spill shutdown failed\n') if mode == 'blocked' else ''
            expected.append(dict(binary=binary, mode=mode, exit=failed, stdout_tail='',
                                 before=tool.snapshot(depth, depth, writes=writes, peak=writes),
                                 stderr=None if sessions == 2 else error, sessions=sessions,
                                 cleared=sessions-failed, remaining=[['.cold', PAGE]]*failed))
    tool.same(rows, expected, 'EOF history and cleanup')


def mapping_pair(cli_record, mcp_record, i):
    request, reply = cli_record
    rpc, response = mcp_record
    text = response['result']['content'][0]['text']
    expected = dict(jsonrpc='2.0', id=i, method='tools/call', params=dict(
        session=request['session'], name=request['tool'], arguments=request['args']))
    result = dict(isError=not reply['ok'], structuredContent=reply, content=[dict(type='text', text=text)])
    require(set(request) == {'session', 'tool', 'args'} and stamp(expected) == stamp(rpc)
            and stamp(response) == stamp(dict(jsonrpc='2.0', id=i, result=result))
            and stamp(exact_json(text)) == stamp(reply), 'mapping wire identity')


def mapping_counts(log, matrix):
    names = ['energon-json', 'energon-pipe', 'energon-mcp-json', 'energon-mcp-pipe']
    require(log == ''.join(f'{name} 96 cases 1515 receipts\n' for name in names)
            and len(matrix) == 96, 'mapping counts')


def mappings():
    out = OUT/'mapping'
    log = execute('mapping', [*PY, ROOT/'tools/check_topology.py', BIN, out])
    matrix = json.loads((out/'matrix.json').read_text())
    negative = Counter(x[0] for x in matrix if x[5] == 'ambiguous_mapping')
    require(all(negative[key] for key in ('weld', 'fan', 'delete', 'split', 'clip', 'qem'))
            and log.count(f'{len(matrix)} cases') == 4 and
            any(x[0] == 'split' and x[3:6] == [[3, 2], [5, 4], 'ok'] for x in matrix), negative)
    mapping_counts(log, matrix)
    for fmt in ('json', 'pipe'):
        with (out/f'energon-{fmt}.jsonl').open() as cli, (out/f'energon-mcp-{fmt}.jsonl').open() as rpc:
            count = 0
            for count, (a, b) in enumerate(zip(cli, rpc, strict=True), 1):
                mapping_pair(exact_json(a), exact_json(b), count)
            require(count == 1515, 'mapping trace length')
    require(file_set(out, out.iterdir()) == MAPPING, 'mapping transcripts')
    return dict(per_route=len(matrix), ambiguous=negative)


def frozen(corpus):
    home = ROOT/'benchmarks/m0'
    protocol = home/'protocol'
    manifest = (home/'manifest.json').read_bytes()
    inventory = (protocol/'inputs.sha256').read_bytes()
    require(digest(manifest) == 'ce74480dd5137fa229cb9487bd54fe3797c0e37f7495346702906b7414587cc9'
            and digest(inventory) == 'c50f3a124768c85121a99cbc162d522860b6bfaa3474f33c3bc24c761201dd67',
            'M0 trust anchors')
    M0.MANIFEST = json.loads(manifest)
    camera = (home/'cameras.json').read_bytes()
    require(digest(camera) == M0.MANIFEST['cameras_sha256'], 'M0 rig')
    M0.RIG = json.loads(camera)
    entries = dict(line.split('  ')[::-1] for line in inventory.decode().splitlines())

    def check(base, name):
        with (base/name).open('rb') as stream:
            require(hashlib.file_digest(stream, 'sha256').hexdigest() == entries[name], 'SHA mismatch '+name)
    require(len(entries) == 42, 'inventory')
    for name in entries:
        check(corpus, name)
    verify = execute('verify', [*PY, home/'verify.py', corpus])
    check_inventory(verify, M0.MANIFEST)
    require('42 inputs verified' in verify and
            digest(verify.encode()) == '2c1fa193f8d9dfa1bddf03fb91624dfd5a2de2e11fa1dd5557a203096f27808a',
            'verification')
    judge = exact_json(execute('judge', [*PY, 'judge.py', 'example.json', '--inputs', corpus], protocol))
    check_judge(judge, protocol)
    tests = execute('protocol', [*PY, '-m', 'unittest', '-v'], protocol)
    seconds = check_protocol(tests, process_ns(METRICS['protocol']))
    wrong = WORK/'wrong'
    wrong.mkdir()
    name = 'M03-1.obj'
    data = (corpus/name).read_bytes()
    controls = {}
    for kind, raw in [('substitution', (corpus/'M03-2.obj').read_bytes()),
                      ('bit', bytes([data[0] ^ 1])+data[1:])]:
        (wrong/name).write_bytes(raw)
        try:
            check(wrong, name)
        except ValueError as e:
            require(str(e) == 'SHA mismatch '+name, e)
            controls[kind] = str(e)
        else:
            raise ValueError(kind+' accepted')
    return dict(inputs=len(entries), protocol_tests=14, protocol_seconds=seconds, cases=Counter(c['kind'] for c in judge['cases']),
                controls=controls)


def check_deliveries():
    proofs = {}
    for name, expected in DELIVERIES.items():
        root = WORK/name
        if name.startswith('M03'):
            files = root.glob('*.obj')
        elif name == 'g04':
            files = root.iterdir()
        else:
            files = [root/'out.glb', *(root/'pkg').rglob('*')]
        proofs[name] = file_set(root, files)
        require(proofs[name] == expected, name+' complete delivery bytes')
    for item in ('cameras.json', 'rotated.json', 'views.csv'):
        require((OUT/item).read_bytes() == (WORK/'g04'/item).read_bytes(), 'G04 receipt '+item)
    require(file_sha(WORK/'out.ply') == PLY_SHA, 'PLY bytes')
    return proofs


def serial_calls(sample, render):
    # H2 records integer perf_counter_ns deltas divided by 1e6. Recover
    # those integers rather than adding the rounded binary64 millisecond values.
    def ns(ms):
        require(type(ms) in (int, float) and 0 < ms < 2**64/1e6, 'M0 time range')
        value = round(ms*1e6)
        require(value/1e6 == ms, 'M0 clock precision')
        return value

    total = ns(sample['elapsed_ms'])
    spent = sum(ns(v) for v in sample['call_ms'])
    require(spent <= total, 'M0 serial duration')
    tree = sample['sampled_tree_peak_kib']
    require((type(tree) is int and tree >= 0) if render else tree is None, 'M0 RSS monitor')
    rss = sample['peak_rss_kib']
    require(type(rss) in (int, float) and 0 < rss < math.inf, 'M0 RSS')
    return total-spent


def check_wire(sample, calls, route):
    n = len(calls)
    require(type(sample['rounds']) is type(sample['tool_calls']) is int
            and sample['rounds'] == sample['tool_calls'] == len(sample['call_ms']) == n, 'M0 calls')
    serial_calls(sample, any(args.get('kind') == 'render' for _, args in calls))
    for i, ((tool, args), req, response, row) in enumerate(zip(
            calls, sample['requests'], sample['responses'], sample['receipts'], strict=True), 1):
        require(req == M0.wire(route, i, tool, args), 'M0 request')
        raw = exact_json(response)
        if route.startswith('mcp'):
            require(set(raw) == {'jsonrpc', 'id', 'result'} and type(raw['id']) is int
                    and raw['jsonrpc'] == '2.0' and raw['id'] == i, 'M0 RPC identity')
            msg, = raw['result']['content']
            require(set(raw['result']) == {'content', 'structuredContent', 'isError'}
                    and set(msg) == {'type', 'text'} and msg['type'] == 'text' and raw['result']['isError'] is False
                    and stamp(exact_json(msg['text'])) == stamp(row), 'M0 RPC content')
            raw = raw['result']['structuredContent']
        require(stamp(raw) == stamp(row) and row['ok'] is True, 'M0 receipt')
        if tool == 'inspect':
            require(row['topic'] == args['topic'], 'M0 topic')
        if tool == 'output':
            require(row['at'] == args['at'], 'M0 output revision')
            if args['kind'] == 'export':
                # Frozen H2 standalone exports omit scene_rev and its key echo.
                expected = dict(ok=True, scene='unchanged', changed=0, file='published',
                                at=args['at'], staged_readback='passed', readback='passed', **args['q'])
                require(stamp(row) == stamp(expected), 'M0 export')
            else:
                path = Path(row['path'])
                parts = [row[k+'_upload_bytes'] for k in ('mesh', 'gaussian', 'marker')]
                require(path.name == 'render.png' and all(type(x) is int and x >= 0 for x in parts)
                        and 0 < row['upload_bytes'] == sum(parts), 'M0 upload total')
                require(path.parent.parent == WORK and re.fullmatch(
                    r'energon-render-\d+-0-render', path.parent.name), 'M0 render path')


def check_cold_route(history_tool, path, summary):
    model = history_tool.History(summary['route'], summary['target'])
    with gzip.open(path, 'rb') as stream:
        for line in stream:
            request, reply = exact_json(line)
            model.accept(request, reply)
    model.finish(summary)


def check_cold(routes):
    names = [binary+'-'+fmt for binary in ('energon', 'energon-mcp') for fmt in ('json', 'pipe')]
    require([r['route'] for r in routes] == names, 'cold routes')
    tool = module(ROOT/'tools/test_cold_history.py')
    for summary in routes:
        path = OUT/'cold'/(summary['route']+'.jsonl.gz')
        sha = file_sha(path)
        check_cold_route(tool, path, summary)
        CAPTURES[path] = sha


def history_fault(case, out, work, repo):
    tool = module(Path(repo)/'tools/test_cold_history.py')
    with tempfile.TemporaryDirectory(dir=work) as tmp:
        if case == 'hotcase':
            # Intercept exactly the last redo of a fresh production process.
            accept = tool.History.accept

            def intercept(model, wire, reply):
                if wire['args'].get('key') == 'forward':
                    require(reply['source'] == 'hot' and reply['verified_pages'] == 0, 'hot setup')
                    print(wire, reply, flush=True)
                    reply = dict(reply, verified_pages=1)
                return accept(model, wire, reply)

            tool.History.accept = intercept
            tool.route(work/'target/release/energon', False, Path(tmp))
        else:
            summary = exact_json((out/'cold.log').read_text().splitlines()[0])
            path = Path(tmp)/'retry.gz'
            changed = 0
            with gzip.open(out/'cold/energon-json.jsonl.gz') as src, gzip.open(path, 'wb') as dst:
                for line in src:
                    if b'"key":"retry"' in line:
                        if not changed:
                            require(line.count(b'"verified_pages":1') == 1, 'cold setup')
                            print(line, flush=True)
                            line = line.replace(b'"verified_pages":1', b'"verified_pages":0')
                        changed += 1
                    dst.write(line)
            require(changed == 2, 'retry pair')
            check_cold_route(tool, path, summary)


def captured(label, text):
    # Timings, page selection and poll counts vary. Bind them to the private
    # process capture before extracting any derived numbers from the log.
    require(digest(text.encode()) == CAPTURES[OUT/(label+'.log')], label+' capture')
    return text


PAGE = 16384
QUOTA = 2**31
UINT = r'(?:0|[1-9][0-9]{0,19})'
DISK = r'DiskUsage \{ limit: (\d+), reserved: (\d+), live: (\d+), peak: (\d+) \}'
SPILL = (r'SpillStats \{ disk: '+DISK+r', active_bytes: (\d+), retained_bytes: (\d+), '
         r'hidden_bytes: (\d+), pending_pages: (\d+), writes: (\d+), restores: (\d+), '
         r'peak_retained_bytes: (\d+), peak_with_reservations: (\d+), waits: (\d+), '
         r'error: None, cleanup_error: None \}')
HISTORY = (r'history=HistoryStats \{ hot_undo: (\d+), hot_redo: (\d+), cold_undo: (\d+), '
           r'cold_redo: (\d+), failed: 0, cold_failed: 0, last: Recovery \{ attempted: (\d+), '
           r'verified: (\d+) \} \}')


def duration(text):
    require(re.fullmatch(r'(?:0|[1-9][0-9]*)(?:\.[0-9]+)?', text)
            and math.isfinite(float(text)), 'invalid duration')
    return float(text)


def latency_floor(n, p95, maximum):
    # ceil(0.95*n) is n - floor(n/20). The final observation is the max.
    if n == 0:
        require(p95 == maximum == 0, 'empty latency group')
        return 0
    require(0 < n <= 1000 and 0 < p95 <= maximum and (n >= 20 or p95 == maximum),
            'L3 latency')
    return maximum+(n//20)*p95


def traversal_floor(ms, groups):
    floor = sum(latency_floor(*group) for group in groups)
    # Duration::as_millis truncates. Equality at this upper bound is impossible.
    require(floor < (ms+1)*1_000_000, 'L3 serial duration')
    return floor


def rounded_clock(text, places, inner_ns=0, outer_ns=None):
    # libtest rounds to centiseconds, unittest to milliseconds. Include both
    # half-unit ties. The actual interval is inside the parent process.
    require(re.fullmatch(r'(?:0|[1-9][0-9]*)\.[0-9]{'+str(places)+'}', text), 'clock precision')
    unit = 10**(9-places)
    shown = int(text.replace('.', ''))*unit
    require(inner_ns <= shown+unit//2, 'nested clock duration')
    if outer_ns is not None:
        require(max(inner_ns, shown-unit//2) <= outer_ns, 'outer process duration')
    return duration(text)


def check_l3(log, outer_ns=None):
    # Parse every byte of the harness output before consulting any saved SHA.
    lines = log.split('\n')
    require(len(lines) == 17 and lines[:2] == ['', 'running 1 test']
            and lines[12:14] == ['ok', ''] and lines[15:] == ['', ''], 'L3 harness')
    footer = re.fullmatch(r'test result: ok\. 1 passed; 0 failed; 0 ignored; 0 measured; '
                          r'9 filtered out; finished in ([0-9.]+)s', lines[14])
    require(footer, 'L3 outcome')
    lower = {}

    def values(n, pattern):
        match = re.fullmatch(pattern, lines[n-1], re.ASCII)
        require(match and all(re.fullmatch(UINT, x) and int(x) < 2**64 for x in match.groups()),
                f'L3 line {n}')
        return tuple(map(int, match.groups()))

    disks, ledgers, histories, latency, times = [], [], [], {}, {}
    total = 10000*PAGE
    base = 35*PAGE
    files = (total-(144 << 20))//PAGE+1

    def disk(fields):
        limit, reserved, live, peak = fields
        require(limit == QUOTA and 0 <= live <= live+reserved <= peak <= limit,
                'L3 disk quota')
        # At most the full fixture plus one restore batch can have leases.
        require(peak <= total+base+14*PAGE, 'L3 fixture disk bound')
        require(reserved == 0 and live % PAGE == peak % PAGE == 0 and
                (not disks or peak >= disks[-1]['peak']), 'L3 disk watermark')
        disks.append(dict(limit=limit, reserved=reserved, live=live, peak=peak))

    def ledger(fields):
        disk(fields[:4])
        active, retained, hidden, pending, writes, restores, high, charged, waits = fields[4:]
        live = disks[-1]['live']
        require(active == base and hidden == pending == waits == 0 and
                high == live+retained == total and retained < 144 << 20 and
                live == (writes-restores)*PAGE and high <= charged <= 192 << 20 and
                charged == total+4*PAGE, 'L3 spill ledger')
        if not ledgers:
            require(writes == files and restores == 0 and live == disks[0]['peak'], 'L3 first spill')
        else:
            prev = ledgers[-1]
            require(prev['writes'] < writes <= prev['writes']+10000
                    and prev['restores'] < restores <= prev['restores']+10000,
                    'L3 cumulative pages')
        ledgers.append(dict(retained=retained, writes=writes, restores=restores,
                            peak_retained=high, peak_charged=charged))

    initial = values(3, r'test async_thousand_gaussian_edits_with_visibility_undo_redo \.\.\. '
                     r'commits=1000 hide=100 show=100 base_bytes=573440 unique_history_pages=10000 '
                     r'unique_history_bytes=163840000 cold_files=(\d+) stats='+SPILL)
    require(initial[0] == files, 'L3 file count')
    ledger(initial[1:])
    for n, redo, direction in [(4, 'false', 'undo'), (8, 'true', 'redo')]:
        ms, *stats = values(n, 'redo='+redo+r' checked_steps=1000 ms=(\d+) stats='+SPILL)
        ledger(stats)
        times[direction] = ms
        groups = []
        for offset, kind in enumerate(('hot', 'cold'), 1):
            count, p95, maximum = values(n+offset, 'latency redo='+redo+' '+kind+
                                         r' n=(\d+) p95_ns=(\d+) max_ns=(\d+)')
            # Rust omits empty groups. This fixture must exhibit both paths.
            require(count > 0, 'missing latency samples')
            groups.append((count, p95, maximum))
            latency[kind+'_'+direction] = dict(n=count, p95_ns=p95, max_ns=maximum,
                                              p95_ms=p95/1e6, max_ms=maximum/1e6)
        lower[direction] = traversal_floor(ms, groups)
        cold = latency['cold_'+direction]['n']
        restored = ledgers[-1]['restores']-ledgers[-2]['restores']
        require(cold+latency['hot_'+direction]['n'] == 1000 and cold <= restored <= 14*cold,
                'L3 recovery counts')
        histories.append(values(n+3, HISTORY+' expected=1000 actual=1000'))
        attempted = histories[-1][4]
        require(attempted <= restored and (not attempted or
                cold-1 <= restored-attempted <= 14*(cold-1)), 'L3 last recovery')
    serial_ns = sum(max(ms*1_000_000, lower[k]) for k, ms in times.items())
    elapsed = rounded_clock(footer[1], 2, serial_ns, outer_ns)
    final = values(12, r'fork_live=573440 redo=0 files=\[\] '+HISTORY+' disk='+DISK)
    disk(final[6:])
    require(disks[-1]['live'] == disks[-1]['reserved'] == 0, 'L3 fork cleanup')
    histories.append(final[:6])
    for i, (hot_u, hot_r, cold_u, cold_r, attempted, verified) in enumerate(histories):
        require(attempted == verified <= 14 and hot_u+cold_u == (2000 if i == 2 else 1000)
                and hot_r+cold_r == (1000 if i else 0), 'L3 history counts')
        if i < 2:
            require(hot_u == latency['hot_undo']['n'] and cold_u == latency['cold_undo']['n'],
                    'L3 undo counts')
        else:
            require(hot_u >= histories[1][0] and cold_u >= histories[1][2], 'L3 fork undo')
        if i:
            require(hot_r == latency['hot_redo']['n'] and cold_r == latency['cold_redo']['n'],
                    'L3 redo counts')
    return dict(latency=latency, cold_files=files, peak=max(v['peak_charged'] for v in ledgers),
                disks=disks, ledgers=ledgers, histories=list(map(list, histories)),
                traversal_ms=times, lower_ns=lower, seconds=elapsed)


def check_history_report(result):
    # Validate the on-disk transcripts again, including derived measurements.
    expected = check_l3((OUT/'L3.log').read_text())
    expected.update(check_quota((OUT/'L4.log').read_text()))
    for key, label in [('routes', 'cold'), ('eof', 'eof')]:
        expected[key] = [exact_json(line) for line in (OUT/(label+'.log')).read_text().splitlines()]
    require(stamp(result) == stamp(expected), 'history report')


def ledger_fault(case, out):
    global OUT, CAPTURES
    OUT = out
    log = out/'L3.log'
    raw = log.read_text()
    check_l3(raw)
    rows = raw.splitlines(keepends=True)
    index = 3 if case == 'early' else 11
    match, = re.finditer(DISK, rows[index])
    print(rows[index], end='')
    rows[index] = rows[index][:match.start(4)]+str(QUOTA+PAGE)+rows[index][match.end(4):]
    print(rows[index], end='', flush=True)
    if case == 'postcapture':
        with tempfile.TemporaryDirectory() as tmp:
            OUT = Path(tmp)
            copy = OUT/'L3.log'
            copy.write_text(raw)
            CAPTURES = {copy: file_sha(copy)}
            copy.write_text(''.join(rows))
            captured('L3', copy.read_text())
    else:
        # No captured digest exists in this subprocess.
        check_l3(''.join(rows))


def harness_time(line, passed, filtered, inner_ns=0, outer_ns=None):
    prefix = (f'test result: ok. {passed} passed; 0 failed; 0 ignored; 0 measured; '
              f'{filtered} filtered out; finished in ')
    require(line.startswith(prefix) and line.endswith('s'), 'test totals')
    return rounded_clock(line[len(prefix):-1], 2, inner_ns, outer_ns)


def check_quota(log, work=None, pid=None, outer_ns=None):
    # Ledger order follows the single-threaded L4 scenarios. Disk columns are
    # limit, reserved, live, peak in pages (the contention limit is one byte shy).
    lines = log.split('\n')
    require(len(lines) == 53 and lines[:2] == ['', 'running 12 tests']
            and lines[49] == '' and lines[51:] == ['', ''], 'L4 harness')
    elapsed = harness_time(lines[50], 12, 16, outer_ns=outer_ns)
    limit = QUOTA//PAGE
    empty, held = (1, 0, 0, 1), (1, 1, 0, 1)
    released = (limit, 0, 0, 1)
    cycle = [(limit, 1, 0, 1), (limit, 0, 1, 1), released]
    disks = [(limit, 0, 0, limit), (2-1/PAGE, 0, 0, 1), (limit, 0, 0, 0),
             *cycle, *cycle, *[released]*5, *[(256, 0, 256, 256)]*3, (256, 0, 0, 256),
             held, empty, (2, 2, 0, 2), (2, 0, 0, 2), empty, (3, 0, 0, 3),
             empty, empty, empty, held, empty, empty, (2, 0, 2, 2), (2, 0, 0, 2)]
    trigger, cap = 144 << 20, 192 << 20
    below = trigger-PAGE
    # Active, retained, hidden, pending, writes, restores, two peaks, waits, error.
    pressure = [(0, trigger, trigger, 1, 0, 0, trigger, trigger, 0, 'None'),
                (0, below, below, 0, 1, 0, trigger, cap, 1, 'None'),
                (trigger, 0, 0, 0, 1, 1, trigger, cap, 1, 'None')]
    retry = (trigger, 0, 0, 0, 1, 1, trigger, trigger, 0, 'None')
    spills = [(0, below, below, 0, 0, 0, below, below, 0, 'None'), *pressure, *pressure]
    for code in ('ColdIo', 'ColdCorrupt'):
        spills.extend([(0, trigger, trigger, 0, 0, 0, trigger, trigger, 0, f'Some({code})'), retry])
    spills.append((trigger, 0, 0, 0, 0, 0, trigger, trigger, 0, 'None'))

    def account(match):
        values = tuple(map(int, match.groups()))
        require(all(str(v) == raw for v, raw in zip(values, match.groups()))
                and disks and values == tuple(int(x*PAGE) for x in disks.pop(0)), 'L4 disk scenario')
        maximum, reserved, live, peak = values
        require(live+reserved <= peak <= maximum, 'L4 disk quota')
        return 'D'

    def spill(match):
        values = (*map(int, match.groups()[:-1]), match.groups()[-1])
        require(all(str(v) == raw for v, raw in zip(values, match.groups()))
                and spills and values == spills.pop(0), 'L4 spill scenario')
        return 'S'

    body = re.sub(DISK, account, '\n'.join(lines[2:49]))
    pattern = SPILL.replace(DISK, 'D').replace('error: None,', r'error: (None|Some\(ColdIo\)|Some\(ColdCorrupt\)),')
    body = re.sub(pattern, spill, body)
    require(not disks and not spills, 'L4 missing snapshots')
    collision = re.search(r'files=\["([^"]+)/l3-([1-9]\d*)-11/energon-\2-17\.cold"\]', body)
    require(collision and (work is None or collision[1] == str(work))
            and (pid is None or int(collision[2]) == pid), 'L4 collision identity')
    body = body.replace(collision[0], 'files=[collision]')
    # Preserve case boundaries and every failure, retry and cleanup outcome.
    expected = [
        'test quota::tests::l4_boundaries_and_concurrent_last_block ... ceiling=D',
        'contenders=32 wins=1 rejected=31 final=D',
        'ok',
        'test transaction::spill::tests::async_exact_watermark_wait_admit_and_reject ... below=S',
        'after_sync_before_verify=S exact_reserved=50331648 total=201326592',
        'pressure_extra_pages=1 result=None ledger=(150978560, 50348032)',
        'verified=S',
        'restore_at_cap=ResourceLimit ledger=(150978560, 50348032) cold_file_retained=true',
        'corrupt=ColdCorrupt head_unchanged=true restored=S',
        'after_sync_before_verify=S exact_reserved=50331648 total=201326592',
        'pressure_extra_pages=2 result=Some(ResourceLimit) ledger=(150978560, 50331648)',
        'verified=S',
        'restore_at_cap=ResourceLimit ledger=(150978560, 50348032) cold_file_retained=true',
        'corrupt=ColdCorrupt head_unchanged=true restored=S',
        'ok',
        'test transaction::spill::tests::async_failures_retain_retry_and_reactivation_cancels_eviction '
        '... failure=ColdIo unchanged=true files=0 ledger=S',
        'retry=S',
        'failure=ColdCorrupt unchanged=true files=0 ledger=S',
        'retry=S',
        'reactivated=S',
        'ok',
        'test transaction::spill::tests::l4::batch_exchange_under_fd_pressure ... test '
        'transaction::spill::tests::l4::batch_exchange_under_fd_pressure ... fd attempt=1 '
        'failed_after=127 ColdIo free=253 readable=256 root=same rev=3 tx=Some(TxId { session: 1, '
        'number: 3 }) undo=1 redo=1 disk=D',
        'fd attempt=2 failed_after=127 ColdIo free=253 readable=256 root=same rev=3 tx=Some(TxId { '
        'session: 1, number: 3 }) undo=1 redo=1 disk=D',
        'fd attempt=3 failed_after=127 ColdIo free=253 readable=256 root=same rev=3 tx=Some(TxId { '
        'session: 1, number: 3 }) undo=1 redo=1 disk=D',
        'fd retry complete edit+undo+redo free=253 disk=D files=[]',
        'ok',
        'test transaction::spill::tests::l4::cached_write_failure_does_not_skip_unlink ... '
        'cached=Some(ColdCorrupt) unlink=Some(ColdIo) before=D repaired=D files=[]',
        'ok',
        'test transaction::spill::tests::l4::cleared_exchange_jobs_retain_failed_unlinks ... exchange '
        'cleanup=Err(ColdIo) before=D repaired=D files=[]',
        'ok',
        'test transaction::spill::tests::l4::failed_unlink_stays_charged_until_cleanup ... '
        'unlink=ColdIo retained=16384 retry=D files=[]',
        'ok',
        'test transaction::spill::tests::l4::later_read_failure_and_cancel_do_not_install_a_prefix ... '
        'later status=Rejected(Failure { fault: Storage(ColdCorrupt), step: 1, object: None, '
        'disposition: Aborted }) stats=HistoryStats { hot_undo: 0, hot_redo: 0, cold_undo: 0, '
        'cold_redo: 0, failed: 1, cold_failed: 1, last: Recovery { attempted: 3, verified: 1 } } '
        'root=same installed=0',
        'cancel status=Rejected(Failure { fault: Cancelled, step: 1, object: None, disposition: Aborted'
        ' }) stats=HistoryStats { hot_undo: 0, hot_redo: 0, cold_undo: 0, cold_redo: 0, failed: 2, '
        'cold_failed: 2, last: Recovery { attempted: 3, verified: 3 } } root=same installed=0',
        'retry=Recovery { attempted: 3, verified: 3 } disk=D files=[]',
        'ok',
        'test transaction::spill::tests::l4::mixed_reads_have_stable_priority_and_no_partial_install '
        '... mixed=12 cold_corrupt attempts=3 verified=1 root=same retry=Recovery { attempted: 3, '
        'verified: 3 }',
        'ok',
        'test transaction::spill::tests::l4::partial_enospc_collision_validation_and_stale_completion '
        '... injection=ENOSPC error=ColdIo root=same files=[] disk=D',
        'injection=collision error=ColdIo root=same files=[collision] disk=D',
        'injection=checksum error=ColdCorrupt root=same files=[] disk=D',
        'cancelled_at=8192 held=D replacement=verified last_drop=D files=[]',
        'ok',
        'test transaction::spill::tests::l4::quota_rejection_preserves_redo_and_refunds_whole_plan ... '
        'required=32768 refused=ColdQuota root=same undo=1 redo=1 disk=D files=[]',
        'ok',
        'test transaction::spill::tests::l4::renamed_block_survives_later_exchange_failure ... second '
        'exchange failed charged=D reread=2x2 retry=D files=[]',
        'ok',
    ]
    require(body.split('\n') == expected, 'L4 case outcomes')
    return dict(quota=QUOTA, quota_seconds=elapsed)


def check_protocol(tests, outer_ns=None):
    lines = tests.split('\n')
    names = [
        'test_bad_json_and_unbound_run',
        'test_corrupt_witness_even_with_correct_receipt',
        'test_each_a3_parameter',
        'test_every_group_cli',
        'test_every_required_item_and_first_error',
        'test_expected_is_not_oracle',
        'test_expected_refusals_are_successful_observations',
        'test_manifest_inventory_and_references',
        'test_race_invalid_change',
        'test_race_outside_read_set',
        'test_race_prefix_and_preserved_member',
        'test_race_targets_first_read_and_live_root',
        'test_race_version_checks',
        'test_schema_and_plan_agree',
    ]
    expected = [f'{name} (test_judge.Contract.{name}) ... ok' for name in names]
    require(len(lines) == 20 and lines[:16] == expected+['', '-'*70]
            and lines[17:] == ['', 'OK', ''], 'protocol test identities and results')
    prefix = 'Ran 14 tests in '
    require(lines[16].startswith(prefix) and lines[16].endswith('s'), 'protocol count')
    return rounded_clock(lines[16][len(prefix):-1], 3, outer_ns=outer_ns)


def check_inventory(text, manifest):
    expected = [name+' OK' for name in sorted(manifest['cases'])]
    expected += [' '.join((Path(x['path']).name, x['stage'], x['reason'])) for x in manifest['negative']]
    require(text.split('\n') == expected+['42 inputs verified', ''], 'M0 verifier cases')


def check_judge(judge, protocol):
    plan = exact_json((protocol/'plan.json').read_bytes())
    cases, groups = [], {}
    for item in plan['cases']:
        result = item['expected']
        kind = 'negative' if 'error' in result else 'positive'
        group = item['id'].split('.')[0]
        groups.setdefault(group, Counter())[kind] += 1
        cases.append(dict(id=item['id'], kind=kind, outcome=result.get('error', {}).get('code', result['scene'])))
    expected = dict(schema='energon.a4.verdict/1', scope='contract', verdict='pass', groups=groups,
                    cases=cases, plan_sha256=file_sha(protocol/'plan.json'), a3=plan['a3'],
                    run_sha256=file_sha(protocol/'example.json'), inputs_checked=42)
    require(len(cases) == 57 and len(groups) == 9 and judge == expected and stamp(judge) == JUDGE,
            'judge case outcomes')


def check_gpu_report(result):
    stable = dict(result, independent=result['independent'].copy())
    require(all(0 < t < math.inf for t in (stable.pop('seconds'), stable['independent'].pop('seconds'))),
            'G04 times')
    codec = stable['codec']
    require([codec[k] for k in ('magic', 'version', 'rows', 'degree', 'fraction', 'flags', 'padding')]
            == ['NGSP', 2, 800000, 3, 12, 0, 0] and codec['inflated'] == 16+64*codec['rows']
            and codec['bytes'] == 51203944 and result['ply_bytes'] == 236001478
            and result['ratio'] == codec['bytes']/result['ply_bytes'] <= .3, 'G04 sizes')
    require(set(codec['maxima']) == set(codec['limits']) and all(
        0 <= codec['maxima'][k] <= v < math.inf for k, v in codec['limits'].items()), 'SPZ limits')
    errors = [check_scores(view, actual) for view, actual in zip(
        result['views'], result['independent']['views'], strict=True)]
    require(result['independent']['max_abs_error'] == {
        m: max(x for row in errors for k, x in row.items() if k.endswith('_'+m))
        for m in ('psnr', 'ssim')}, 'G04 score differences')
    require(stamp(stable) == '48c3845244eb5dccdf08129ac9c7564b2e9faf66710a55610e99d2a2402954f3',
            'G04 scores, frames and SPZ quantization')


def check_record(record, expected):
    require(stamp(record) == expected, 'M0 archived session')


def route_metrics(record):
    return dict(ms=record['elapsed_ms'], rss_kib=record['peak_rss_kib'],
                tree_kib=record['sampled_tree_peak_kib'], upload=record['readback'].get('upload_bytes', 0))


def regression(corpus):
    # Exercise each H2 plan and its original independent readback on every route.
    # Keep full wire transcripts. No Node tokenizer or PV9 cost measurement.
    (WORK/'prepared').mkdir()
    summary, tools, instances = {}, None, set()
    proofs = {}
    sessions = []
    with gzip.open(OUT/'m0.jsonl.gz', 'wt') as stream:
        for name in sorted(M0.MANIFEST['cases'], key=lambda k: (not k.startswith('X02'), k)):
            asset = M0.prepare_asset(name, corpus, WORK)
            for mode in M0.MODES[name[:3]]:
                key = name+'/'+mode
                print(key, flush=True)
                runs = summary[key] = {}
                proof = None
                for route in M0.ROUTES:
                    binary = BIN/('energon' if route.startswith('cli') else 'energon-mcp')
                    calls = M0.requests(name, asset, mode, route)
                    with tempfile.TemporaryDirectory(dir=WORK) as tmp:
                        sample = M0.measure_session(binary, route, calls, Path(tmp))
                        check_wire(sample, calls, route)
                        checked = M0.check_run(name, mode, sample, Path(tmp), corpus)
                        raw = M0.definitions(sample, route)
                        if tools is None:
                            tools = raw
                        comparable = checked.copy()
                        if name.startswith('X02'):
                            # The PNG embeds a process-specific instance in iTXt. Check it
                            # separately, retaining the original file digest in the transcript.
                            data = Path(sample['receipts'][-1]['path']).read_bytes()
                            meta, rgba = M0.decode_png(data)
                            instance = meta.pop('instance')
                            require(re.fullmatch('[0-9a-f]{32}', instance) and instance not in instances
                                    and comparable.pop('png_sha256') == digest(data)
                                    and checked['rgba_sha256'] == digest(rgba), 'render identity')
                            instances.add(instance)
                            checked.update(instance=instance, metadata=meta)
                            comparable.update(metadata=meta)
                        rows = sample['receipts'].copy()
                        if name.startswith('X02'):
                            rows[-1] = dict(rows[-1], path='render.png')
                        else:
                            if name.startswith('M03'):
                                check_cut(rows[1])
                            target = Path(tmp)/('export.obj' if name.startswith('M03') else 'export.ply')
                            checked['file_sha'] = comparable['file_sha'] = file_sha(target)
                        fingerprint = stamp([rows, comparable])
                        require(proofs.setdefault(key, fingerprint) == fingerprint, 'M0 receipts '+route)
                        if proof is None:
                            proof = comparable
                        require(tools == raw and proof == comparable, ('four routes', key, route))
                        record = dict(case=key, route=route, readback=checked, **sample)
                        sessions.append(stamp(record))
                        print(json.dumps(record, allow_nan=False), file=stream)
                        runs[route] = route_metrics(record)
    require(len(summary) == 35 and len(instances) == 40
            and all(len(v) == 4 for v in summary.values()), 'M0 coverage')
    for family, expected in M0_PROOFS.items():
        require(stamp({k: v for k, v in proofs.items() if k.startswith(family)}) == expected,
                family+' M0 receipts and files')
    CAPTURES[OUT/'m0.jsonl.gz'] = file_sha(OUT/'m0.jsonl.gz')
    with gzip.open(OUT/'m0.jsonl.gz') as stream:
        for line, expected in zip(stream, sessions, strict=True):
            check_record(exact_json(line), expected)
    return summary


def run(corpus, generate):
    home = ROOT/'benchmarks/m0'
    if generate:
        require(execute('generate', [*PY, home/'generate.py', corpus]) == '', 'M0 generator output')
    report = dict(M0=frozen(corpus), metrics=METRICS, baseline=BASE,
                  history_sha=file_sha(ROOT/'tools/test_cold_history.py'),
                  script_sha=digest(Path(__file__).read_bytes()))
    report['environment'] = {key: subprocess.check_output(command, text=True, cwd=ROOT).strip()
                             for key, command in [('rustc', ['rustc', '-V']), ('cargo', ['cargo', '-V']),
                                                  ('python', [sys.executable, '-V']), ('os', ['sw_vers']),
                                                  ('cpu', ['sysctl', '-n', 'machdep.cpu.brand_string']),
                                                  ('memory', ['sysctl', '-n', 'hw.memsize'])]}
    execute('build', ['cargo', 'build', *CARGO, '--release', '--workspace', '--bins', '--examples'])
    generator = module(ROOT/'tools/generate_m02.py')
    pictures = [generator.checker(color) for color in COLORS]
    rgb = [pixels(data, i) for i, data in enumerate(pictures)]
    report['png'] = list(map(digest, pictures))
    one = m01(pictures)
    require(digest(one) == 'dc4533dd40b5927d375ead06bee463df58b436fd8bacc522153470f35ed74d26', 'M01 fixture')
    report['M01'] = mesh_run('M01', one, pictures, rgb)
    report['strict'] = strict_controls()
    report['mapping'] = mappings()
    report['history'] = history()
    report['G04'] = gpu()
    report['delivery_controls'] = delivery_controls()
    dump(OUT/'partial.json', report)
    two = m02(generator)
    require(digest(two) == '8c91bea650ff3c13c44d69694ad83a54907f7974f821a2bdce9e253a4f1ff1c8', 'M02 fixture')
    (WORK/'qem.glb').write_bytes(two)
    oracle = WORK/'corners'
    report['QEM'] = topology('M02', WORK/'qem.glb', ENERGON_L5_CORNERS=str(oracle))
    report['M02'] = mesh_run('M02', two, pictures, rgb, oracle)
    report['swap'] = island_control(WORK/'M02', pictures)
    report['M03'] = {f'M03-{i}': topology(f'M03-{i}', corpus/f'M03-{i}.obj') for i in range(1, 6)}
    dump(OUT/'partial.json', report)
    report['deliveries'] = check_deliveries()
    report['routes'] = regression(corpus)
    require(report['deliveries'] == check_deliveries(), 'late delivery change')
    for path, sha in CAPTURES.items():
        require(file_sha(path) == sha, 'changed subprocess log '+path.name)
    check_history_report(report['history'])
    check_gpu_report(report['G04'])
    report['gpu_summary'] = gpu_envelope(report['G04'])
    check_observations(report, OUT)
    dump(WORK/'observed.json', report)
    report['delivery_controls'].update(run_faults(CROSS_FAULTS))
    draft = WORK/'validated.json'
    dump(draft, report)
    require(stamp(exact_json(draft.read_bytes())) == stamp(report), 'results readback')
    draft.replace(OUT/'results.json')
    (OUT/'partial.json').unlink()


def main():
    global ROOT, OUT, WORK, M0, BIN, METRICS, COMMANDS, CAPTURES
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--repo', type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument('--out', type=Path, required=True, help='new or empty directory outside repo')
    parser.add_argument('--corpus', type=Path, help='existing verified 42-file corpus, read only')
    args = parser.parse_args()
    ROOT, OUT = args.repo.resolve(strict=True), args.out.resolve()
    require(sys.platform == 'darwin' and sys.byteorder == 'little', 'Metal and Darwin wait4 required')
    require(not OUT.is_relative_to(ROOT), 'external --out required')
    corpus = args.corpus.resolve(strict=True) if args.corpus else None
    if corpus:
        require(corpus.is_dir() and not any(p.is_relative_to(q) for p, q in
                [(corpus, ROOT), (OUT, corpus), (corpus, OUT)]), 'external --corpus required')
    OUT.mkdir(parents=True, exist_ok=True)
    require(not any(OUT.iterdir()), 'output must be empty')
    for key in list(os.environ):
        if key.startswith('ENERGON_') or key in ['PYTHONOPTIMIZE', 'PYTHONPATH', 'CARGO_BUILD_TARGET']:
            del os.environ[key]
    METRICS, CAPTURES = {}, {}
    with tempfile.TemporaryDirectory(dir=OUT, prefix='scratch-') as scratch, \
            (OUT/'commands.jsonl').open('x') as COMMANDS:
        WORK = Path(scratch)
        BIN = WORK/'target/release'
        os.environ.update(CARGO_TARGET_DIR=str(WORK/'target'), TMPDIR=scratch,
                          PYTHONDONTWRITEBYTECODE='1', LC_ALL='C')
        tempfile.tempdir = scratch
        M0 = module(ROOT/'benchmarks/m0/replay_m0_h2.py')
        run(corpus or WORK/'corpus', corpus is None)
    print('PASS', OUT/'results.json')


if __name__ == '__main__':
    main()
