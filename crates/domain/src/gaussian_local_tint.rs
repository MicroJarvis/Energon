//! Frozen-selection, transactional G03 local tinting for Gaussian SH0/DC and opacity.
//!
//! The operation evaluates the linear base red channel from SH0, applies a gain and
//! clamps only that channel to `[0, 1]`. Opacity is activated from its stored logit,
//! multiplied in alpha space, and converted back to a logit. Higher-order SH, all
//! spatial columns, green/blue DC, and rows outside the frozen selection are never
//! written.

use crate::selection::{FrozenSelection, SelectionError, SelectionIndex, Target, Write};
use crate::{
    Field, Gaussians, SceneStore, dc_from_linear_base_color, linear_base_color_from_dc, logit,
    sigmoid,
};
use energon_core::transaction::{Failure, Fault, Options, Outcome, Step, UnchangedReason};
use energon_core::{Handle, Object};
use std::fmt;

/// G03's physical-space gains. Both gains must be finite and strictly positive.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalTintConfig {
    /// Multiplicative gain applied to the linear base red channel before clamping.
    pub linear_red_gain: f64,
    /// Multiplicative gain applied to activated opacity alpha before logit storage.
    pub alpha_gain: f64,
}

impl Default for LocalTintConfig {
    fn default() -> Self {
        Self {
            linear_red_gain: 1.1,
            alpha_gain: 0.8,
        }
    }
}

impl LocalTintConfig {
    fn validate(self) -> Result<Self, LocalTintError> {
        if !self.linear_red_gain.is_finite()
            || !self.alpha_gain.is_finite()
            || self.linear_red_gain <= 0.0
            || self.alpha_gain <= 0.0
        {
            return Err(LocalTintError::InvalidGain);
        }
        Ok(self)
    }
}

/// The exact f32 values to be written for one selected physical row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LocalTintEdit {
    pub row: u32,
    pub sh_dc_red: f32,
    pub opacity_logit: f32,
    pub red_clamped: bool,
    pub red_changed: bool,
    pub opacity_changed: bool,
}

/// Read-only preview. It owns no scene pages and performs no transaction writes.
#[derive(Debug, Clone)]
pub struct LocalTintPreview {
    selection: FrozenSelection,
    source_scene_rev: u64,
    config: LocalTintConfig,
    edits: Vec<LocalTintEdit>,
    selected: usize,
    changed: usize,
    red_clamped: usize,
}

impl LocalTintPreview {
    pub fn selection(&self) -> &FrozenSelection {
        &self.selection
    }

    pub fn members(&self) -> impl Iterator<Item = u32> + '_ {
        self.selection.members().iter()
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn changed(&self) -> usize {
        self.changed
    }

    pub fn red_clamped(&self) -> usize {
        self.red_clamped
    }

    pub fn source_scene_rev(&self) -> u64 {
        self.source_scene_rev
    }

    pub fn config(&self) -> LocalTintConfig {
        self.config
    }

    pub fn edits(&self) -> &[LocalTintEdit] {
        &self.edits
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct LocalTintCommit {
    pub changed: usize,
    pub red_clamped: usize,
    pub outcome: Outcome,
}

#[derive(Debug, Clone, PartialEq)]
pub enum LocalTintError {
    InvalidGain,
    InvalidValue { row: u32, field: &'static str },
    InvalidAlpha { row: u32, alpha: f64 },
    InvalidStoredValue { row: u32, field: &'static str },
    Selection(SelectionError),
    Transaction(Failure),
}

impl fmt::Display for LocalTintError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidGain => {
                f.write_str("local tint gains must be finite and strictly positive")
            }
            Self::InvalidValue { row, field } => write!(f, "invalid {field} at row {row}"),
            Self::InvalidAlpha { row, alpha } => {
                write!(f, "alpha at row {row} is outside (0, 1): {alpha}")
            }
            Self::InvalidStoredValue { row, field } => {
                write!(f, "stored {field} at row {row} is not representable as f32")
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

/// Preview a local tint against a frozen Gaussian selection.
///
/// `gaussians` must be the object borrowed from the same root used to build
/// `index`. The selection binding is checked for object, session, domain,
/// object revision, topology revision, and ordered deduplicated active members.
pub fn preview_local_tint(
    index: &mut SelectionIndex<'_>,
    gaussians: &Gaussians,
    selection: &FrozenSelection,
    source_scene_rev: u64,
    config: LocalTintConfig,
) -> Result<LocalTintPreview, LocalTintError> {
    let config = config.validate()?;
    let bound = index.bound_gaussians()?;
    if !std::ptr::eq(bound, gaussians) {
        return Err(LocalTintError::Selection(SelectionError::StaleSelection));
    }
    let members = match index.resolve(selection, Write::AllowEmptyColorEdit)? {
        Target::Members(members) => members,
        Target::Unchanged => {
            return Ok(LocalTintPreview {
                selection: selection.clone(),
                source_scene_rev,
                config,
                edits: Vec::new(),
                selected: 0,
                changed: 0,
                red_clamped: 0,
            });
        }
    };

    let mut edits = Vec::with_capacity(members.len());
    let mut changed = 0;
    let mut red_clamped = 0;
    for row in members.iter() {
        let dc = gaussians
            .sh_dc(row)
            .map_err(|_| LocalTintError::InvalidValue { row, field: "f_dc" })?;
        let stored_opacity =
            gaussians
                .opacity_logit(row)
                .map_err(|_| LocalTintError::InvalidValue {
                    row,
                    field: "opacity",
                })?;
        let dc64 = dc.map(f64::from);
        let linear = linear_base_color_from_dc(dc64)
            .map_err(|_| LocalTintError::InvalidValue { row, field: "f_dc" })?;
        let scaled_red = linear[0] * config.linear_red_gain;
        if !scaled_red.is_finite() {
            return Err(LocalTintError::InvalidValue {
                row,
                field: "linear_red",
            });
        }
        let red = scaled_red.clamp(0.0, 1.0);
        let is_clamped = red != scaled_red;
        let next_dc = dc_from_linear_base_color([red, linear[1], linear[2]])
            .map_err(|_| LocalTintError::InvalidValue { row, field: "f_dc" })?;
        let next_dc_red = next_dc[0] as f32;
        if !next_dc_red.is_finite() {
            return Err(LocalTintError::InvalidStoredValue {
                row,
                field: "f_dc_0",
            });
        }

        let alpha =
            sigmoid(f64::from(stored_opacity)).map_err(|_| LocalTintError::InvalidValue {
                row,
                field: "opacity",
            })?;
        let next_alpha = alpha * config.alpha_gain;
        if !next_alpha.is_finite() || next_alpha <= 0.0 || next_alpha >= 1.0 {
            return Err(LocalTintError::InvalidAlpha {
                row,
                alpha: next_alpha,
            });
        }
        let next_logit = logit(next_alpha).map_err(|_| LocalTintError::InvalidAlpha {
            row,
            alpha: next_alpha,
        })?;
        let next_opacity = next_logit as f32;
        if !next_opacity.is_finite() {
            return Err(LocalTintError::InvalidStoredValue {
                row,
                field: "opacity",
            });
        }
        let red_changed = next_dc_red.to_bits() != dc[0].to_bits();
        let opacity_changed = next_opacity.to_bits() != stored_opacity.to_bits();
        let row_changed = red_changed || opacity_changed;
        changed += usize::from(row_changed);
        red_clamped += usize::from(is_clamped);
        edits.push(LocalTintEdit {
            row,
            sh_dc_red: next_dc_red,
            opacity_logit: next_opacity,
            red_clamped: is_clamped,
            red_changed,
            opacity_changed,
        });
    }
    Ok(LocalTintPreview {
        selection: selection.clone(),
        source_scene_rev,
        config,
        selected: members.len(),
        changed,
        red_clamped,
        edits,
    })
}

/// Store-aware preview that obtains the Gaussian object and selection index from one root.
pub fn preview_local_tint_at(
    store: &SceneStore,
    object: Handle,
    selection: &FrozenSelection,
    config: LocalTintConfig,
) -> Result<LocalTintPreview, LocalTintError> {
    let root = store.snapshot();
    let Object::Gaussians(gaussians) = root
        .state()
        .objects()
        .get(object)
        .map_err(|_| LocalTintError::Selection(SelectionError::StaleSelection))?
    else {
        return Err(LocalTintError::Selection(SelectionError::InvalidDomain));
    };
    let mut index = SelectionIndex::at(&root, object, energon_core::selection::Domain::Gaussian)?;
    preview_local_tint(&mut index, gaussians, selection, root.state().rev(), config)
}

/// Commit exactly the preview's members and values through one atomic transaction.
/// The scene revision fence and frozen selection binding are checked before any write.
pub fn commit_local_tint(
    store: &SceneStore,
    object: Handle,
    preview: &LocalTintPreview,
) -> Result<LocalTintCommit, LocalTintError> {
    let root = store.snapshot();
    if root.state().rev() != preview.source_scene_rev {
        return Err(LocalTintError::Transaction(Failure {
            fault: Fault::StaleRev,
            step: 1,
            object: None,
            disposition: energon_core::transaction::Disposition::Aborted,
        }));
    }
    let Object::Gaussians(gaussians) = root
        .state()
        .objects()
        .get(object)
        .map_err(|_| LocalTintError::Selection(SelectionError::StaleSelection))?
    else {
        return Err(LocalTintError::Selection(SelectionError::InvalidDomain));
    };
    let mut index = SelectionIndex::at(&root, object, energon_core::selection::Domain::Gaussian)?;
    let members = match index.resolve(&preview.selection, Write::AllowEmptyColorEdit)? {
        Target::Members(members) => members,
        Target::Unchanged => {
            return Ok(LocalTintCommit {
                changed: 0,
                red_clamped: 0,
                outcome: Outcome::Unchanged(UnchangedReason::NoWrites),
            });
        }
    };
    if members.len() != preview.edits.len()
        || !members
            .iter()
            .zip(&preview.edits)
            .all(|(row, edit)| row == edit.row)
    {
        return Err(LocalTintError::Selection(SelectionError::StaleSelection));
    }
    // Recalculate against the current root and compare bitwise. This protects
    // against any caller retaining a forged or externally altered preview even
    // when the selection itself still validates.
    let checked = preview_local_tint(
        &mut index,
        gaussians,
        &preview.selection,
        preview.source_scene_rev,
        preview.config,
    )?;
    if checked.edits != preview.edits {
        return Err(LocalTintError::Selection(SelectionError::StaleSelection));
    }
    let rev = preview.selection.binding().rev;
    let mut tx = store.begin(
        Options {
            if_rev: Some(preview.source_scene_rev),
            reserve_bytes: 0,
            budget_bytes: usize::MAX,
        },
        &[Step::On(object, rev), Step::Action],
    )?;
    tx.step(|_| Ok(()))?;
    tx.step(|editor| {
        for edit in &preview.edits {
            if edit.red_changed {
                editor.write(Field::ShDc(energon_core::Axis::X), edit.row, edit.sh_dc_red)?;
            }
            if edit.opacity_changed {
                editor.write(Field::OpacityLogit, edit.row, edit.opacity_logit)?;
            }
        }
        Ok::<_, Fault>(())
    })?;
    let outcome = tx.commit()?;
    Ok(LocalTintCommit {
        changed: preview.changed,
        red_clamped: preview.red_clamped,
        outcome,
    })
}

/// Alias retaining the store-aware naming used by other domain operations.
pub fn commit_local_tint_at(
    store: &SceneStore,
    object: Handle,
    preview: &LocalTintPreview,
) -> Result<LocalTintCommit, LocalTintError> {
    commit_local_tint(store, object, preview)
}
