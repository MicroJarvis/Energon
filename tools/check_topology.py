"""Q3 process matrix. Pass the binary directory and a new evidence directory."""
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile


def grid(n):
    text = ''.join(f'v {i%n} {i//n} 0\n' for i in range(n*n))
    for i in range(1, n*(n-1)):
        if i % n:
            text += f'f {i} {i+1} {i+n+1}\nf {i} {i+n+1} {i+n}\n'
    return text


def splats():
    fields = 'x y z f_dc_0 f_dc_1 f_dc_2 opacity scale_0 scale_1 scale_2 rot_0 rot_1 rot_2 rot_3'
    header = 'ply\nformat binary_little_endian 1.0\nelement vertex 4\n'
    header += ''.join(f'property float {s}\n' for s in fields.split())
    return (header+'end_header\n').encode() + b''.join(
        struct.pack('<14f', i, *([0]*9), 1, 0, 0, 0) for i in range(4))


PAIR = ('v 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nv 2 0 0\nv 2 1 0\n'
        'f 1 2 3\nf 1 3 4\nf 3 2 5\nf 3 5 6\n')
TETRA = 'v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 1\nf 1 2 3\nf 1 2 4\nf 1 4 3\nf 2 3 4\n'
FAN = 'v 0 0 0\nv 1 0 0\nv 0 1 0\nv -1 0 0\nv 0 -1 0\nf 1 2 3\nf 1 4 5\n'
WELD = ('v 0 0 0\nv 1 0 0\nv 0 1 0\nv 0 0 0\nv 1 0 0\nv 0 1 0\n'
        'v 2 0 0\nv 3 0 0\nv 2 1 0\nf 1 2 3\nf 4 5 6\nf 7 8 9\n')
SPLIT = [('select', 'face', [1, 0]), ('mesh.remesh', 0.8)]
REDUCE = [('mesh.simplify', 16)]
REPAIR = [('mesh.repair',)]
ORIENT = [('mesh.orient',)]
V, F, G = 'vertex', 'face', 'splat'


def cases():
    # Each expectation is (domain, source, destination). None rejects the entire set.
    keep = [(V, [3, 0], [3, 0]), (F, [2, 0], [2, 0])]
    yield 'translate', PAIR, [('move_x', 2)], keep
    yield 'scalar', PAIR, [('select', V, [1, 3]), ('move_x', 'selection', 0.25)], keep
    yield 'noop', PAIR, [('mesh.simplify', 4)], keep
    yield 'orient', TETRA, ORIENT, keep
    yield 'duplicate', PAIR+'f 3 2 1\n', REPAIR, [
        (F, [3, 1], [3, 1]), (V, [4, 1], [4, 1]), (F, [0], None), (F, [2, 4], None)]
    yield 'weld', WELD, REPAIR, [(V, [8, 6], [8, 6]), (V, [0], None), (V, [3], None),
                                  (F, [2], [2]), (F, [2, 0], None)]
    yield 'fan', FAN, REPAIR, [(F, [1, 0], [1, 0]), (V, [4, 2], [4, 2]), (V, [2, 0], None)]
    reduced = [(V, [15, 2, 0], [15, 2, 0]), (F, [17, 0], [17, 0]),
               (V, [5], None), (V, [6], None), (V, [15, 5], None), (F, [17, 3], None)]
    yield 'qem', grid(4), REDUCE, reduced
    yield 'chain', grid(4), REDUCE+[('move_x', 2), ('mesh.simplify', 14)], [
        reduced[0], reduced[2], reduced[4], reduced[5]]
    yield 'split', PAIR, SPLIT, [(V, [4, 1], [4, 1]), (F, [3, 2], [5, 4]), (F, [3, 0], None)]
    yield 'collapse_flip_smooth', grid(5), [('select', F, 'row>=0'), ('mesh.remesh', 1.4)], [
        (V, [24, 18, 0], [24, 18, 0]), (F, [31, 2], [31, 2]), (V, [6], None),
        (V, [7], None), (F, [31, 0], None), (F, [3], None)]
    yield 'smooth', grid(4).replace('v 1 1 0', 'v 1.02 1 0'), [
        ('select', F, 'row>=0'), ('mesh.remesh', 1.1)], [(V, [10, 5], [10, 5]), (F, [9, 0], [9, 0])]
    yield 'clip', PAIR, [('mesh.clip_box', [-1, -1, -1], [1.5, 2, 1])], [
        (V, [3, 0], [3, 0]), (V, [0, 4], None), (F, [1, 0], [1, 0]), (F, [1, 2], None)]
    yield 'opacity', None, [('gs.opacity', 'whole', 0.25)], [(G, [3, 0], [3, 0])]
    yield 'delete', None, [('select', G, [1]), ('delete',)], [(G, [3, 0], [3, 0]), (G, [3, 1], None)]


def run(binary, pipe, log, directory):
    transcript, matrix = [], []
    mcp = binary.name.endswith('-mcp')
    with subprocess.Popen([binary], cwd=directory, text=True,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        def call(tool, **args):
            request = dict(session=session, tool=tool, args=args)
            if mcp:
                request = dict(jsonrpc='2.0', id=len(transcript)+1, method='tools/call',
                               params=dict(session=session, name=tool, arguments=args))
            print(json.dumps(request), file=proc.stdin, flush=True)
            response = json.loads(proc.stdout.readline())
            print(json.dumps([request, response], separators=(',', ':')), file=log)
            if mcp:
                assert request['id'] == response['id']
                result = response['result']
                response = result['structuredContent']
                assert response == json.loads(result['content'][0]['text'])
                assert response['ok'] != result['isError']
            transcript.append(response)
            return response

        def edit(key, steps, **kwargs):
            if pipe:
                p = '|'.join(op+'('+','.join(map(json.dumps, args))+')' for op, *args in steps)
            else:
                p = [dict(op=op, args=args) for op, *args in steps]
            return call('eval', key=key, p=p, **kwargs)

        def members(sel):
            return call('inspect', topic='select', id=sel)['members']

        def state():
            return call('inspect'), call('inspect', topic='history'), members('s1')

        def exercise(name, text, steps, domain, old, expected, split):
            gs = text is None
            obj = 'g1' if gs else 'm1'
            on = ('on', obj, 1)
            if gs:
                (directory/'in.ply').write_bytes(splats())
                load = ('load', 'in.ply', 'gs', 'world')
            else:
                (directory/'in.obj').write_text(text)
                load = ('load', 'in.obj', 'mesh')
            assert edit('load', [load])['ok']
            preview = edit('preview', [on, ('select', domain, old)])
            assert preview['sel'] == 's1' and members('s1') == old, (session, preview)
            rev = 1
            if split:
                # Make every topology replacement a separate commit in chains.
                groups = [[s] for s in steps] if name == 'chain' else [steps]
                for i, group in enumerate(groups):
                    receipt = edit(f'commit{i}', [('on', obj, rev), *group])
                    assert receipt['ok'] and (receipt['changed'] == 0) == (name == 'noop'), (session, receipt)
                    rev += int(receipt['changed'] > 0)
                if rev > 1:
                    stale = edit('strict', [('on', obj, rev), ('use', 's1')])
                    assert stale['code'] == 'stale_selection' and stale['changed'] == 0
            prefix = [('on', obj, rev)] if split else [on, *steps]
            plan = [*prefix, ('rebind', 's1')]
            before = state()
            child = {}
            if expected is None:
                path = directory/('old.ply' if gs else 'old.obj')
                path.write_bytes(b'old output')
                child = dict(output=dict(key='save', kind='export', q=dict(
                    path=path.name, verify='gs-v1' if gs else 'mesh-v1')))
            r = edit('bind', plan, **child)
            assert r == edit('bind', plan, **child)
            if expected is None:
                assert not r['ok'] and r['changed'] == 0 and r['code'] == 'ambiguous_mapping', (session, r)
                assert r['scene'] == ('aborted' if split else 'rolled_back'), (session, r)
                assert before == state() and path.read_bytes() == b'old output'
                assert call('inspect', topic='select', id='s3' if split and steps[0][0]=='select' else 's2')['code'] == 'stale_selection'
                assert call('inspect', topic='receipt', id='save')['receipt'] is None
                return (None, r['code'], r['scene'], before[1]['undo'], before[1]['redo'])
            assert r['ok'] and len(r['rebindings']) == 1, (session, r)
            proof = r['rebindings'][0]
            assert (proof['retained'], proof['lost'], proof['added']) == (len(old), 0, 0)
            new = proof['sel']
            assert members(new) == expected and members('s1') == old, session
            rev += int(r['changed'] > 0)
            if not split:
                assert (r['changed'] == 0) == (name == 'noop'), (session, r)
            key = 'commit0' if split else 'bind'
            if name in ('split', 'smooth', 'collapse_flip_smooth'):
                info = call('inspect', topic='mesh.remesh', id=key)['remeshes'][0]
                counts = tuple(info[k] for k in ('splits', 'collapses', 'flips', 'moves'))
                assert counts == {'split': (1, 0, 0, 0), 'smooth': (0, 0, 0, 10),
                                  'collapse_flip_smooth': (0, 4, 2, 21)}[name], counts
            elif name in ('weld', 'duplicate', 'fan', 'orient', 'qem', 'chain'):
                topic = {'orient': 'mesh.orient', 'qem': 'mesh.simplify', 'chain': 'mesh.simplify'}.get(name, 'mesh.repair')
                detail = call('inspect', topic=topic, id=key)
                if name in ('qem', 'chain'):
                    assert detail['maps'][0]['merged'] == [[6, 5]]
                else:
                    repair = detail['repairs'][0]
                    if name == 'orient':
                        assert repair['flipped_faces'] == [0] and repair['flipped_corner_sources'] == [0, 2, 1]
                    elif name == 'duplicate':
                        assert repair['removed_duplicate_faces'] == [[0, 4]]
                    elif name == 'fan':
                        assert repair['vertices'][0]['outputs'] == [0, 5]
                    else:
                        assert repair['removed_duplicate_faces'] == [[0, 1]] and repair['output_vertices'] == [0, 1, 2, 6, 7, 8]
            use = [('on', obj, rev), ('use', new)]
            assert edit('consume', use)['ok'], (session, transcript[-1])
            if domain == V:
                def export(path, v):
                    r = call('output', key=path, kind='export', scene_rev=v-1, at={obj:v},
                             q=dict(path=path, verify='mesh-v1'))
                    assert r['readback'] == 'passed', (session, r)
                    return [float(line.split()[1]) for line in (directory/path).read_text().splitlines()
                            if line.startswith('v ')]
                # Export compacts tombstones. Get their actual physical order.
                active = edit('live', [('on', obj, rev), ('select', V, 'x>=-100m')])
                rows = members(active['sel'])
                x = export(session+'a.obj', rev)
                assert edit('write', use+[('move_x', 'selection', 0.125)])['changed'] == len(expected)
                y = export(session+'b.obj', rev+1)
                assert len(rows) == len(x) == len(y)
                assert all(abs(q-p-(0.125 if i in expected else 0)) < 1e-6
                           for i,p,q in zip(rows,x,y)), (session, rows, x, y)
            elif domain == G:
                assert edit('write', use+[('delete',)])['changed'] == len(expected)
                remaining = edit('left',[('on', obj, rev+1),('select', G, 'opacity>0')])
                assert members(remaining['sel']) == ([2] if name == 'delete' else [1, 2])
            elif name == 'split':
                assert edit('write', use+[('mesh.remesh', 0.8)])['changed'] == 1
                assert call('inspect',topic='mesh.remesh',id='write')['remeshes'][0]['splits'] == 1
            return (members(new), 'ok', r['scene'], before[1]['undo'], before[1]['redo'])

        for name, text, steps, expectations in cases():
            for split in [False, True]:
                for domain, old, expected in expectations:
                    session = f'case{len(matrix)}'
                    result = exercise(name, text, steps, domain, old, expected, split)
                    matrix.append((name, 'split' if split else 'same', domain, old, *result))
        session = 'draft_orient'
        (directory/'in.obj').write_text(TETRA)
        assert edit('load', [('load', 'in.obj', 'mesh')])['ok']
        assert edit('seed', [('on', 'm1', 1), ('select', F, [3, 2, 1, 0])])['ok']
        r = edit('write', [('on', 'm1', 1), ('mesh.simplify', 4), ('rebind', 's1'), ('mesh.orient',)])
        assert r['ok'] and r['changed'] == 1 and members('s2') == [3, 2, 1, 0], r
        assert call('inspect', topic='mesh.orient', id='write')['ok']
        session = 'history'
        (directory/'in.obj').write_text(PAIR)
        assert edit('load', [('load','in.obj','mesh')])['ok']
        assert edit('seed', [('on','m1',1),('select',F,[3,2])])['ok']
        assert edit('split', [('on','m1',1),*SPLIT,('rebind','s1')])['changed']==1
        assert members('s3')==[5,4]
        assert edit('born', [('on','m1',2),('select',V,[6])])['sel']=='s4'
        assert call('tx',key='undo',action='undo',head='t1')['ok']
        before=state()
        assert before[1]['redo']==1
        assert edit('absent',[('on','m1',3),('move_x',1),('rebind','s4')])['code']=='ambiguous_mapping'
        assert state()==before
        assert edit('back',[('on','m1',3),('rebind','s3')])['ok'] and members('s5')==[3,2]
        assert call('tx',key='redo',action='redo',head='t2')['ok']
        assert edit('again',[('on','m1',4),('rebind','s1')])['ok'] and members('s6')==[5,4]
        assert call('tx',key='reverse',action='undo',head='t3')['ok']
        assert edit('reuse',[('on','m1',5),*SPLIT])['ok']
        assert edit('other',[('on','m1',6),('rebind','s4')])['code']=='ambiguous_mapping'
        session = 'gaussian_draft'
        assert edit('load', [('load', 'in.ply', 'gs', 'world')])['ok']
        draft = [('on', 'g1', 1), ('select', G, [1]), ('delete',),
                 ('select', G, [3, 0]), ('gs.opacity', 'selection', 0.25),
                 ('select', G, 'opacity<0.4'), ('assert', 'fraction', '>', 0.66)]
        assert edit('draft', draft)['ok'] and members('s3') == [0, 3]
        before = state()
        refused = edit('stale', [('on', 'g1', 2), ('gs.opacity', 'whole', 0.75), ('use', 's3')])
        assert refused['code'] == 'stale_selection' and refused['changed'] == 0 and state() == before, refused
        session = 'objects'
        assert edit('load',[('load','in.obj','mesh')]*2)['ok']
        assert edit('seed',[('on','m1',1),('select',V,[4,1])])['ok']
        assert edit('foreign',[('on','m2',1),('rebind','s1')])['code']=='stale_selection'
        proc.stdin.close()
        assert proc.wait(timeout=60)==0
    return transcript, matrix


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    root, out = map(Path,sys.argv[1:])
    out.mkdir()
    reference = None
    for exe in ['energon','energon-mcp']:
        for piped in [False,True]:
            name=exe+('-pipe' if piped else '-json')
            with tempfile.TemporaryDirectory() as tmp, (out/(name+'.jsonl')).open('x') as log:
                actual, matrix = run((root/exe).resolve(),piped,log,Path(tmp))
            if reference is None:
                reference=actual
                (out/'matrix.json').write_text(json.dumps(matrix,indent=1)+'\n')
            assert reference==actual, name
            print(name,len(matrix),'cases',len(actual),'receipts')
