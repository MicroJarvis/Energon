//! Deterministic multi-view Gaussian contribution statistics and SPZ verification.
//!
//! The evaluator uses the same camera convention and front-to-back alpha compositing as
//! [`crate::gaussian`]. Statistical cameras are reduced in the explicit order stored in the
//! manifest. Holdout cameras are validated and rendered only by the PSNR verifier. They never
//! enter the importance reduction.

use crate::{Camera, Failure, Projection};
use energon_domain::{Gaussians, Mat4};

mod accumulation;
pub(crate) mod verification;
use std::fmt::Write as _;
pub use verification::{
    SpzPsnrReport, SpzPsnrView, verify_spz_psnr, verify_spz_psnr_14_view,
    verify_spz_psnr_14_view_with_frames,
};

const MANIFEST_VERSION: u32 = 1;
const MAX_PIXELS: u64 = 16_777_216;

#[derive(Clone, Debug, PartialEq)]
pub struct ImportanceView {
    pub id: String,
    pub camera: Camera,
}

impl ImportanceView {
    pub fn new(id: impl Into<String>, camera: Camera) -> Result<Self, ImportanceError> {
        let view = Self {
            id: id.into(),
            camera,
        };
        validate_view_id(&view.id)?;
        validate_camera(&view.camera, ImportanceSet::Statistical, 0)?;
        Ok(view)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportanceSet {
    Statistical,
    Holdout,
}

impl ImportanceSet {
    const fn name(self) -> &'static str {
        match self {
            Self::Statistical => "statistical",
            Self::Holdout => "holdout",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportanceCameraSet {
    /// Evaluation/train cameras. This list is the only input to importance accumulation.
    pub statistical: Vec<ImportanceView>,
    /// Reference cameras. They are validated and kept separate from the reduction input.
    pub holdout: Vec<ImportanceView>,
}

impl ImportanceCameraSet {
    pub fn new(
        statistical: Vec<ImportanceView>,
        holdout: Vec<ImportanceView>,
    ) -> Result<Self, ImportanceError> {
        let set = Self {
            statistical,
            holdout,
        };
        set.validate()?;
        Ok(set)
    }

    pub fn evaluation(&self) -> &[ImportanceView] {
        &self.statistical
    }

    pub fn train(&self) -> &[ImportanceView] {
        &self.statistical
    }

    pub fn holdout_views(&self) -> &[ImportanceView] {
        &self.holdout
    }

    pub fn validate(&self) -> Result<(), ImportanceError> {
        if self.statistical.is_empty() {
            return Err(ImportanceError::EmptyStatisticalSet);
        }
        let mut ids = std::collections::BTreeSet::new();
        let mut poses = std::collections::BTreeSet::new();
        for (set, group) in [
            (ImportanceSet::Statistical, &self.statistical),
            (ImportanceSet::Holdout, &self.holdout),
        ] {
            for (index, view) in group.iter().enumerate() {
                validate_view_id(&view.id)?;
                validate_camera(&view.camera, set, index)?;
                if !ids.insert(&view.id) {
                    return Err(ImportanceError::DuplicateViewId(view.id.clone()));
                }
                // Collapse signed zero so an alias cannot straddle the split.
                let pose = view
                    .camera
                    .world_to_view
                    .cols
                    .map(|col| col.map(|x| if x == 0. { 0 } else { x.to_bits() }));
                if !poses.insert(pose) {
                    return Err(ImportanceError::DuplicatePose(view.id.clone()));
                }
            }
        }
        Ok(())
    }

    /// Canonical, dependency-free JSON suitable for replay manifests.
    pub fn to_json(&self) -> Result<String, ImportanceError> {
        self.validate()?;
        let mut out = String::new();
        write!(out, "{{\"version\":{MANIFEST_VERSION},\"statistical\":[")
            .map_err(|_| ImportanceError::Serialization("manifest formatting failed"))?;
        for (index, view) in self.statistical.iter().enumerate() {
            if index != 0 {
                out.push(',');
            }
            write_view(&mut out, view)?;
        }
        out.push_str("],\"holdout\":[");
        for (index, view) in self.holdout.iter().enumerate() {
            if index != 0 {
                out.push(',');
            }
            write_view(&mut out, view)?;
        }
        out.push_str("]}");
        Ok(out)
    }

    /// Parse and validate only the canonical JSON emitted by [`Self::to_json`].
    pub fn from_json(input: &str) -> Result<Self, ImportanceError> {
        let mut parser = JsonCursor::new(input);
        parser.expect('{')?;
        parser.key("version")?;
        if parser.u64()? != u64::from(MANIFEST_VERSION) {
            return Err(ImportanceError::Serialization(
                "unsupported manifest version",
            ));
        }
        parser.comma()?;
        parser.key("statistical")?;
        let statistical = parser.views()?;
        parser.comma()?;
        parser.key("holdout")?;
        let holdout = parser.views()?;
        parser.expect('}')?;
        parser.finish()?;
        let set = Self {
            statistical,
            holdout,
        };
        set.validate()?;
        if set.to_json()? != input {
            return Err(ImportanceError::Serialization(
                "non-canonical camera manifest",
            ));
        }
        Ok(set)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct GaussianImportance {
    /// Physical row ID. Tombstoned rows are absent and active IDs remain stable.
    pub row: u32,
    /// Sum of transmittance-weighted alpha over all statistical pixels and cameras.
    pub score: f64,
    /// Per-statistical-camera contribution in manifest order.
    pub per_view: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportanceReport {
    pub camera_set: ImportanceCameraSet,
    /// Active rows in ascending physical row order.
    pub gaussians: Vec<GaussianImportance>,
    /// Reduction contract used for reproducible replay.
    pub reduction: &'static str,
}

pub const IMPORTANCE_REDUCTION: &str = "manifest order, positive f32 depth then physical row ID, row-major pixels per splat, f64 per-view then per-row sums";

#[derive(Debug, Clone, PartialEq)]
pub enum ImportanceError {
    EmptyStatisticalSet,
    EmptyGaussianInput,
    InvalidViewId(String),
    DuplicateViewId(String),
    DuplicatePose(String),
    UnresolvedFrame,
    Storage(energon_domain::StorageError),
    Renderer(Failure),
    InvalidImage(String),
    InvalidCamera {
        set: ImportanceSet,
        index: usize,
        detail: String,
    },
    NonFiniteGaussian {
        row: u32,
        field: &'static str,
    },
    InvalidGaussian {
        row: u32,
        detail: String,
    },
    ResourceLimit(&'static str),
    Serialization(&'static str),
    Spz(String),
}

impl std::fmt::Display for ImportanceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyStatisticalSet => write!(f, "statistical camera set is empty"),
            Self::EmptyGaussianInput => write!(f, "Gaussian input has no active rows"),
            Self::InvalidViewId(id) => write!(f, "invalid camera view ID {id:?}"),
            Self::DuplicateViewId(id) => write!(f, "duplicate camera view ID {id:?}"),
            Self::DuplicatePose(id) => write!(f, "duplicate camera pose {id:?}"),
            Self::UnresolvedFrame => write!(f, "unresolved Gaussian source frame"),
            Self::Storage(error) => write!(f, "Gaussian storage: {error:?}"),
            Self::Renderer(error) => write!(f, "Gaussian renderer: {error:?}"),
            Self::InvalidImage(id) => write!(f, "empty or invalid image for {id:?}"),
            Self::InvalidCamera { set, index, detail } => {
                write!(f, "invalid {} camera {index}: {detail}", set.name())
            }
            Self::NonFiniteGaussian { row, field } => {
                write!(f, "Gaussian row {row} has non-finite {field}")
            }
            Self::InvalidGaussian { row, detail } => {
                write!(f, "invalid Gaussian row {row}: {detail}")
            }
            Self::ResourceLimit(detail) => write!(f, "importance resource limit: {detail}"),
            Self::Serialization(detail) => write!(f, "camera manifest serialization: {detail}"),
            Self::Spz(detail) => write!(f, "SPZ verification: {detail}"),
        }
    }
}

impl std::error::Error for ImportanceError {}

impl From<energon_domain::StorageError> for ImportanceError {
    fn from(error: energon_domain::StorageError) -> Self {
        Self::Storage(error)
    }
}

impl From<energon_domain::SpzError> for ImportanceError {
    fn from(error: energon_domain::SpzError) -> Self {
        match error {
            energon_domain::SpzError::Storage(e) => Self::Storage(e),
            other => Self::Spz(other.to_string()),
        }
    }
}

/// Accumulate deterministic transmittance-weighted contribution over statistical cameras.
pub fn compute_multiview_importance(
    gaussians: &Gaussians,
    camera_set: &ImportanceCameraSet,
) -> Result<ImportanceReport, ImportanceError> {
    compute_importance(gaussians, camera_set)
}

pub fn compute_importance(
    gaussians: &Gaussians,
    camera_set: &ImportanceCameraSet,
) -> Result<ImportanceReport, ImportanceError> {
    camera_set.validate()?;
    validate_gaussians(gaussians)?;
    let mut values = gaussians
        .active()
        .iter()?
        .map(|row| GaussianImportance {
            row,
            score: 0.,
            per_view: vec![0.; camera_set.statistical.len()],
        })
        .collect::<Vec<_>>();

    for (index, view) in camera_set.statistical.iter().enumerate() {
        accumulation::accumulate(gaussians, view.camera, index, &mut values)?;
    }

    Ok(ImportanceReport {
        camera_set: camera_set.clone(),
        gaussians: values,
        reduction: IMPORTANCE_REDUCTION,
    })
}

fn validate_gaussians(gaussians: &Gaussians) -> Result<(), ImportanceError> {
    if gaussians.active_count()? == 0 {
        return Err(ImportanceError::EmptyGaussianInput);
    }
    if gaussians.origin_shift().is_none() {
        return Err(ImportanceError::UnresolvedFrame);
    }
    for row in gaussians.active().iter()? {
        let (point, shift) = gaussians.world_parts(row)?;
        if !point
            .iter()
            .chain(shift.iter())
            .all(|value| value.is_finite())
        {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "center",
            });
        }
        let center = gaussians.center(row)?;
        if !center.iter().all(|value| value.is_finite()) {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "center",
            });
        }
        let scales = gaussians.log_scale(row)?;
        if !scales.iter().all(|value| value.is_finite()) {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "log_scale",
            });
        }
        let rotation = gaussians.rotation_wxyz(row)?;
        if !rotation.iter().all(|value| value.is_finite()) {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "rotation",
            });
        }
        let logit = gaussians.opacity_logit(row)?;
        if !logit.is_finite() {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "opacity",
            });
        }
        let dc = gaussians.sh_dc(row)?;
        if !dc.iter().all(|value| value.is_finite()) {
            return Err(ImportanceError::NonFiniteGaussian {
                row,
                field: "sh_dc",
            });
        }
        let rest = 3 * ((usize::from(gaussians.sh_degree()) + 1).pow(2) - 1);
        for component in 0..rest {
            let value = gaussians.sh_rest(row, component)?;
            if !value.is_finite() {
                return Err(ImportanceError::NonFiniteGaussian {
                    row,
                    field: "sh_rest",
                });
            }
        }
    }
    Ok(())
}

fn validate_view_id(id: &str) -> Result<(), ImportanceError> {
    if id.is_empty()
        || id.len() > 64
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return Err(ImportanceError::InvalidViewId(id.to_owned()));
    }
    Ok(())
}

fn validate_camera(
    camera: &Camera,
    set: ImportanceSet,
    index: usize,
) -> Result<(), ImportanceError> {
    if u64::from(camera.width) * u64::from(camera.height) > MAX_PIXELS
        || camera.width.max(camera.height) > 65535
    {
        return Err(ImportanceError::ResourceLimit(
            "camera dimensions exceed evaluator limit",
        ));
    }
    camera
        .view_to_clip()
        .map(|_| ())
        .map_err(|error| invalid_camera_from_failure(set, index, error))?;
    Ok(())
}

fn invalid_camera_from_failure(
    set: ImportanceSet,
    index: usize,
    error: Failure,
) -> ImportanceError {
    ImportanceError::InvalidCamera {
        set,
        index,
        detail: error.code().to_owned(),
    }
}

fn invalid_row(row: u32, detail: impl Into<String>) -> ImportanceError {
    ImportanceError::InvalidGaussian {
        row,
        detail: detail.into(),
    }
}

fn write_view(out: &mut String, view: &ImportanceView) -> Result<(), ImportanceError> {
    validate_view_id(&view.id)?;
    write!(out, "{{\"id\":\"{}\",\"camera\":", view.id)
        .map_err(|_| ImportanceError::Serialization("manifest formatting failed"))?;
    write_camera(out, view.camera)?;
    out.push('}');
    Ok(())
}

fn write_camera(out: &mut String, camera: Camera) -> Result<(), ImportanceError> {
    validate_camera(&camera, ImportanceSet::Statistical, 0)?;
    write!(out, "{{\"world_to_view\":[")
        .map_err(|_| ImportanceError::Serialization("manifest formatting failed"))?;
    for (index, column) in camera.world_to_view.cols.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write!(
            out,
            "[{}, {}, {}, {}]",
            column[0], column[1], column[2], column[3]
        )
        .map_err(|_| ImportanceError::Serialization("manifest formatting failed"))?;
    }
    out.push_str("],\"projection\":{");
    match camera.projection {
        Projection::Orthographic { height_m } => {
            write!(out, "\"kind\":\"orthographic\",\"height_m\":{height_m}")
                .map_err(|_| ImportanceError::Serialization("manifest formatting failed"))?;
        }
        Projection::Perspective { fov_y_radians } => {
            write!(
                out,
                "\"kind\":\"perspective\",\"fov_y_radians\":{fov_y_radians}"
            )
            .map_err(|_| ImportanceError::Serialization("manifest formatting failed"))?;
        }
    }
    write!(
        out,
        "}},\"near_m\":{},\"far_m\":{},\"width\":{},\"height\":{}}}",
        camera.near_m, camera.far_m, camera.width, camera.height
    )
    .map_err(|_| ImportanceError::Serialization("manifest formatting failed"))?;
    Ok(())
}

struct JsonCursor<'a> {
    input: &'a str,
    offset: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(input: &'a str) -> Self {
        Self { input, offset: 0 }
    }

    fn byte(&self) -> Option<u8> {
        self.input.as_bytes().get(self.offset).copied()
    }

    fn whitespace(&mut self) {
        while matches!(self.byte(), Some(b' ' | b'\n' | b'\r' | b'\t')) {
            self.offset += 1;
        }
    }

    fn expect(&mut self, value: char) -> Result<(), ImportanceError> {
        self.whitespace();
        if self.byte() == Some(value as u8) {
            self.offset += 1;
            Ok(())
        } else {
            Err(ImportanceError::Serialization("unexpected JSON delimiter"))
        }
    }

    fn comma(&mut self) -> Result<(), ImportanceError> {
        self.expect(',')
    }

    fn key(&mut self, key: &str) -> Result<(), ImportanceError> {
        self.string().and_then(|actual| {
            if actual == key {
                self.expect(':')
            } else {
                Err(ImportanceError::Serialization("unexpected JSON key"))
            }
        })
    }

    fn string(&mut self) -> Result<String, ImportanceError> {
        self.whitespace();
        self.expect('"')?;
        let start = self.offset;
        while let Some(byte) = self.byte() {
            if byte == b'"' {
                let value = self.input[start..self.offset].to_owned();
                self.offset += 1;
                if value.contains('\\') {
                    return Err(ImportanceError::Serialization(
                        "escaped strings are not canonical",
                    ));
                }
                return Ok(value);
            }
            if byte < 0x20 {
                return Err(ImportanceError::Serialization(
                    "control character in string",
                ));
            }
            self.offset += 1;
        }
        Err(ImportanceError::Serialization("unterminated JSON string"))
    }

    fn number<T: std::str::FromStr>(&mut self) -> Result<T, ImportanceError> {
        self.whitespace();
        let start = self.offset;
        while matches!(
            self.byte(),
            Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E')
        ) {
            self.offset += 1;
        }
        self.input[start..self.offset]
            .parse()
            .map_err(|_| ImportanceError::Serialization("invalid JSON number"))
    }

    fn u64(&mut self) -> Result<u64, ImportanceError> {
        self.number()
    }

    fn views(&mut self) -> Result<Vec<ImportanceView>, ImportanceError> {
        self.expect('[')?;
        let mut views = Vec::new();
        self.whitespace();
        if self.byte() == Some(b']') {
            self.offset += 1;
            return Ok(views);
        }
        loop {
            self.expect('{')?;
            self.key("id")?;
            let id = self.string()?;
            self.comma()?;
            self.key("camera")?;
            let camera = self.camera()?;
            self.expect('}')?;
            views.push(ImportanceView { id, camera });
            self.whitespace();
            match self.byte() {
                Some(b',') => self.offset += 1,
                Some(b']') => {
                    self.offset += 1;
                    break;
                }
                _ => return Err(ImportanceError::Serialization("invalid camera list")),
            }
        }
        Ok(views)
    }

    fn camera(&mut self) -> Result<Camera, ImportanceError> {
        self.expect('{')?;
        self.key("world_to_view")?;
        let mut cols = [[0.; 4]; 4];
        self.expect('[')?;
        for (index, column) in cols.iter_mut().enumerate() {
            self.expect('[')?;
            for (component, value) in column.iter_mut().enumerate() {
                *value = self.number()?;
                if component != 3 {
                    self.comma()?;
                }
            }
            self.expect(']')?;
            if index != 3 {
                self.comma()?;
            }
        }
        self.expect(']')?;
        self.comma()?;
        self.key("projection")?;
        self.expect('{')?;
        self.key("kind")?;
        let kind = self.string()?;
        self.comma()?;
        let projection = match kind.as_str() {
            "orthographic" => {
                self.key("height_m")?;
                Projection::Orthographic {
                    height_m: self.number()?,
                }
            }
            "perspective" => {
                self.key("fov_y_radians")?;
                Projection::Perspective {
                    fov_y_radians: self.number()?,
                }
            }
            _ => return Err(ImportanceError::Serialization("unknown projection kind")),
        };
        self.expect('}')?;
        self.comma()?;
        self.key("near_m")?;
        let near_m = self.number()?;
        self.comma()?;
        self.key("far_m")?;
        let far_m = self.number()?;
        self.comma()?;
        self.key("width")?;
        let width = self
            .u64()?
            .try_into()
            .map_err(|_| ImportanceError::Serialization("camera width does not fit u32"))?;
        self.comma()?;
        self.key("height")?;
        let height = self
            .u64()?
            .try_into()
            .map_err(|_| ImportanceError::Serialization("camera height does not fit u32"))?;
        self.expect('}')?;
        Ok(Camera {
            world_to_view: Mat4::from_cols(cols),
            projection,
            near_m,
            far_m,
            width,
            height,
        })
    }

    fn finish(&mut self) -> Result<(), ImportanceError> {
        self.whitespace();
        if self.offset == self.input.len() {
            Ok(())
        } else {
            Err(ImportanceError::Serialization("trailing JSON"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use energon_core::Column;
    use energon_domain::{GaussianColumns, Mat3, Mat4};

    fn cloud(logits: &[f32], centers: &[[f32; 3]]) -> Gaussians {
        let count = logits.len();
        let col = |value| Column::filled(count, value);
        Gaussians::new(
            0,
            GaussianColumns {
                centers: std::array::from_fn(|axis| {
                    Column::from_slice(&centers.iter().map(|p| p[axis]).collect::<Vec<_>>())
                }),
                log_scales: std::array::from_fn(|_| col(-2.)),
                rotations_wxyz: [col(1.), col(0.), col(0.), col(0.)],
                opacity_logits: Column::from_slice(logits),
                sh_dc: std::array::from_fn(|_| col(0.)),
                ..Default::default()
            },
        )
        .unwrap()
    }

    fn camera(id: &str, x: f64) -> ImportanceView {
        ImportanceView::new(
            id,
            Camera {
                world_to_view: Mat4::from_linear_translation(Mat3::IDENTITY, [x, 0., 0.]),
                projection: Projection::Orthographic { height_m: 2. },
                near_m: 1.,
                far_m: 8.,
                width: 1,
                height: 1,
            },
        )
        .unwrap()
    }

    #[test]
    fn manifest_is_canonical_and_replayable() {
        let set = ImportanceCameraSet::new(vec![camera("train-0", 0.)], vec![camera("test-0", 1.)])
            .unwrap();
        let json = set.to_json().unwrap();
        assert_eq!(ImportanceCameraSet::from_json(&json).unwrap(), set);
        assert!(ImportanceCameraSet::from_json(&(json + " ")).is_err());
    }

    #[test]
    fn transmittance_weighted_accumulation_is_exact_for_center_hits() {
        let mut g = cloud(&[0., 0.], &[[0., 0., -2.], [0., 0., -3.]]);
        g.set_log_scale(0, [0.; 3]).unwrap();
        g.set_log_scale(1, [0.; 3]).unwrap();
        let set = ImportanceCameraSet::new(vec![camera("train-0", 0.)], vec![]).unwrap();
        let report = compute_importance(&g, &set).unwrap();
        assert_eq!(report.gaussians[0].score, 0.5);
        assert_eq!(report.gaussians[1].score, 0.25);
    }

    #[test]
    fn pixel_centers_include_three_sigma_and_exclude_the_next_sample() {
        let mut g = cloud(&[0.], &[[0., 0., -2.]]);
        g.set_log_scale(0, [0.; 3]).unwrap();
        let mut view = camera("strip", 0.);
        view.camera.width = 9;
        view.camera.projection = Projection::Orthographic { height_m: 1. };
        let set = ImportanceCameraSet::new(vec![view], vec![]).unwrap();
        let report = compute_importance(&g, &set).unwrap();
        let expected: f64 = (-3..=3)
            .map(|x| 0.5 * (-0.5 * f64::from(x * x)).exp())
            .sum();
        assert!((report.gaussians[0].score - expected).abs() < 1e-6);
    }

    fn fixture() -> (Gaussians, ImportanceCameraSet) {
        let g = cloud(
            &[0., -1., 1.],
            &[[0., 0., -2.], [0.2, 0., -3.], [-0.1, 0., -2.]],
        );
        let set = ImportanceCameraSet::new(
            vec![camera("a", 0.), camera("b", -0.2), camera("c", 0.1)],
            vec![camera("held", -0.1)],
        )
        .unwrap();
        (g, set)
    }

    fn bits(g: &Gaussians, set: &ImportanceCameraSet) -> Vec<(u32, u64, Vec<u64>)> {
        compute_importance(g, set)
            .unwrap()
            .gaussians
            .into_iter()
            .map(|v| {
                assert_eq!(
                    v.score.to_bits(),
                    v.per_view.iter().fold(0_f64, |s, x| s + x).to_bits()
                );
                (
                    v.row,
                    v.score.to_bits(),
                    v.per_view.into_iter().map(f64::to_bits).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn adding_removing_and_moving_holdouts_leave_all_score_bits_unchanged() {
        let (g, mut set) = fixture();
        let initial = bits(&g, &set);
        set.holdout.push(camera("extra", 0.05));
        assert_eq!(initial, bits(&g, &set));
        set.holdout[0] = camera("held", 0.2);
        assert_eq!(initial, bits(&g, &set));
        set.holdout.clear();
        assert_eq!(initial, bits(&g, &set));
    }

    #[test]
    fn moving_only_a_statistical_pose_changes_scores_reproducibly() {
        let (g, mut set) = fixture();
        let initial = bits(&g, &set);
        set.statistical[0] = camera("a", 0.25);
        let changed = bits(&g, &set);
        assert_eq!(changed, bits(&g, &set));
        assert!(initial.iter().zip(changed).any(|(a, b)| a.1 != b.1));
    }

    #[test]
    fn permutation_only_reorders_terms_and_each_order_replays_bitwise() {
        let (g, mut set) = fixture();
        let initial = bits(&g, &set);
        for offset in 0..3 {
            let ordered = bits(&g, &set);
            assert_eq!(ordered, bits(&g, &set));
            let replay = ImportanceCameraSet::from_json(&set.to_json().unwrap()).unwrap();
            assert_eq!(ordered, bits(&g, &replay));
            for ((id, _, terms), (row, _, values)) in initial.iter().zip(ordered) {
                assert_eq!(*id, row);
                let mut expected = terms.clone();
                expected.rotate_left(offset);
                assert_eq!(expected, values);
            }
            set.statistical.rotate_left(1);
        }
    }

    #[test]
    fn aliases_and_invalid_holdout_matrices_are_rejected_before_replay() {
        let (g, mut set) = fixture();
        set.holdout[0] = camera("alias", -0.);
        assert!(matches!(
            set.validate(),
            Err(ImportanceError::DuplicatePose(_))
        ));
        set.holdout[0] = camera("a", 1.);
        assert!(matches!(
            set.validate(),
            Err(ImportanceError::DuplicateViewId(_))
        ));
        set.holdout[0].camera.world_to_view.cols[0][0] = f64::NAN;
        assert!(matches!(
            compute_importance(&g, &set),
            Err(ImportanceError::InvalidCamera {
                set: ImportanceSet::Holdout,
                ..
            })
        ));
    }

    #[test]
    fn physical_ties_clipping_and_tombstones_preserve_row_identity() {
        let mut g = cloud(
            &[0.; 6],
            &[
                [0., 0., -1.],
                [0., 0., -1.],
                [0., 0., -1.],
                [0., 0., -8.],
                [0., 0., 1.],
                [10., 0., -2.],
            ],
        );
        g.delete(1).unwrap();
        let mut view = camera("perspective", 0.);
        view.camera.projection = Projection::Perspective { fov_y_radians: 1. };
        let set = ImportanceCameraSet::new(vec![view], vec![]).unwrap();
        let report = compute_importance(&g, &set).unwrap();
        assert_eq!(
            report
                .gaussians
                .iter()
                .map(|v| (v.row, v.score))
                .collect::<Vec<_>>(),
            [(0, 0.5), (2, 0.25), (3, 0.), (4, 0.), (5, 0.)]
        );
    }

    #[test]
    #[ignore = "requires hardware Metal or Vulkan"]
    fn weights_explain_g3_color_depth_and_occlusion() {
        use crate::{GaussianMode, GaussianRequest, Headless};
        use energon_domain::{Object, Scene, SceneSnapshot};
        let mut gpu = Headless::open().unwrap();
        let set = ImportanceCameraSet::new(vec![camera("center", 0.)], vec![]).unwrap();
        // Reverse source depth order. A red front layer attenuates a green
        // rear layer. The last case takes the renderer's early-stop branch.
        for front in [0., 6.] {
            let mut g = cloud(
                &[0., front, 0.],
                &[[0., 0., -3.], [0., 0., -2.], [1., 0., -1.]],
            );
            g.set_sh_dc(0, [-2., 2., -2.]).unwrap();
            g.set_sh_dc(1, [2., -2., -2.]).unwrap();
            let scores = compute_importance(&g, &set).unwrap().gaussians;
            let (red, green) = (scores[1].score, scores[0].score);
            assert_eq!(scores[2].score, 0.);
            assert_eq!(green == 0., front == 6.);
            let mut scene = Scene::default();
            scene.insert(Object::Gaussians(g)).unwrap();
            let frame = gpu
                .render_gaussians(
                    &SceneSnapshot::new(1, scene),
                    GaussianRequest {
                        camera: set.statistical[0].camera,
                        revision: 1,
                        object: "g1",
                        mode: GaussianMode::Color,
                        selection: None,
                        heatmap: None,
                        upload_budget: 4096,
                        max_tile_references: 10,
                    },
                )
                .unwrap();
            let distance = (red * 2. + green * 3.) / (red + green);
            assert!((f64::from(frame.expected_depth_m[0]) - distance).abs() < 1e-5);
            for (code, contribution) in frame.pixels.rgba.iter().zip([red, green, 0.]) {
                let linear = contribution + (1. - red - green) * 0.125;
                let srgb = if linear <= 0.0031308 {
                    12.92 * linear
                } else {
                    1.055 * linear.powf(1. / 2.4) - 0.055
                };
                assert!((f64::from(*code) - 255. * srgb).abs() <= 1.);
            }
        }
    }

    #[test]
    fn structured_rejection_covers_empty_nonfinite_and_invalid_camera() {
        let empty = Gaussians::new(0, GaussianColumns::default()).unwrap();
        let set = ImportanceCameraSet::new(vec![camera("train-0", 0.)], vec![]).unwrap();
        assert_eq!(
            compute_importance(&empty, &set),
            Err(ImportanceError::EmptyGaussianInput)
        );
        let mut bad = cloud(&[0.], &[[0., 0., -2.]]);
        bad.set_opacity_logit(0, f32::NAN).unwrap();
        assert!(matches!(
            compute_importance(&bad, &set),
            Err(ImportanceError::NonFiniteGaussian {
                field: "opacity",
                ..
            })
        ));
        let bad_camera = ImportanceView {
            id: "train-bad".into(),
            camera: Camera {
                width: 0,
                ..camera("ok", 0.).camera
            },
        };
        assert!(matches!(
            ImportanceCameraSet::new(vec![bad_camera], vec![]),
            Err(ImportanceError::InvalidCamera { .. })
        ));
    }
}
