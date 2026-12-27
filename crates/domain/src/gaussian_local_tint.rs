//! Frozen-selection local edits of linear base RGB and activated opacity.
//!
//! SH0 represents linear color, not display sRGB. No transfer function or
//! view-dependent SH evaluation belongs here. G03 uses only R and alpha.
//! A unit gain leaves the stored channel alone, even for out-of-gamut DC.

use crate::selection::{Domain, FrozenSelection, SelectionError, SelectionIndex, Target, Write};
use crate::{Axis, Field, Object, SH_C0, SceneStore, linear_base_color_from_dc, logit, sigmoid};
use energon_core::Handle;
use energon_core::transaction::{Failure, Options, Outcome, Step};
use std::fmt;

/// Finite nonnegative multipliers. There is no implicit color-space conversion.
/// For an edited opacity the *result* must be in (1e-4, 1 - 1e-4) (§2.5).
/// Invalid alpha is rejected, never silently clipped to a finite logit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalTintConfig {
    pub linear_rgb_gain: [f64; 3],
    pub alpha_gain: f64,
}

impl Default for LocalTintConfig {
    fn default() -> Self {
        Self {
            linear_rgb_gain: [1.1, 1.0, 1.0],
            alpha_gain: 0.8,
        }
    }
}

impl LocalTintConfig {
    fn validate(self) -> Result<(), LocalTintError> {
        if self
            .linear_rgb_gain
            .into_iter()
            .chain([self.alpha_gain])
            .any(|g| !g.is_finite() || g < 0.0)
        {
            return Err(LocalTintError::InvalidGain);
        }
        Ok(())
    }
}

/// A missing value means no write, including targets that round to the input.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalTintEdit {
    pub row: u32,
    pub sh_dc: [Option<f32>; 3],
    pub opacity_logit: Option<f32>,
    pub clamped_rgb: [bool; 3],
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct LocalTintStats {
    pub selected: usize,
    pub changed: usize,
    /// Count each member once, even if several channels were clipped.
    pub clamped: usize,
    /// R, G, B, alpha. Invalid alpha aborts the edit, so its count is always zero.
    pub clamped_rgba: [usize; 4],
}

impl LocalTintStats {
    fn record(&mut self, edit: &LocalTintEdit) {
        self.selected += 1;
        self.changed +=
            usize::from(edit.opacity_logit.is_some() || edit.sh_dc.iter().any(Option::is_some));
        self.clamped += usize::from(edit.clamped_rgb.contains(&true));
        for (count, clipped) in self.clamped_rgba.iter_mut().zip(edit.clamped_rgb) {
            *count += usize::from(clipped);
        }
    }
}

/// Only this module can construct an edit plan. It holds no scene pages.
#[derive(Debug, Clone)]
pub struct LocalTintPreview {
    selection: FrozenSelection,
    source_scene_rev: u64,
    edits: Vec<LocalTintEdit>,
    stats: LocalTintStats,
}

impl LocalTintPreview {
    pub fn selection(&self) -> &FrozenSelection {
        &self.selection
    }

    pub fn stats(&self) -> LocalTintStats {
        self.stats
    }

    pub fn source_scene_rev(&self) -> u64 {
        self.source_scene_rev
    }

    pub fn edits(&self) -> &[LocalTintEdit] {
        &self.edits
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct LocalTintCommit {
    pub stats: LocalTintStats,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LocalTintError {
    InvalidGain,
    InvalidValue { row: u32, field: &'static str },
    InvalidAlpha { row: u32, alpha: f64 },
    Selection(SelectionError),
    Transaction(Failure),
}

impl fmt::Display for LocalTintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidGain => f.write_str("local tint gains must be finite and nonnegative"),
            Self::InvalidValue { row, field } => write!(f, "invalid {field} at row {row}"),
            Self::InvalidAlpha { row, alpha } => {
                write!(
                    f,
                    "edited alpha at row {row} is outside (0.0001, 0.9999): {alpha}"
                )
            }
            Self::Selection(error) => write!(f, "selection error: {error:?}"),
            Self::Transaction(error) => write!(f, "transaction error: {error:?}"),
        }
    }
}

impl std::error::Error for LocalTintError {}

impl From<SelectionError> for LocalTintError {
    fn from(error: SelectionError) -> Self {
        Self::Selection(error)
    }
}

impl From<Failure> for LocalTintError {
    fn from(error: Failure) -> Self {
        Self::Transaction(error)
    }
}

fn plan_row(
    row: u32,
    dc: [f32; 3],
    opacity: f32,
    config: LocalTintConfig,
) -> Result<LocalTintEdit, LocalTintError> {
    let invalid_dc = LocalTintError::InvalidValue { row, field: "f_dc" };
    let linear = linear_base_color_from_dc(dc.map(f64::from)).map_err(|_| invalid_dc.clone())?;
    let mut sh_dc = [None; 3];
    let mut clamped_rgb = [false; 3];
    for (i, gain) in config.linear_rgb_gain.into_iter().enumerate() {
        if gain == 1.0 {
            continue;
        }
        let scaled = linear[i] * gain;
        if !scaled.is_finite() {
            return Err(invalid_dc);
        }
        let target = scaled.clamp(0.0, 1.0);
        clamped_rgb[i] = target != scaled;
        if target != linear[i] {
            // Invert SH0 only for affected channels. In particular, keep
            // signed zeros and sub-ULP input DC intact on the other axes.
            let value = ((target - 0.5) / SH_C0) as f32;
            sh_dc[i] = (value != dc[i]).then_some(value);
        }
    }

    let alpha = sigmoid(f64::from(opacity)).map_err(|_| LocalTintError::InvalidValue {
        row,
        field: "opacity",
    })?;
    let opacity_logit = if config.alpha_gain == 1.0 {
        None
    } else {
        let scaled = alpha * config.alpha_gain;
        if !(scaled > 1e-4 && scaled < 1.0 - 1e-4) {
            return Err(LocalTintError::InvalidAlpha { row, alpha: scaled });
        }
        let value =
            logit(scaled).map_err(|_| LocalTintError::InvalidAlpha { row, alpha: scaled })? as f32;
        (scaled != alpha && value != opacity).then_some(value)
    };
    Ok(LocalTintEdit {
        row,
        sh_dc,
        opacity_logit,
        clamped_rgb,
    })
}

/// Resolve the frozen IDs and read the asset from the same immutable root.
pub fn preview_local_tint(
    store: &SceneStore,
    object: Handle,
    selection: &FrozenSelection,
    config: LocalTintConfig,
) -> Result<LocalTintPreview, LocalTintError> {
    config.validate()?;
    let root = store.snapshot();
    let index = SelectionIndex::at(&root, object, Domain::Gaussian)?;
    let target = index.resolve(selection, Write::AllowEmptyColorEdit)?;
    let Object::Gaussians(gs) = root
        .state()
        .objects()
        .get(object)
        .map_err(SelectionError::from)?
    else {
        return Err(SelectionError::InvalidDomain.into());
    };
    let mut preview = LocalTintPreview {
        selection: selection.clone(),
        source_scene_rev: root.state().rev(),
        edits: Vec::new(),
        stats: LocalTintStats::default(),
    };
    if let Target::Members(members) = target {
        preview.edits.reserve(members.len());
        for row in members.iter() {
            let dc = gs.sh_dc(row).map_err(SelectionError::from)?;
            let opacity = gs.opacity_logit(row).map_err(SelectionError::from)?;
            let edit = plan_row(row, dc, opacity, config)?;
            preview.stats.record(&edit);
            preview.edits.push(edit);
        }
    }
    Ok(preview)
}

/// Revalidate the frozen binding. Both revision fences are checked again by
/// the transaction at publication, including for empty or identity edits.
pub fn commit_local_tint(
    store: &SceneStore,
    object: Handle,
    preview: &LocalTintPreview,
) -> Result<LocalTintCommit, LocalTintError> {
    let root = store.snapshot();
    SelectionIndex::at(&root, object, Domain::Gaussian)?
        .resolve(&preview.selection, Write::AllowEmptyColorEdit)?;
    let mut tx = store.begin(
        Options {
            if_rev: Some(preview.source_scene_rev),
            reserve_bytes: 0,
            budget_bytes: usize::MAX,
        },
        &[
            Step::On(object, preview.selection.binding().rev),
            Step::Action,
        ],
    )?;
    tx.step(|_| Ok(()))?;
    tx.step(|editor| {
        for edit in &preview.edits {
            for (axis, value) in [Axis::X, Axis::Y, Axis::Z].into_iter().zip(edit.sh_dc) {
                if let Some(value) = value {
                    editor.write(Field::ShDc(axis), edit.row, value)?;
                }
            }
            if let Some(value) = edit.opacity_logit {
                editor.write(Field::OpacityLogit, edit.row, value)?;
            }
        }
        Ok(())
    })?;
    Ok(LocalTintCommit {
        stats: preview.stats,
        outcome: tx.commit()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_color_endpoints_are_not_clipped_and_negative_base_is_clipped() {
        let config = LocalTintConfig {
            linear_rgb_gain: [0.0, 2.0, 0.5],
            alpha_gain: 1.0,
        };
        let edit = plan_row(0, [0.0, 0.0, -2.0], 0.0, config).unwrap();
        assert_eq!(edit.clamped_rgb, [false, false, true]);
        for (value, expected) in edit.sh_dc.into_iter().zip([0.0, 1.0, 0.0]) {
            let actual = 0.5 + f64::from(value.unwrap()) / (4.0 * std::f64::consts::PI).sqrt();
            assert!((actual - expected).abs() < 1e-7);
        }
    }

    #[test]
    fn alpha_guard_is_open_and_identity_does_not_round_trip() {
        let mut config = LocalTintConfig {
            linear_rgb_gain: [1.0; 3],
            alpha_gain: 1.0,
        };
        for stored in [-1000.0, -0.0, 1000.0] {
            let edit = plan_row(0, [-0.0, 1e-30, 4.0], stored, config).unwrap();
            assert_eq!(edit.sh_dc, [None; 3]);
            assert_eq!(edit.opacity_logit, None);
        }
        for alpha in [0.0, 1e-4, 0.9999, 1.0, 1.1] {
            config.alpha_gain = 2.0 * alpha;
            assert_eq!(
                plan_row(0, [0.0; 3], 0.0, config),
                Err(LocalTintError::InvalidAlpha { row: 0, alpha })
            );
        }
        for alpha in [0.00011, 0.99989] {
            config.alpha_gain = 2.0 * alpha;
            assert!(
                plan_row(0, [0.0; 3], 0.0, config)
                    .unwrap()
                    .opacity_logit
                    .is_some()
            );
        }
    }
}
