//! Test-only readback of the production blend loop, after a normal rendering.
//! Keep the production pixel and append linear RGB, one diagnostic radius and
//! the ordered list of actual positive contributors. No hashes or tolerances.
use super::*;
use std::fs;
use std::path::Path;

pub(in crate::gaussian) struct Probe(ComputePipeline);

// First three words are the unmodified production Pixel. Eight packed words
// suffice for 16 physical IDs in these dense fixtures. Fail on overflow.
type Record = [u32; 16];

impl Probe {
    pub(in crate::gaussian) fn new(gpu: &Headless, hybrid: bool, witness: Option<u32>) -> Self {
        let source = include_str!("../../../shaders/gaussian.wgsl")
            .replace(
                "selected: u32,",
                "selected: u32, rgb: array<f32,3>, radius: f32, count: u32, ids: array<u32,8>,",
            )
            .replace(
                "var mask = 0u;",
                "var mask = 0u; var ids: array<u32,8>; var count=0u; var radius=0.0;",
            )
            .replace(
                "if r2 > 9.0",
                &format!(
                    "if tiles[k] == {}u {{ radius=r2; }} if r2 > 9.0",
                    witness.unwrap_or(u32::MAX)
                ),
            )
            .replace(
                "if contribution > 0.0 {",
                r#"if contribution > 0.0 {
                if count < 16u {
                    ids[count/2u] |= tiles[k] << (16u*(count%2u));
                }
                count += 1u;"#,
            )
            .replace(
                "mean, mask);",
                "mean, mask, array<f32,3>(linear.x,linear.y,linear.z),radius,count,ids);",
            )
            .replace(
                "let color = srgb(",
                "let linear = result.xyz + transmittance * background; let color = srgb(",
            );
        let module = gpu.device.create_shader_module(ShaderModuleDescriptor {
            label: Some("P3 readback"),
            source: ShaderSource::Wgsl(source.into()),
        });
        Self(
            gpu.device
                .create_compute_pipeline(&ComputePipelineDescriptor {
                    label: None,
                    layout: None,
                    module: &module,
                    entry_point: Some(if hybrid { "hybrid_blend" } else { "blend" }),
                    compilation_options: Default::default(),
                    cache: None,
                }),
        )
    }

    pub(in crate::gaussian) fn read(
        &self,
        gpu: &Headless,
        request: GaussianRequest<'_>,
        rows: Vec<Splat>,
        surface: Option<&TextureView>,
        rgba: &[u8],
    ) -> Trace {
        let plan = Plan::new(request, rows.len(), &gpu.device.limits()).unwrap();
        let uniform = request.camera.projection_uniform().unwrap();
        let p = plan.project(gpu, request, uniform, rows).unwrap();
        let size = rgba.len() / 4 * size_of::<Record>();
        let output = storage(gpu, size as u64).unwrap();
        let records = dispatch(
            gpu,
            &self.0,
            [
                (0, &p.uniform),
                (2, &p.ellipses),
                (4, &p.indices),
                (5, &output),
            ],
            plan.grid,
            &output,
            surface,
            |bytes| Ok(cast::<Record>(bytes)?.to_vec()),
        )
        .unwrap();
        assert_eq!(records.len() * 4, rgba.len());
        for (r, color) in records.iter().zip(rgba.as_chunks::<4>().0) {
            assert_eq!(
                r[0].to_le_bytes(),
                *color,
                "instrumentation changed production RGB"
            );
            assert!(r[7] <= 16);
            assert_eq!(r[7] > 0, f32::from_bits(r[1]) > 0.);
            assert!(r[3..6].iter().all(|&x| f32::from_bits(x).is_finite()));
        }
        Trace(records)
    }
}

pub(in crate::gaussian) struct Trace(Vec<Record>);

fn ids(r: &Record) -> Vec<u32> {
    (0..r[7] as usize)
        .map(|j| (r[8 + j / 2] >> (16 * (j % 2))) & 65535)
        .collect()
}

impl Trace {
    pub(in crate::gaussian) fn save(&self, path: &Path) {
        fs::write(path, bytemuck::cast_slice(&self.0)).unwrap();
    }

    pub(in crate::gaussian) fn compare(
        &self,
        other: &Self,
        label: &str,
        path: &Path,
    ) -> (f32, usize) {
        let mut peak = 0_f32;
        let mut continuous = 0_f32;
        let mut where_max = 0;
        let mut changed = vec![];
        let mut membership = 0;
        let mut squared = [0.; 2];
        let mut covered = 0;
        for (i, (a, b)) in self.0.iter().zip(&other.0).enumerate() {
            // Establish the domain solely from row IDs before comparing RGB.
            let same = a[7..] == b[7..];
            if !same {
                changed.push(i as u32);
                let (mut left, mut right) = (ids(a), ids(b));
                left.sort_unstable();
                right.sort_unstable();
                membership += usize::from(left != right);
            }
            let active = a[7] > 0 || b[7] > 0;
            covered += usize::from(active);
            for c in 3..6 {
                let e = (f32::from_bits(a[c]) - f32::from_bits(b[c])).abs();
                if e > peak {
                    peak = e;
                    where_max = i;
                }
                if same {
                    continuous = continuous.max(e);
                }
                let s = f64::from(e).powi(2);
                squared[0] += s;
                if active {
                    squared[1] += s;
                }
            }
        }
        fs::write(path, bytemuck::cast_slice(&changed)).unwrap();
        let quality = |n: usize, e: f64| 10. * (3. * n as f64 / e).log10();
        println!(
            "linear {label} full={} active={} peak={peak:e} xy=({}, {}) continuous={continuous:e} changed={} membership={membership} order={} coverage={covered}",
            quality(self.0.len(), squared[0]),
            quality(covered, squared[1]),
            where_max % 768,
            where_max / 768,
            changed.len(),
            changed.len() - membership
        );
        assert!(continuous < 1e-4);
        (peak, changed.len())
    }

    pub(in crate::gaussian) fn cutoff(&self, other: &Self, xy: [usize; 2], row: u32) {
        let i = xy[1] * 768 + xy[0];
        let (a, b) = (&self.0[i], &other.0[i]);
        let (before, after) = (f32::from_bits(a[6]), f32::from_bits(b[6]));
        let mut rows = ids(b);
        println!(
            "cutoff xy={xy:?} row={row} r2={before:?}->{after:?} ids={:?}->{rows:?}",
            ids(a)
        );
        assert!(before > 9. && after > 0. && after < 9.);
        assert!(!ids(a).contains(&row));
        assert_eq!(rows.len(), ids(a).len() + 1);
        rows.retain(|&id| id != row);
        assert_eq!(ids(a), rows);
    }
}
impl Trace {
    pub(in crate::gaussian) fn assert_same_geometry(&self, control: &Self) {
        assert!(
            self.0
                .iter()
                .zip(&control.0)
                .all(|(a, b)| a[1..3] == b[1..3] && a[6..] == b[6..])
        );
    }
    pub(in crate::gaussian) fn assert_near_first(&self, near: u32) {
        let mut overlap = 0;
        for r in &self.0 {
            if r[7] == 2 {
                overlap += 1;
                assert_eq!(r[8] & 65535, near);
            }
        }
        assert!(overlap > 0);
    }
}
