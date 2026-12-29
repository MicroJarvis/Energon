"""Independent binary64-input oracle. No SVD and no fixed exponent range."""
import sys
from decimal import Decimal, getcontext

getcontext().prec = 90


def transpose(a):
    return list(zip(*a))


def product(a, b):
    return [[sum(x*y for x, y in zip(row, col)) for col in transpose(b)] for row in a]


def covariance(q, logs):
    n = sum(x*x for x in q).sqrt()
    w, x, y, z = (a/n for a in q)
    r = [[1-2*(y*y+z*z), 2*(x*y-z*w), 2*(x*z+y*w)],
         [2*(x*y+z*w), 1-2*(x*x+z*z), 2*(y*z-x*w)],
         [2*(x*z-y*w), 2*(y*z+x*w), 1-2*(x*x+y*y)]]
    d = [[(2*s).exp() if i == j else 0 for j in range(3)] for i, s in enumerate(logs)]
    return product(product(r, d), transpose(r))


def norm2(a):
    return sum(x*x for row in a for x in row)


peak = volume = count = 0
for line in sys.stdin:
    values = [Decimal.from_float(float(s)) for s in line.split()]
    assert len(values) == 23
    f = [values[i:i+3] for i in range(0, 9, 3)]
    src = covariance(values[9:13], values[13:16])
    ref = product(product(f, src), transpose(f))
    out = covariance(values[16:20], values[20:23])
    diff = [[x-y for x, y in zip(a, b)] for a, b in zip(ref, out)]
    err = (norm2(diff)/norm2(ref)).sqrt()
    # Relative Frobenius error alone would miss loss of the thinnest axis.
    a, b, c = f
    det = sum(a[i]*(b[i-2]*c[i-1]-b[i-1]*c[i-2]) for i in range(3))
    dv = abs((sum(values[20:23])-sum(values[13:16])).exp()/det-1)
    limit = Decimal('1e-12') if max(map(abs, values[13:16])) > 100 else Decimal('5e-14')
    assert err < limit and dv < limit, (line, err, dv)
    peak, volume = max(peak, err), max(volume, dv)
    count += 1
assert count > 100
print(f'decimal_cases={count} max_relative_frobenius={peak:.9E} max_relative_volume={volume:.9E}')
