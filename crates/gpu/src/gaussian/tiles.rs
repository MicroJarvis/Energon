//! Count before expanding. A single stable depth sort followed by stable
//! scatter into tile ranges gives the same order as sorting (tile, d, id).
use super::reserve;
use crate::Failure;

pub(super) const SIDE: u32 = 16;
pub(super) type Bounds = [u32; 4];

pub(super) struct Tiles {
    pub words: Vec<u32>,
    pub visible: u32,
    pub references: u32,
}

fn unpack(pair: u32) -> [u32; 2] {
    [pair & 0xffff, pair >> 16]
}

fn visit(bounds: Bounds, width: u32, mut f: impl FnMut(usize)) {
    let [x0, y0] = unpack(bounds[1]);
    let [x1, y1] = unpack(bounds[2]);
    for y in y0..y1 {
        for x in x0..x1 {
            f((y * width + x) as usize);
        }
    }
}

// Positive depth keys from WGSL are monotonic. Dense input indices follow
// active physical row order, so the four stable byte passes preserve ID ties.
fn depth_order(rows: &[Bounds], indices: &mut Vec<u32>) -> Result<(), Failure> {
    let mut tmp = reserve(indices.len())?;
    tmp.resize(indices.len(), 0);
    for shift in [0, 8, 16, 24] {
        let digit = |i: u32| ((rows[i as usize][0] >> shift) & 255) as usize;
        let mut starts = [0; 256];
        for &i in indices.iter() {
            starts[digit(i)] += 1;
        }
        let mut sum = 0;
        for n in &mut starts {
            let count = *n;
            *n = sum;
            sum += count;
        }
        for &i in indices.iter() {
            let slot = &mut starts[digit(i)];
            tmp[*slot] = i;
            *slot += 1;
        }
        std::mem::swap(&mut tmp, indices);
    }
    Ok(())
}

pub(super) fn bin(
    rows: &[Bounds],
    [width, height]: [u32; 2],
    limit: u32,
) -> Result<Tiles, Failure> {
    let mut references = 0u32;
    let mut ordered = true;
    let mut previous = 0;
    let mut indices = reserve(rows.len())?;
    for (i, &[key, start, end, status]) in rows.iter().enumerate() {
        if status != 0 {
            return Err(Failure::InvalidGaussian(format!(
                "active index {i}: projection out of range"
            )));
        }
        if key == 0 {
            continue;
        }
        let [x0, y0] = unpack(start);
        let [x1, y1] = unpack(end);
        let d = f32::from_bits(key ^ 0x8000_0000);
        if !d.is_normal() || d <= 0. || x0 >= x1 || x1 > width || y0 >= y1 || y1 > height {
            return Err(Failure::Readback);
        }
        references = references
            .checked_add((x1 - x0) * (y1 - y0))
            .filter(|&n| n <= limit)
            .ok_or(Failure::ResourceLimit)?;
        // The scan still validates every row and charges every reference.
        // Equal keys already have stable physical-ID order.
        ordered &= previous <= key;
        previous = key;
        indices.push(i as u32);
    }

    let count = width.checked_mul(height).ok_or(Failure::ResourceLimit)?;
    let header = count.checked_add(1).ok_or(Failure::ResourceLimit)?;
    let size = header
        .checked_add(references)
        .ok_or(Failure::ResourceLimit)?;
    let mut cursor = reserve(count as usize)?;
    cursor.resize(count as usize, 0u32);
    for &i in &indices {
        visit(rows[i as usize], width, |tile| cursor[tile] += 1);
    }
    let mut words = reserve(size as usize)?;
    let mut offset = header;
    for n in &mut cursor {
        words.push(offset);
        let len = *n;
        *n = offset;
        offset += len;
    }
    words.push(offset);
    words.resize(size as usize, 0);
    if !ordered {
        depth_order(rows, &mut indices)?;
    }
    for &i in &indices {
        visit(rows[i as usize], width, |tile| {
            words[cursor[tile] as usize] = i;
            cursor[tile] += 1;
        });
    }
    Ok(Tiles {
        words,
        visible: indices.len() as u32,
        references,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_order_and_exact_capacity() {
        let row = |d: f32, start, end: u32| [d.to_bits() ^ 0x8000_0000, start, end | (1 << 16), 0];
        let rows = [
            row(2., 0, 2),
            [0; 4],
            row(1., 0, 1),
            row(2., 0, 2),
            row(2f32.next_down(), 1, 2),
            row(1., 1, 2),
        ];
        let ordered = [rows[2], rows[1], rows[5], rows[4], rows[0], rows[3]];
        let sorted = bin(&ordered, [3, 1], 7).unwrap();
        assert_eq!(sorted.words, [4, 7, 11, 11, 0, 4, 5, 2, 3, 4, 5]);
        assert_eq!(bin(&ordered, [3, 1], 6).err(), Some(Failure::ResourceLimit));
        let result = bin(&rows, [3, 1], 7).unwrap();
        assert_eq!(result.words, [4, 7, 11, 11, 2, 0, 3, 5, 4, 0, 3]);
        assert_eq!((result.visible, result.references), (5, 7));
        assert_eq!(bin(&rows, [3, 1], 6).err(), Some(Failure::ResourceLimit));
        assert_eq!(bin(&[[0; 4]], [1, 2], 0).unwrap().words, [3, 3, 3]);
        for bad in [
            row(-1., 0, 1),
            row(f32::NAN, 0, 1),
            row(1., 1, 1),
            row(1., 0, 3),
        ] {
            assert_eq!(bin(&[bad], [2, 1], 10).err(), Some(Failure::Readback));
        }
    }

    #[test]
    fn enormous_coverage_fails_before_expansion() {
        let huge = [1f32.to_bits() ^ 0x8000_0000, 0, u32::MAX, 0];
        assert_eq!(
            bin(&[huge; 2], [65535; 2], u32::MAX).err(),
            Some(Failure::ResourceLimit)
        );
    }
}
