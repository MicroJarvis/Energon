#!/usr/bin/env python3
"""Offline M0-H2 replay. Requires the local gpt-tokenizer install and a GPU."""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from hashlib import sha256
import json
import math
import os
from pathlib import Path
import struct
import subprocess
import sys
import shutil
import threading
import time
import zlib

ROOT = Path(__file__).resolve().parents[2]
TOKENIZER = Path(os.environ.get('GPT_TOKENIZER_DIR',
    '/opt/homebrew/lib/node_modules/@steipete/oracle/node_modules/gpt-tokenizer')).resolve()
ENCODINGS = ('o200k_base', 'cl100k_base')
ROUTES = ('cli-json', 'cli-pipe', 'mcp-json', 'mcp-pipe')
MODES = {'G01': ['cleanup'], 'G02': ['hard', 'soft_clip'], 'G03': ['tint'],
         'M03': ['clip'], 'X02': ['flat', 'shaded']}
HEALTH = {'topic': 'mesh.health', 'id': 'm1'}


def require(condition, detail):
    if not condition:
        raise ValueError(detail)


def compact(value):
    return json.dumps(value, separators=(',', ':'), allow_nan=False)


def run(*command):
    print('+', *command, flush=True)
    subprocess.run(command, cwd=ROOT, check=True)


def prepare(corpus, out):
    corpus.mkdir(parents=True, exist_ok=True)
    if not any(corpus.iterdir()):
        run(sys.executable, '-B', 'benchmarks/m0/generate.py', corpus)
    # A partial or substituted existing corpus must fail, never be repaired.
    run(sys.executable, '-B', 'benchmarks/m0/verify.py', corpus)
    run('cargo', 'build', '--offline', '--locked', '--workspace', '--release', '--bins')
    (out / 'prepared').mkdir()


def prepare_asset(name: str, corpus: Path, out: Path) -> Path:
    source = corpus / MANIFEST["cases"][name]["files"][0]["path"]
    if not name.startswith("G02-"):
        return source
    prepared = out / "prepared" / source.name
    prepared.parent.mkdir(parents=True, exist_ok=True)
    frame = MANIFEST["frames"]["room"]
    header, payload = source.read_bytes().split(b"end_header\n", 1)
    comments = [
        "comment energon.frame.v1",
        f"comment energon.unit {frame['unit']}",
        f"comment energon.up {frame['up']}",
    ]
    for key in ("source_to_canonical", "canonical_to_source"):
        values = " ".join(str(v) for row in frame[key] for v in row)
        comments.append(f"comment energon.{key} {values}")
    comments.append("comment energon.origin_shift 0 0 0")
    prepared.write_bytes(header + ("\n".join(comments) + "\nend_header\n").encode() + payload)
    return prepared


def requests(name, asset, mode, route):
    family = name[:3]
    labels = MANIFEST['cases'][name]['labels']
    calls = [('inspect', {'topic': 'core'})]

    def plan(key, *steps):
        if route.endswith('json'):
            payload = [{'op': op, 'args': args} for op, *args in steps]
        else:
            payload = '|'.join(op + '(' + compact(args)[1:-1] + ')' for op, *args in steps)
        calls.append(('eval', {'key': key, 'p': payload}))

    path = str(asset)
    if family == 'G01':
        plan('preview', ('load', path, 'gs', 'world'),
             ('gs.floaters', *labels['protected'], MANIFEST['A4']['G01']['max_removed_fraction']))
        plan('edit', ('on', 'g1', 1), ('use', 's1'), ('assert', 'fraction', '<=', 0.05),
             ('delete',))
    elif family == 'G02':
        # Read the room transform in the prepared header without a world override.
        box = labels['box_m']
        op = ('crop_world_box', *box) if mode == 'hard' else ('gs.soft_clip', *box, 3, 0.000001)
        plan('edit', ('load', path, 'gs'), op)
    elif family == 'G03':
        gains = MANIFEST['A4']['G03']
        plan('edit', ('load', path, 'gs', 'world'),
             ('tint', '-1m', '1m', gains['linear_red_gain'], gains['alpha_gain']))
    elif family == 'M03':
        plan('edit', ('load', path, 'mesh'), ('mesh.clip_box', *labels['box_m']))
    else:
        plan('load', ('load', str(asset.with_name(name + '-mesh.ply')), 'mesh'),
             ('load', str(asset.with_name(name + '.ply')), 'gs', 'world'))
        calls.append(('output', dict(key='render', kind='render', at={'m1': 1, 'g1': 1},
                     q=dict(mode=mode, tile=384, views=[v['id'] for v in RIG['views']]))))
    if family != 'X02':
        mesh = family == 'M03'
        target = 'export.obj' if mesh else 'export.ply'
        calls.append(('output', dict(key='publish', kind='export', at={'m1' if mesh else 'g1': 2},
                     q=dict(path=target, verify='mesh-v1' if mesh else 'gs-v1'))))
        if mesh:
            calls.append(('inspect', HEALTH))
    return calls


def wire(route, index, tool, args):
    if route.startswith('mcp'):
        return compact(dict(jsonrpc='2.0', id=index, method='tools/call',
                            params=dict(session='m0-h2', name=tool, arguments=args)))
    return compact(dict(session='m0-h2', tool=tool, args=args))


def unwrap(route, index, line):
    value = json.loads(line)
    if route.startswith('mcp'):
        require(value['id'] == index and value['jsonrpc'] == '2.0', 'RPC envelope')
        result = value['result']
        msg, = result['content']
        value = json.loads(msg['text'])
        require(msg['type'] == 'text' and result['structuredContent'] == value
                and result['isError'] is (not value['ok']), 'MCP content mismatch')
    return value


# Load each named CJS module once. The two dist bundles can alias a default vocabulary.
NODE = """
const encoders = process.argv.slice(1).map(file => require(file));
const probe = encoders.map(t => t.encode('玻璃裁剪与重放'));
if (JSON.stringify(probe[0]) === JSON.stringify(probe[1])) throw Error('aliased vocabularies');
require('readline').createInterface({input: process.stdin}).on('line', line => {
  const texts = JSON.parse(line);
  console.log(JSON.stringify(encoders.map(t => texts.map(s => t.encode(s).length))));
});
"""


def add_payload_metrics(result):
    lines = result['requests'] + result['responses']
    print(compact(lines), file=encoder.stdin, flush=True)
    counts = json.loads(encoder.stdout.readline())
    metrics = {'utf8_bytes': [len(s.encode()) for s in lines], 'utf8_chars': list(map(len, lines))}
    for encoding, values in zip(ENCODINGS, counts, strict=True):
        require(len(values) == len(lines), 'incomplete tokenizer output')
        metrics['tokens_' + encoding] = values
    result['line_metrics'] = metrics
    result.update({key: sum(values) for key, values in metrics.items()})


def definitions(result, route):
    line = result['responses'][0]
    if route.startswith('mcp'):
        line = json.loads(line)['result']['content'][0]['text']
    start = line.index('[', line.index('"tools":'))
    tools, size = json.JSONDecoder().raw_decode(line[start:])
    require([t['name'] for t in tools] == ['inspect', 'eval', 'tx', 'output'], 'tool set')
    return line[start:start+size]


def process_tree_rss_kib(pid: int) -> int:
    try:
        rows = subprocess.check_output(["ps", "-axo", "pid=,ppid=,rss="], text=True).splitlines()
        children: dict[int, list[int]] = {}
        rss: dict[int, int] = {}
        for row in rows:
            values = row.split()
            if len(values) != 3:
                continue
            child, parent, value = map(int, values)
            children.setdefault(parent, []).append(child)
            rss[child] = value
        stack = [pid]
        total = 0
        while stack:
            current = stack.pop()
            total += rss.get(current, 0)
            stack.extend(children.get(current, []))
        return total
    except (OSError, subprocess.CalledProcessError, ValueError):
        return 0


def measure_session(binary, route, calls, work):
    lines = [wire(route, i, *call) for i, call in enumerate(calls, 1)]
    responses, durations = [], []
    done = threading.Event()
    sampled = 0

    def sample():
        nonlocal sampled
        while not done.wait(0.02):
            sampled = max(sampled, process_tree_rss_kib(child.pid))

    start = time.perf_counter_ns()
    with subprocess.Popen([binary], cwd=work, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          encoding='utf-8') as child:
        # Only a GPU render spawns a helper. wait4 covers the endpoint high-water mark.
        monitor = threading.Thread(target=sample) if any(a.get('kind') == 'render' for _, a in calls) else None
        if monitor:
            monitor.start()
        try:
            for line in lines:
                before = time.perf_counter_ns()
                print(line, file=child.stdin, flush=True)
                response = child.stdout.readline()
                end = time.perf_counter_ns()
                require(response.endswith(chr(10)), f'missing response to {line}')
                responses.append(response[:-1])
                durations.append((end-before)/1e6)
            child.stdin.close()
            require(not child.stdout.read(), 'unsolicited response')
            _, status, usage = os.wait4(child.pid, 0)
            child.returncode = os.waitstatus_to_exitcode(status)
            require(child.returncode == 0, f'{binary} exited {child.returncode}')
        finally:
            done.set()
            if monitor:
                monitor.join()
    peak = usage.ru_maxrss / (1024 if sys.platform == 'darwin' else 1)
    result = dict(elapsed_ms=(end-start)/1e6, call_ms=durations, peak_rss_kib=peak,
                  sampled_tree_peak_kib=sampled if monitor else None, requests=lines, responses=responses,
                  receipts=[unwrap(route, i, line) for i, line in enumerate(responses, 1)],
                  rounds=len(lines), tool_calls=len(lines))
    return result


def ply(path, width):
    header, data = path.read_bytes().split(b'end_header' + bytes([10]), 1)
    lines = header.decode('ascii').splitlines()
    require(lines[:2] == ['ply', 'format binary_little_endian 1.0'], path)
    count, = (int(line.split()[2]) for line in lines if line.startswith('element vertex '))
    props = [line for line in lines if line.startswith('property ')]
    require(len(props) == width and len(data) == count * width * 4, path)
    return props, data


def check_soft(expected, payload):
    require(len(payload) == len(expected), 'soft clip length')
    shrunk = 0
    for offset in range(0, len(expected), 56):
        before = expected[offset:offset+56]
        after = payload[offset:offset+56]
        require(before[:28] == after[:28] and before[40:] == after[40:], ('soft column', offset))
        x, y, z = struct.unpack_from('<3f', before)
        # Source axes in cm. Frozen rotations are identity, so the three
        # face distances can be checked directly before axis permutation.
        room = (min(x+200, -x), 100-abs(y), 100-abs(z))
        old = struct.unpack_from('<3f', before, 28)
        new = struct.unpack_from('<3f', after, 28)
        crossing = any(3*math.exp(v) > d+1e-4 for v, d in zip(old, room))
        if crossing:
            require(all(b < a and 3*math.exp(b) <= d+1e-4 for a, b, d in zip(old, new, room)),
                    ('support overflow', offset, room, new))
            shrunk += 1
        else:
            require(before == after, ('interior row', offset))
    require(shrunk == 43052, ('soft clip changed scales', shrunk))
    return shrunk


def check_tint(source, payload, labels):
    lo, hi = labels['glass']
    require(lo == 0 and len(payload) == len(source) == 500000*236, 'G03 length')
    require(payload[hi*236:] == source[hi*236:], 'background bit drift')
    max_red = max_alpha = clamped = checked = 0
    for band in labels['edited']:
        start, stop = band['ids']
        require(start == checked and stop <= hi, 'glass partition')
        for row in range(start, stop):
            offset = row * 236
            a, b = source[offset:offset+236], payload[offset:offset+236]
            require(a[:12] == b[:12] and a[16:204] == b[16:204] and a[208:] == b[208:],
                    ('non-editable column', row))
            dc, logit = struct.unpack_from('<12xf188xf', a)
            new_dc, new_logit = struct.unpack_from('<12xf188xf', b)
            gain = (0.5 + dc/math.sqrt(4*math.pi))*1.1
            alpha = 0.8/(1+math.exp(-logit))
            clamped += int(not 0 <= gain <= 1)
            red_out = 0.5 + new_dc/math.sqrt(4*math.pi)
            alpha_out = 1/(1+math.exp(-new_logit))
            require(math.isfinite(red_out) and math.isfinite(alpha_out) and dc != new_dc
                    and logit != new_logit, ('missing or invalid tint', row))
            max_red = max(max_red, abs(red_out-min(1, max(0, gain))), abs(red_out-band['red']))
            max_alpha = max(max_alpha, abs(alpha_out-alpha), abs(alpha_out-band['alpha']))
            checked += 1
    require(checked == hi and clamped == labels['clamped'] and max(max_alpha, max_red) <= 1e-5,
            ('tint', checked, clamped, max_red, max_alpha))
    return dict(glass=checked, clamped_red=clamped, max_red_error=max_red,
                max_alpha_error=max_alpha, background_and_sh_exact=True)


def check_gaussian(name, mode, original, target):
    labels = MANIFEST['cases'][name]['labels']
    width = 14 if name.startswith('G02') else 59
    fields, source = ply(original, width)
    output_fields, payload = ply(target, width)
    require(fields == output_fields, 'PLY property order')
    if name.startswith('G03'):
        return check_tint(source, payload, labels)
    if name.startswith('G01'):
        lo, hi = labels['noise']
        left, right = labels['protected']
        require(0 <= left < right <= lo and hi == 1000000, 'protected range')
        require(payload == source[:lo*236] and len(payload) == labels['retained']*236,
                'wrong removed IDs or retained attributes')
        return dict(removed_ids=[lo, hi], protected=[left, right], protected_deleted=0,
                    retained=lo, exact_columns=width)
    # Reconstruct ordered physical IDs from the frozen probes and half-open grid ranges.
    x, y, z = [range(*bounds) for bounds in labels['keep_grid_ijk']]
    chunks = [source[i*56:(i+1)*56] for i in labels['keep_probes']]
    for k in z:
        for j in y:
            base = 16 + 10000*k + 100*j
            chunks.append(source[(base+x.start)*56:(base+x.stop)*56])
    expected = b''.join(chunks)
    require(len(expected) == 56 * labels['kept'] == 56 * 300777, 'wrong G02 gold size')
    if mode == 'hard':
        require(payload == expected, 'hard crop changed IDs or bits')
        return dict(retained=len(payload)//56, exact_columns=14, payload_sha256=sha256(payload).hexdigest())
    return dict(retained=len(payload)//56, shrunk=check_soft(expected, payload))


def check_obj(target, labels):
    vertices, areas = [], []
    edges = Counter()
    low, high = labels['box_m']
    with target.open(encoding='ascii') as obj:
        for line in obj:
            if line.startswith('v '):
                point = tuple(map(float, line.split()[1:]))
                require(len(point) == 3 and all(l-1e-6 <= v <= h+1e-6
                        for v, l, h in zip(point, low, high)), ('outside box', point))
                vertices.append(point)
            elif line.startswith('f '):
                i, j, k = (int(s.split('/')[0])-1 for s in line.split()[1:])
                require(min(i, j, k) >= 0, 'invalid face')
                a, b, c = vertices[i], vertices[j], vertices[k]
                u, v, w = (b[n]-a[n] for n in range(3))
                x, y, z = (c[n]-a[n] for n in range(3))
                area = math.hypot(v*z-w*y, w*x-u*z, u*y-v*x)/2
                require(area > 0, 'degenerate triangle')
                areas.append(area)
                for p, q in ((i, j), (j, k), (k, i)):
                    edges[(p, q) if p < q else (q, p)] += 1
    boundary = defaultdict(set)
    for (a, b), count in edges.items():
        require(count <= 2, ('non-manifold edge', a, b))
        if count == 1:
            boundary[a].add(b)
            boundary[b].add(a)
    require(len(boundary) == 4000 and all(len(n) == 2 for n in boundary.values()), 'boundary degree')
    rings = []
    while boundary:
        todo = [next(iter(boundary))]
        plane = vertices[todo[0]][0]
        length = 0
        while todo:
            a = todo.pop()
            if a in boundary:
                require(vertices[a][0] == plane, 'ring crosses cut planes')
                length += 1
                todo.extend(boundary.pop(a))
        rings.append((plane, length))
    area = math.fsum(areas)
    require(sorted(rings) == [(x, 2000) for x in labels['open_rings_x']]
            and len(areas) == 202000 and abs(area/labels['area_m2'] - 1) <= 0.002,
            ('OBJ geometry', area, rings))
    return dict(area_m2=area, rings=rings, boundary_edges=sum(n for _, n in rings),
                non_manifold_edges=0, faces=len(areas))


def decode_png(data):
    require(data[:8] == b"\x89PNG\r\n\x1a\n", 'PNG integrity')
    offset, chunks = 8, {}
    while offset < len(data):
        n, tag = struct.unpack_from(">I4s", data, offset)
        payload = data[offset+8:offset+8+n]
        crc, = struct.unpack_from(">I", data, offset+8+n)
        require(crc == zlib.crc32(tag + payload) and tag not in chunks, 'PNG integrity')
        chunks[tag] = payload
        offset += 12+n
    require(offset == len(data) and list(chunks) == [b"IHDR", b"sRGB", b"iTXt", b"IDAT", b"IEND"], 'PNG integrity')
    require(chunks[b"IEND"] == b"" and chunks[b"sRGB"] == b"\0", 'PNG integrity')
    w, h, *mode = struct.unpack(">IIBBBBB", chunks[b"IHDR"])
    require([w, h] == RIG["render"]["png"] == [768, 768] and mode == [8, 6, 0, 0, 0], 'PNG integrity')
    decoder = zlib.decompressobj()
    raw = decoder.decompress(chunks[b"IDAT"]) + decoder.flush()
    require(decoder.eof and not decoder.unused_data and not decoder.unconsumed_tail, 'PNG integrity')
    stride = w * 4 + 1
    require(len(raw) == stride*h and not any(raw[::stride]), 'PNG integrity')
    pixels = b"".join(raw[i+1:i+stride] for i in range(0, len(raw), stride))
    prefix = b'energon.view' + bytes(5)
    require(pixels[3::4] == bytes([255])*768**2 and chunks[b'iTXt'].startswith(prefix), 'PNG metadata')
    return json.loads(chunks[b'iTXt'][len(prefix):]), pixels


def check_render(receipt, labels, mode):
    path = Path(receipt['path'])
    require(path.name == 'render.png' and list(path.parent.iterdir()) == [path], 'render residue')
    data = path.read_bytes()
    meta, pixels = decode_png(data)
    require(receipt['png_bytes'] == len(data) and receipt['mode'] == mode
            and receipt['render'] == 'ready' and receipt['backend'] == 'Metal'
            and receipt['at'] == {'m1': 1, 'g1': 1} and receipt['scene_rev'] == 0
            and receipt['views'] == [v['id'] for v in RIG['views']], 'render receipt')
    require((meta['scene_rev'], meta['mesh'], meta['mesh_rev'], meta['gaussian'],
             meta['gaussian_rev'], meta['sh_degree']) == (0, 'm1', 1, 'g1', 1, 3)
            and meta['selected_ranges'] == [labels['selected']]
            and meta['modes'] == [mode, 'selection'], 'render metadata')
    for key in ('png', 'background_linear', 'selected_linear', 'unselected_linear',
                'exposure_ev', 'aa', 'seed', 'output'):
        require(meta[key] == RIG['render'][key], key)
    checks = {}
    for expected, view, camera, layer in zip(RIG['views'], meta['views'], receipt['cameras'],
                                             receipt['layers'], strict=True):
        slot = expected['id']
        require(view['slot'] == slot and camera == {k: expected[k] for k in ('id', 'view_rev', 'viewport')},
                ('camera', slot))
        for key in ('eye', 'view_rev', 'world_to_view', 'viewport'):
            require(view[key] == expected[key], (slot, key))
        for key in ('target', 'up', 'projection', 'height_m', 'near_m', 'far_m', 'view_to_clip'):
            require(view[key] == RIG[key], (slot, key))
        gold = labels['views'][slot]
        result = {}
        for field, key in (('mesh', 'mesh_mask'), ('gaussian', 'selection_mask')):
            # Equal bounding boxes imply containment in the gold rectangle.
            # Equal cardinality then proves exact coverage of the rectangle.
            left, top, right, bottom, hits = layer[field]
            require(layer[field][:4] == gold[key], (slot, key, layer[field]))
            result[field+'_iou'] = hits / ((right-left)*(bottom-top))
            require(result[field+'_iou'] == 1, (slot, key, hits))
        center = [s / layer['marker_n'] + 0.5 for s in layer['marker_sum_xy']]
        result['marker_px_error'] = math.dist(center, gold['marker_px'])
        require(result['marker_px_error'] == 0, (slot, center))
        left, top, right, bottom = gold['overlap']
        x0, y0, _, _ = view['viewport']
        for y in range(top, bottom):
            for x in range(left, right):
                p = ((y+y0)*768 + x+x0)*4
                require((pixels[p]-pixels[p+1] > 100) == (gold['front'] == 'selection'),
                        ('occlusion', mode, slot, x, y))
        result.update(front=gold['front'], overlap_pixels=(right-left)*(bottom-top))
        checks[slot] = result
    uploads = [receipt[k+'_upload_bytes'] for k in ('mesh', 'gaussian', 'marker')]
    require(min(uploads) > 0 and sum(uploads) == receipt['upload_bytes'], 'GPU upload accounting')
    return dict(views=checks, png_sha256=sha256(data).hexdigest(), rgba_sha256=sha256(pixels).hexdigest(),
                upload_bytes=sum(uploads), frame_upload_bytes=sum(uploads[:2]))


def check_health(r, src, faces, edges, loops, area):
    require(r['ok'] is True and r['topic'] == 'mesh.health' and r['src'] == src
            and r['faces'] == faces and r['boundary_edges'] == edges
            and r['boundary_loops'] == dict(quality='measured', value=loops)
            and r['non_manifold_edges'] == r['non_manifold_vertices'] == 0
            and r['inconsistent_winding_edges'] == r['degenerate_faces'] == r['duplicate_faces'] == 0
            and abs(r['area_m2']/area-1) <= 0.002, r)


def check_output(r):
    require(r['ok'] is True and r['scene'] == 'unchanged' and r['changed'] == 0
            and r['staged_readback'] == r['readback'] == 'passed', r)


def check_run(name, mode, result, work, corpus):
    labels = MANIFEST['cases'][name]['labels']
    rows = result['receipts']
    require(all(r['ok'] is True and 'code' not in r for r in rows), rows[1:])
    core = rows[0]
    require(core['topic'] == 'core' and core['rev'] == 0 and core['objects'] == [], core)
    if name.startswith('X02'):
        _, load, render = rows
        require(load['scene'] == 'unchanged' and load['changed'] == 0 and not list(work.iterdir()), load)
        check_output(render)
        return check_render(render, labels, mode)
    mesh = name.startswith('M03')
    if name.startswith('G01'):
        _, preview, edit, export = rows
        changed = labels['noise'][1]-labels['noise'][0]
        require(preview['sel'] == 's1' and preview['src'] == 'g1@1' and preview['changed'] == 0
                and preview['active'] == 1000000 and preview['n'] == changed
                and preview['protected'] == labels['protected'][1]-labels['protected'][0]
                and preview['fraction'] == changed/1000000, preview)
    elif mesh:
        _, edit, export, health = rows
        changed = 10000
        require(edit['clips'][0]['clipped_faces'] == labels['crossing_faces']
                and health['scene_rev'] == 1, edit)
        check_health(health, 'm1@2', 202000, 4000, 2, labels['area_m2'])
    else:
        _, edit, export = rows
        if name.startswith('G02'):
            changed = 1000000-labels['kept'] + (43052 if mode == 'soft_clip' else 0)
        else:
            changed = labels['glass'][1]
            require(edit['clamped_red'] == labels['clamped'], edit)
    require(edit['scene'] == 'committed' and edit['tx'] == 't1' and edit['rev'] == 1
            and edit['changed'] == changed and edit['revisions'] == {'m1' if mesh else 'g1': 2}, edit)
    check_output(export)
    target = work/('export.obj' if mesh else 'export.ply')
    require(export['file'] == 'published' and export['at'] == edit['revisions']
            and export['path'] == target.name and list(work.iterdir()) == [target], export)
    if mesh:
        return check_obj(target, labels)
    return check_gaussian(name, mode, corpus/(name+'.ply'), target)


def write_mesh(path, vertices, faces, points, triangles):
    header = ['ply', 'format binary_little_endian 1.0', f'element vertex {vertices}',
              'property float x', 'property float y', 'property float z', f'element face {faces}',
              'property list uchar int vertex_indices', 'end_header', '']
    with path.open('wb') as stream:
        stream.write(chr(10).join(header).encode())
        for point in points:
            stream.write(struct.pack('<3f', *point))
        for face in triangles:
            stream.write(struct.pack('<B3i', 3, *face))


def triangle(work):
    work.mkdir()
    write_mesh(work/'input.ply', 3, 1, [(0, 0, 0), (1, 0, 0), (0, 1, 0)], [(0, 1, 2)])
    return dict(op='load', args=['input.ply', 'mesh'])


def successful_delivery(binary, out):
    work = out/'success'
    calls = [('eval', dict(key='load', p=[triangle(work)])),
             ('output', dict(key='publish', kind='export', at={'m1': 1},
                             q=dict(path='published.ply', verify='mesh-v1')))]
    result = measure_session(binary, 'cli-json', calls, work)
    load, delivery = result['receipts']
    require(load['ok'] is True and load['changed'] == 0 and load['scene'] == 'unchanged', load)
    check_output(delivery)
    target = work/'published.ply'
    result['target_bytes'] = target.stat().st_size
    result['stage_residue'] = sorted(p.name for p in work.iterdir() if p.name not in ('input.ply', target.name))
    require(delivery['file'] == 'published' and delivery['at'] == {'m1': 1}
            and delivery['path'] == target.name and delivery['readback'] == 'passed'
            and result['target_bytes'] > 0 and result['stage_residue'] == [], delivery)
    require(target.read_bytes().split(b'end_header'+bytes([10]), 1)[1] ==
            (work/'input.ply').read_bytes().split(b'end_header'+bytes([10]), 1)[1], 'triangle changed')
    add_payload_metrics(result)
    return result


def rollback_failure(binary, out):
    work = out/'failure'
    batch = [triangle(work), dict(op='move_x', args=['1mm']), dict(op='assert', args=['vertices', '==', 4])]
    calls = [('eval', dict(key='rollback', p=batch)), ('tx', dict(key='undo', action='undo', head='t1')),
             ('inspect', dict(topic='core'))]
    result = measure_session(binary, 'cli-json', calls, work)
    failure, undo, core = result['receipts']
    result['zero_objects'] = core['objects'] == []
    result['stage_residue'] = sorted(p.name for p in work.iterdir() if p.name != 'input.ply')
    require(failure['ok'] is False and failure['scene'] == 'rolled_back' and failure['code'] == 'assert_failed'
            and failure['first_error_step'] == 3 and failure['changed'] == 0 and 'tx' not in failure, failure)
    require(undo['ok'] is False and undo['code'] == 'history_conflict' and undo['changed'] == 0, undo)
    require(core['ok'] is True and core['rev'] == 0 and result['zero_objects'] is True
            and result['stage_residue'] == [] and (work/'input.ply').is_file(), core)
    add_payload_metrics(result)
    return result


def million_faces(binary, out):
    work = out/'f1'
    work.mkdir()

    def triangles():
        for j in range(500):
            for i in range(1000):
                a = j*1001+i
                yield a, a+1, a+1002
                yield a, a+1002, a+1001

    write_mesh(work/'grid.ply', 501501, 1000000,
               ((x, y, 0) for y in range(501) for x in range(1001)), triangles())
    calls = [('eval', dict(key='load', p=[dict(op='load', args=['grid.ply', 'mesh'])])), ('inspect', HEALTH)]
    samples = []
    for _ in range(2):
        result = measure_session(binary, 'cli-json', calls, work)
        load, health = result['receipts']
        require(load['ok'] is True and load['changed'] == 0, load)
        check_health(health, 'm1@1', 1000000, 3000, 1, 500000)
        result['diagnostic_ms'] = result['call_ms'][1]
        add_payload_metrics(result)
        samples.append(result)
    return samples


def measure_all(out, corpus, binaries, results):
    cli = binaries/'energon'
    results['successful_delivery'] = successful_delivery(cli, out)
    results['failure_rollback'] = rollback_failure(cli, out)
    results['f1'] = million_faces(cli, out)
    cases = results['baselines'] = {}
    for family, modes in MODES.items():
        for index in range(1, 6):
            name = f'{family}-{index}'
            asset = prepare_asset(name, corpus, out)
            cases[name] = {}
            for mode in modes:
                cases[name][mode] = {}
                for route in ROUTES:
                    binary = cli if route.startswith('cli') else binaries/'energon-mcp'
                    calls = requests(name, asset, mode, route)
                    samples = cases[name][mode][route] = []
                    for repeat in range(2):
                        work = out/name/mode/route/str(repeat)
                        work.mkdir(parents=True)
                        result = measure_session(binary, route, calls, work)
                        result['readback'] = check_run(name, mode, result, work, corpus)
                        add_payload_metrics(result)
                        raw = definitions(result, route)
                        if 'tools' not in results:
                            tools = dict(requests=[raw], responses=[])
                            add_payload_metrics(tools)
                            results['tools'] = tools
                        require(results['tools']['requests'] == [raw], 'tool definitions changed')
                        samples.append(result)
                        print(name, mode, route, repeat, result['elapsed_ms'], 'ms OK', flush=True)
    require(set(cases) == set(MANIFEST['cases']), 'case coverage')
    return results


def main():
    global MANIFEST, RIG, encoder
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--out', type=Path, required=True, help='empty directory outside the repository')
    parser.add_argument('--corpus', type=Path, help='empty or fully verified corpus directory')
    args = parser.parse_args()
    out = args.out.resolve()
    corpus = (args.corpus or out/'corpus').resolve()
    require(not any(p.is_relative_to(ROOT) for p in (out, corpus)) and not out.is_relative_to(corpus),
            'use separate external directories')
    out.mkdir(parents=True, exist_ok=True)
    require(not any(out.iterdir()), 'output directory must be empty')
    (out/'tmp').mkdir()
    os.environ.pop('PYTHONOPTIMIZE', None)
    os.environ.update(CARGO_TARGET_DIR=str(out/'cargo-target'), TMPDIR=str(out/'tmp'), LC_ALL='C')
    MANIFEST = json.loads((ROOT/'benchmarks/m0/manifest.json').read_bytes())
    cameras = (ROOT/'benchmarks/m0/cameras.json').read_bytes()
    require(sha256(cameras).hexdigest() == MANIFEST['cameras_sha256'], 'camera digest')
    RIG = json.loads(cameras)
    prepare(corpus, out)
    package = json.loads((TOKENIZER/'package.json').read_bytes())
    modules = [str(TOKENIZER/'cjs'/'encoding'/f'{encoding}.js') for encoding in ENCODINGS]
    require(package['version'] == '3.4.0' and package['license'] == 'MIT', 'tokenizer version or license')
    results = dict(tokenizer=dict(root=str(TOKENIZER), modules=modules, version=package['version'],
                                  license=package['license']), toolchain={})
    for command in ('rustc', 'cargo', 'node', sys.executable):
        results['toolchain'][command] = dict(path=shutil.which(command), version=subprocess.check_output(
            [command, '--version'], cwd=ROOT, text=True).strip())
    with subprocess.Popen(['node', '-e', NODE, *modules], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, encoding='utf-8') as encoder:
        measure_all(out, corpus, out/'cargo-target/release', results)
        encoder.stdin.close()
        require(encoder.wait() == 0, 'tokenizer failed')
    target = out/'replay-results.json'
    target.write_text(json.dumps(results, indent=2, allow_nan=False)+chr(10), encoding='utf-8')
    print('PASS 25 cases, 280 sessions, delivery, rollback, F1', target)


if __name__ == '__main__':
    main()
