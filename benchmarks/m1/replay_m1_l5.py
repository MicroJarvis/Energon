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
BASE = '9606823b8afe1d6247d2963f247c61cb42e2652f'
PY = [sys.executable, '-B']
CARGO = ['--locked', '--offline']
COLORS = [(128, 32, 8), (8, 32, 128)]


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
                for ref in args:
                    i, j, k = map(int, ref.split('/'))
                    require(min(i, j, k) > 0, 'OBJ index')
                    face.append((*tables['v'][3*i-3:3*i], *tables['vt'][2*j-2:2*j],
                                 *tables['vn'][3*k-3:3*k], mat))
                yield face


def aligned(a, b):
    require(a[:3] == b[:3] and a[-1] == b[-1], 'position/material')
    require(a[3:5] == b[3:5], 'island UV')
    require(math.dist(a[5:8], b[5:8]) <= 2e-7, 'normal')


def validate_mesh(path, pictures, rgb, oracle=None):
    glb = glb_faces((path/'out.glb').read_bytes(), pictures)
    obj = obj_faces(path/'pkg', pictures)
    expected = struct.iter_unpack('<8fI', oracle.read_bytes()) if oracle else None
    counts, hits = Counter(), Counter()
    total = 0
    max_normal = 0.
    for face, other in zip(glb, obj, strict=True):
        total += 1
        if not oracle and total > 299998:
            layer, half = divmod(total-299999, 2)
            require(tuple(point[:3] for point in face) == patch_vertices(layer)[half],
                    'GLB/OBJ patch geometry')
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
    return dict(faces=total, materials=counts, corners=3*total, texels=hits,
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
    with log.open('wb') as capture, tempfile.TemporaryFile() as source:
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
                elapsed = (time.monotonic_ns()-start)/1e6
            finally:
                done.set()
                probe.join()
    METRICS[label] = dict(elapsed_ms=elapsed, tree_kib=peak, wait4_bytes=usage.ru_maxrss)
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
    rows = [json.loads(line) for line in lines]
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
            require(type(row['scene_rev']) is int and row['scene_rev'] == args['scene_rev'],
                    'output scene_rev')
            M0.check_output(row)
            require(row['file'] == 'published' and row['at'] == args['at']
                    and row['path'] == args['q']['path'] and row['verify'] == args['q']['verify'], row)
        elif call['tool'] == 'eval':
            if args['key'] == 'load':
                require(row['scene'] == 'unchanged' and row['changed'] == 0, row)
            else:
                rev = args['p'][0]['args'][1]
                require(row['scene'] == 'committed' and row['changed'] > 0
                        and row['rev'] == rev and row['tx'] == f't{rev}'
                        and row['revisions'] == {'m1': rev+1}, row)
        elif 'topic' in args:
            require(row['topic'] == args['topic'], row)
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
    for r in (wall, distance):
        require(r['quality'] == 'sampled' and r['bounds'] is None and r['src'] == 'm1@3', r)
    w = wall['value']
    require(w['hits'] == w['rays'] == 4 and w['open'] == 300000
            and w['minimum']['distance_m'] == 1/3, w)
    d = distance['value']
    require(d['reference'] == 'm1@1', d)
    for key, n in [('a_to_b', 299999), ('b_to_a', 300004), ('symmetric', 600003)]:
        v = d[key]
        s = v['statistics']
        require(v['samples'] == n and v['uncovered'] == 0 and s['p95_m'] == 0
                and 0 <= s['rms_m'] <= s['max_m'] and
                abs(s['max_m']-(0 if key == 'a_to_b' else 1/768)) < 1e-12, v)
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
    for row, (arity, a, b, c) in enumerate(faces):
        require(arity == 3 and 0 <= a < n and 0 <= b < n and 0 <= c < n, 'PLY face index')
        if row >= 299998:
            layer, half = divmod(row-299998, 2)
            xyz = tuple(struct.unpack_from('<fff', payload, 12*i) for i in (a, b, c))
            require(xyz == patch_vertices(layer)[half], 'PLY patch geometry')
    return dict(vertices=n, max_drift=0, payload_sha=digest(payload))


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
    if oracle:
        result['controls'] = mesh_controls(path)
    else:
        result['ply'] = ply_repair(blob)
        for key in ('boundaries', 'steps', 'changed'):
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


def topology(name, asset, **env):
    log = execute(name, [BIN/'examples/topology_evidence', asset], **env)
    d = number(log, 'D=')
    result = dict(D=d)
    for direction in ['AB', 'BA', 'pool']:
        line, = [s for s in log.splitlines() if s.startswith(direction+' Coverage')]
        dist, uv = line.split(' Observations ')
        r = dict(samples=int(number(dist, 'samples: ')), maximum=number(dist, 'distance_m: '),
                 rms=number(dist, 'rms_m: '), p95=number(dist, 'p95_m: '), uv95=number(uv, 'p95: '))
        r['pct'] = 100*r['p95']/d
        require(r['samples'] > 0 and r['samples'] == number(dist, 'live: ') == number(uv, 'samples: ')
                == number(uv, 'live: ') and number(uv, 'missing: ') == number(uv, 'ambiguous: ') == 0
                and 0 <= r['pct'] <= .15 and 0 <= r['uv95'] <= 1 and 0 <= r['rms'] <= r['maximum'], r)
        result[direction] = r
    require('self_intersections: Measured(0)' in log and 'non_manifold_edges: 0' in log
            and 'non_manifold_vertices: []' in log and 'inconsistent_winding_edges: 0' in log, name)
    if name == 'M02':
        controls = log.split('M02 control ')
        require(len(controls) == 3 and 'input=1000000 output=250000' in log and 'marked: 1500' in log
                and 'uv_flips=0' in log and 'target=1 reachable=' in log and 'conflict=true' in log, name)
        result.update(offset_m=number(controls[1], 'p95_m: '), offset_uv=number(controls[2], 'p95: '),
                      simplify_ms=number(log, 'simplify_ns=')/1e6)
        require(result['offset_m'] > .0015*d and result['offset_uv'] > 1, 'offset controls')
    else:
        good, total = map(int, re.search(r'exterior=6000 strict=(\d+)/(\d+)', log).groups())
        result.update(good=good, total=total, ratio=good/total, drift=number(log, 'drift_pct='),
                      clip_ms=number(log, 'clip_ns=')/1e6, remesh_ms=number(log, 'clip_remesh_ns=')/1e6)
        require(name+' h=' in log and 0.9 <= good/total <= 1 and 0 <= result['drift'] <= .05, result)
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
            require(math.isfinite(actual) and actual >= floor, f"{view['view']} {key} pixels")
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


def inject_fault(case, out, work, repo):
    # Only touch private copies. An unguarded validator exception must reach
    # the subprocess exit, exactly as it would in a normal replay.
    out, work = Path(out), Path(work)
    if case == 'black':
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
    elif case == 'index':
        raw = bytearray((work/'out.ply').read_bytes())
        start = raw.index(b'end_header\n') + len(b'end_header\n')
        n = 151357
        points = set(struct.iter_unpack('<fff', raw[start:start+12*n]))
        check_ply(raw, points)
        struct.pack_into('<i', raw, start+12*n+1, n)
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
        panel_checks(rows)


def delivery_controls():
    faults = dict(count='M01 changed sum', scene='M01 scene_rev', source='M01 corner geometry',
                  index='PLY face index', black='nz spz_psnr pixels')
    exits = {}
    for case, message in faults.items():
        cmd = [*PY, '-c', 'import runpy,sys; runpy.run_path(sys.argv[1])["inject_fault"](*sys.argv[2:])',
               Path(__file__).resolve(), case, OUT, WORK, ROOT]
        proc = subprocess.run(cmd, cwd=WORK, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        (OUT/f'fault-{case}.log').write_text(proc.stdout)
        require(proc.returncode == 1 and proc.stdout.rstrip().endswith('ValueError: '+message),
                (case, proc.returncode, proc.stdout))
        exits[case] = dict(exit=proc.returncode, error=message)
    return exits


def gpu():
    path = WORK/'g04'
    log = rust_test('G04', 'energon-gpu', 'pruning', ENERGON_L5='1', ENERGON_L2_EVIDENCE_DIR=str(path))
    require('9 passed; 0 failed; 0 ignored' in log and
            'small_batch_rejects_nine_active_rows_without_touching_history ... ok' in log
            and 'high_detail_stops_before_holdout_and_preserves_redo ... ok' in log, 'G04 negatives')
    src = path/'source.ply'
    require(digest(src.read_bytes()) == '0f12030444a189b240f88746ff50381487a7ed6fe27c46e07e7b8d039fe27fc2',
            'G04 fixture')
    for name in ['views.csv', 'cameras.json', 'rotated.json']:
        shutil.copyfile(path/name, OUT/name)
    cameras, rotated = [json.loads((path/f).read_text()) for f in ('cameras.json', 'rotated.json')]
    train = cameras['statistical']
    held = cameras['holdout']
    ids = ['px', 'nx', 'py', 'ny', 'pz', 'nz']
    require(len(train) == 8 and train == rotated['statistical']
            and [x['id'] for x in held] == ids and len(rotated['holdout']) == 6
            and all(a['camera'] != b['camera'] for a, b in zip(held, rotated['holdout'])), cameras)
    batches = re.findall(r'removed: (\d+), statistical_view: "(\w+)", pruning: Quality '
                         r'\{ psnr_db: ([0-9.]+), ssim: ([0-9.]+)', log)
    require([int(x[0]) for x in batches] == [100000, 200000] and all(
        name in [v['id'] for v in train] and float(p) >= 32 and float(s) >= .97
        for _, name, p, s in batches), batches)
    audit = re.findall(r'rotated (\w+) ([0-9.]+) ([0-9.]+)', log)
    require([x[0] for x in audit] == ids and all(float(p) >= 32 and .97 <= float(s) <= 1
                                                for _, p, s in audit), audit)
    views = list(csv.DictReader((path/'views.csv').read_text().splitlines()))
    require([v['view'] for v in views] == ids, views)
    require(all(v['backend'] == 'Metal' for v in views), 'G04 backend')
    frames = {}
    for view_id, stage, count, refs, upload in re.findall(r'frame (\w+) (\w+) (\d+) (\d+) (\d+)', log):
        count, refs, upload = map(int, (count, refs, upload))
        require(view_id+'-'+stage not in frames and count == (1000000 if stage == 'original' else 800000)
                and upload == count*64+80+4*(48*48+1+refs), 'GPU frame')
        # Gaussian compute project: input + ellipse + bounds + staging + uniform.
        # Blend: ellipses + indices + output + staging + uniform, excluding driver caches.
        buffers = max(count*(64+48+16+16)+80, 48*count+upload-count*64+2*768*768*12)
        frames[view_id+'-'+stage] = dict(upload=upload, buffers=buffers, refs=refs)
    require(set(frames) == {i+'-'+s for i in ids for s in STAGES}, 'frames')
    independent = verify_frames(path, views, frames)
    codec = spz(path)
    size = src.stat().st_size
    require(codec['bytes']*10 <= size*3 and codec['rows'] <= 800000, codec)
    return dict(views=views, independent=independent, batches=batches, rotated=audit, frames=frames,
                seconds=number(log, 'prune elapsed '), codec=codec, ply_bytes=size,
                source_sha=digest(src.read_bytes()), ratio=codec['bytes']/size)


def history():
    log = rust_test('L3', 'energon-domain', 'unique_page_spill',
                    'async_thousand_gaussian_edits_with_visibility_undo_redo')
    require('1 passed; 0 failed; 0 ignored' in log and 'files=[]' in log
            and 'unique_history_pages=10000' in log and 'commits=1000 hide=100 show=100' in log, 'L3')
    latency = {}
    for redo, kind, n, p95, high in re.findall(
            r'latency redo=(\w+) (\w+) n=(\d+) p95_ns=(\d+) max_ns=(\d+)', log):
        latency[kind+('_redo' if redo == 'true' else '_undo')] = dict(
            n=int(n), p95_ms=int(p95)/1e6, max_ms=int(high)/1e6)
    require(len(latency) == 4 and all(latency['hot_'+k]['n']+latency['cold_'+k]['n'] == 1000
                                      for k in ['undo', 'redo']), latency)
    quota = rust_test('L4', 'energon-core', None, 'l4_', '::l4::', 'async_exact_watermark',
                      'async_failures_retain_retry')
    for token in ('ceiling=DiskUsage { limit: 2147483648, reserved: 0, live: 0, peak: 2147483648',
                  'required=32768 refused=ColdQuota root=same undo=1 redo=1',
                  'peak_with_reservations: 201326592', 'partial_enospc', 'failed_unlink',
                  'cached=Some(ColdCorrupt) unlink=Some(ColdIo)', '12 passed; 0 failed; 0 ignored'):
        require(token in quota, token)
    cold = execute('cold', [*PY, ROOT/'tools/test_cold_history.py', BIN, OUT/'cold'])
    routes = [json.loads(s) for s in cold.splitlines()]
    require(len(routes) == 4 and all(not x['files_after_exit'] and x['final']['cold_failed'] == 3
                                     and x['restored']['verified_pages'] == 1 for x in routes), 'cold')
    eof = [json.loads(line) for line in
           execute('eof', [*PY, ROOT/'tools/test_cold_eof.py', BIN]).splitlines()]
    require(len(eof) == 8 and all(x['exit'] == 1 if x['mode'] in ('blocked', 'broken_multi')
                                  else x['exit'] == 0 and not x['remaining'] for x in eof), 'EOF')
    return dict(latency=latency, eof=eof, cold_files=number(log, 'cold_files='),
                peak=max(map(int, re.findall(r'peak_with_reservations: (\d+)', log))),
                quota=number(quota, 'limit: '), routes=routes)


def mappings():
    out = OUT/'mapping'
    log = execute('mapping', [*PY, ROOT/'tools/check_topology.py', BIN, out])
    matrix = json.loads((out/'matrix.json').read_text())
    negative = Counter(x[0] for x in matrix if x[5] == 'ambiguous_mapping')
    require(all(negative[key] for key in ('weld', 'fan', 'delete', 'split', 'clip', 'qem'))
            and log.count(f'{len(matrix)} cases') == 4 and
            any(x[0] == 'split' and x[3:6] == [[3, 2], [5, 4], 'ok'] for x in matrix), negative)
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
    require('42 inputs verified' in execute('verify', [*PY, home/'verify.py', corpus]), 'verification')
    judge = json.loads(execute('judge', [*PY, 'judge.py', 'example.json', '--inputs', corpus], protocol))
    require(judge['verdict'] == 'pass' and judge['inputs_checked'] == 42 and len(judge['cases']) == 57,
            'judge')
    tests = execute('protocol', [*PY, '-m', 'unittest', '-v'], protocol)
    require('Ran 14 tests' in tests and tests.rstrip().endswith('OK'), 'protocol tests')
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
    return dict(inputs=len(entries), protocol_tests=14, cases=Counter(c['kind'] for c in judge['cases']),
                controls=controls)


def regression(corpus):
    # Exercise each H2 plan and its original independent readback on every route.
    # Keep full wire transcripts. No Node tokenizer or PV9 cost measurement.
    (WORK/'prepared').mkdir()
    summary, tools, instances = {}, None, set()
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
                        if proof is None:
                            proof = comparable
                        require(tools == raw and proof == comparable, ('four routes', key, route))
                        print(json.dumps(dict(case=key, route=route, readback=checked, **sample),
                                         allow_nan=False), file=stream)
                        runs[route] = dict(ms=sample['elapsed_ms'], rss_kib=sample['peak_rss_kib'],
                                           tree_kib=sample['sampled_tree_peak_kib'],
                                           upload=checked.get('upload_bytes', 0))
    require(len(summary) == 35 and len(instances) == 40
            and all(len(v) == 4 for v in summary.values()), 'M0 coverage')
    return summary


def run(corpus, generate):
    home = ROOT/'benchmarks/m0'
    if generate:
        execute('generate', [*PY, home/'generate.py', corpus])
    report = dict(M0=frozen(corpus), metrics=METRICS, baseline=BASE,
                  script_sha=digest(Path(__file__).read_bytes()))
    report['environment'] = {key: subprocess.check_output(command, text=True, cwd=ROOT).strip()
                             for key, command in [('rustc', ['rustc', '-V']), ('cargo', ['cargo', '-V']),
                                                  ('python', [sys.executable, '-V']), ('os', ['sw_vers']),
                                                  ('cpu', ['sysctl', '-n', 'machdep.cpu.brand_string']),
                                                  ('memory', ['sysctl', '-n', 'hw.memsize'])]}
    execute('build', ['cargo', 'build', *CARGO, '--release', '--workspace', '--bins', '--examples'])
    report['strict'] = strict_controls()
    report['mapping'] = mappings()
    report['history'] = history()
    report['G04'] = gpu()
    dump(OUT/'partial.json', report)
    generator = module(ROOT/'tools/generate_m02.py')
    pictures = [generator.checker(color) for color in COLORS]
    rgb = [pixels(data, i) for i, data in enumerate(pictures)]
    report['png'] = list(map(digest, pictures))
    one = m01(pictures)
    require(digest(one) == 'dc4533dd40b5927d375ead06bee463df58b436fd8bacc522153470f35ed74d26', 'M01 fixture')
    report['M01'] = mesh_run('M01', one, pictures, rgb)
    report['delivery_controls'] = delivery_controls()
    two = m02(generator)
    require(digest(two) == '8c91bea650ff3c13c44d69694ad83a54907f7974f821a2bdce9e253a4f1ff1c8', 'M02 fixture')
    (WORK/'qem.glb').write_bytes(two)
    oracle = WORK/'corners'
    report['QEM'] = topology('M02', WORK/'qem.glb', ENERGON_L5_CORNERS=str(oracle))
    report['M02'] = mesh_run('M02', two, pictures, rgb, oracle)
    report['swap'] = island_control(WORK/'M02', pictures)
    report['M03'] = {f'M03-{i}': topology(f'M03-{i}', corpus/f'M03-{i}.obj') for i in range(1, 6)}
    dump(OUT/'partial.json', report)
    report['routes'] = regression(corpus)
    dump(OUT/'results.json', report)
    (OUT/'partial.json').unlink()


def main():
    global ROOT, OUT, WORK, M0, BIN, METRICS, COMMANDS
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
    METRICS = {}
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
