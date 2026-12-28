//! Peak-one linear RGB. All pixels enter both measures, including the border.
use super::{Quality, SIDE};
use crate::importance::verification::linear;

type Moments = [f64; 5];

fn reflect(i: usize, offset: usize) -> usize {
    let x = (i + offset).abs_diff(5);
    x.min(2 * (SIDE - 1) - x)
}

// A separable Gaussian with sigma 1.5, mirrored at the image boundary.
fn filter(kernel: &[f64; 11], sample: impl Fn(usize) -> Moments) -> Moments {
    let mut sum = [0.; 5];
    for (k, weight) in kernel.iter().enumerate() {
        let [a, b, c, d, e] = sample(k);
        sum[0] += weight * a;
        sum[1] += weight * b;
        sum[2] += weight * c;
        sum[3] += weight * d;
        sum[4] += weight * e;
    }
    sum
}

pub(super) fn compare(a: &[u8], b: &[u8]) -> Quality {
    let lut: [f64; 256] = std::array::from_fn(|v| linear(v as u8));
    let mut kernel: [f64; 11] =
        std::array::from_fn(|k| (-0.5 * ((k as f64 - 5.) / 1.5).powi(2)).exp());
    let norm: f64 = kernel.iter().sum();
    kernel = kernel.map(|x| x / norm);
    let mut sse = 0.;
    let mut ssim = 0.;
    let mut horizontal = vec![[0.; 5]; SIDE * SIDE];
    let mut line = [[0.; 5]; SIDE];
    for channel in 0..3 {
        for y in 0..SIDE {
            for (x, value) in line.iter_mut().enumerate() {
                let i = 4 * (y * SIDE + x) + channel;
                let (u, v) = (lut[a[i] as usize], lut[b[i] as usize]);
                sse += (u - v) * (u - v);
                *value = [u, v, u * u, v * v, u * v];
            }
            for x in 0..SIDE {
                horizontal[y * SIDE + x] = filter(&kernel, |k| line[reflect(x, k)]);
            }
        }
        for y in 0..SIDE {
            for x in 0..SIDE {
                let [u, v, uu, vv, uv] = filter(&kernel, |k| horizontal[reflect(y, k) * SIDE + x]);
                let luminance = (2. * u * v + 0.0001) / (u * u + v * v + 0.0001);
                let contrast =
                    (2. * (uv - u * v) + 0.0009) / ((uu - u * u) + (vv - v * v) + 0.0009);
                ssim += luminance * contrast;
            }
        }
    }
    let samples = (SIDE * SIDE * 3) as f64;
    Quality {
        psnr_db: -10. * (sse / samples).log10(),
        ssim: (ssim / samples).clamp(-1., 1.),
    }
}

#[test]
fn identity_and_single_corner_sample_include_full_frame() {
    let a = vec![0; SIDE * SIDE * 4];
    let mut b = a.clone();
    b[3] = 255;
    let same = compare(&a, &b);
    assert_eq!(same.psnr_db, f64::INFINITY);
    assert_eq!(same.ssim, 1.);
    b[0] = 255;
    let one = compare(&a, &b);
    assert!((one.psnr_db - 10. * ((SIDE * SIDE * 3) as f64).log10()).abs() < 1e-12);
    assert!(one.ssim < 1. && one.ssim > 0.999);
}
