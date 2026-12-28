"""Deterministic synthetic Q3 fallback. Shared geometry, four overlapping UV charts."""
import binascii
import json
from pathlib import Path
import struct
import sys
import zlib


def chunk(kind, data):
    return (struct.pack('>I', len(data)) + kind + data
            + struct.pack('>I', binascii.crc32(kind + data)))


def checker(color):
    width, height = 4096, 2048
    row = (bytes(color) * 64 + b'\xff\xff\xff' * 64) * 32
    pixels = b''.join(b'\0' + (row if y // 64 % 2 else row[192:] + row[:192])
                      for y in range(height))
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>2I5B', width, height, 8, 2, 0, 0, 0))
            + chunk(b'IDAT', zlib.compress(pixels, 0)) + chunk(b'IEND', b''))


def generate():
    binary = bytearray()
    views, accessors, primitives = [], [], []

    def view(data):
        binary.extend(bytes(-len(binary) % 4))
        views.append(dict(buffer=0, byteOffset=len(binary), byteLength=len(data)))
        binary.extend(data)
        return len(views) - 1

    def accessor(data, count, kind, **extras):
        accessors.append(dict(bufferView=view(data), count=count, type=kind,
                              componentType=5125 if kind == 'SCALAR' else 5126, **extras))
        return len(accessors) - 1

    def grid():
        for y in range(501):
            for x in range(1001):
                yield x, y

    # A shallow elliptic paraboloid. Powers of two keep the positions exact.
    xyz = b''.join(struct.pack('<fff', x/512, y/512, ((x-500)**2 + (y-250)**2)/4194304)
                   for x, y in grid())
    position = accessor(xyz, 501501, 'VEC3', min=[0, 0, 0],
                        max=[1000/512, 500/512, 312500/4194304])
    for strip in range(4):
        uv = b''.join(struct.pack('<ff', x/250-strip, y/500) for x, y in grid())
        indices = bytearray()
        for y in range(500):
            for x in range(250*strip, 250*(strip+1)):
                a = y*1001+x
                indices.extend(struct.pack('<6I', a, a+1, a+1002, a, a+1002, a+1001))
        primitives.append(dict(attributes=dict(POSITION=position, TEXCOORD_0=accessor(uv, 501501, 'VEC2')),
                               indices=accessor(indices, 750000, 'SCALAR'), material=strip//2))
    images = [dict(bufferView=view(checker(c)), mimeType='image/png')
              for c in [(128, 32, 8), (8, 32, 128)]]
    document = dict(asset=dict(version='2.0'), buffers=[dict(byteLength=len(binary))],
                    bufferViews=views, accessors=accessors, images=images,
                    textures=[dict(source=i) for i in range(2)],
                    materials=[dict(pbrMetallicRoughness=dict(baseColorTexture=dict(index=i)))
                               for i in range(2)], meshes=[dict(primitives=primitives)],
                    nodes=[dict(mesh=0)], scene=0, scenes=[dict(nodes=[0])])
    header = json.dumps(document, separators=(',', ':')).encode()
    header += b' ' * (-len(header) % 4)
    binary.extend(bytes(-len(binary) % 4))
    return (struct.pack('<4sIII4s', b'glTF', 2, 28+len(header)+len(binary), len(header), b'JSON')
            + header + struct.pack('<I4s', len(binary), b'BIN\0') + binary)


if __name__ == '__main__':
    with Path(sys.argv[1]).open('xb') as output:
        output.write(generate())
