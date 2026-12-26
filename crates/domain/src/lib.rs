//! Domain contracts and borrowed display inputs. Authoritative storage stays on the CPU.

pub mod gaussian;
pub mod ply;

pub use energon_core::{
    Axis, AxisConvention, CANONICAL_FORWARD, CANONICAL_HANDEDNESS, CANONICAL_UNIT, CANONICAL_UP,
    ContractError, ContractStage, FrameMetadata, Handedness, LengthUnit, Mat3, Mat4, SignedAxis,
    Snapshot, SourceTransform, coord, error,
};
pub use gaussian::{
    GaussianSample, LogScale, OpacityLogit, QUATERNION_MIN_NORM, QuaternionWxyz, SH_C0,
    SH0_REST_PER_CHANNEL, SH1_REST_PER_CHANNEL, SH2_REST_PER_CHANNEL, SH3_REST_PER_CHANNEL,
    SH3_REST_TOTAL_RGB, ShDegree, ShRotation, dc_from_linear_base_color, eval_sh_basis,
    eval_sh_channel, eval_sh_raw_channel, eval_sh_rgb, linear_base_color_from_dc, logit, sigmoid,
};
pub use ply::{
    FrameRequirement, ObjValidationSummary, PlyAssetKind, PlyElement, PlyFormat, PlyHeader,
    PlyProperty, PlyScalarType, PlyShPolicy, PlyValidationSummary, classify_ply_header,
    parse_ply_header, validate_header_uniqueness, validate_obj_indices, validate_ply_bytes,
};

pub type DisplaySnapshot<'a> = Snapshot<DisplayColumns<'a>>;

#[derive(Default)]
pub struct DisplayColumns<'a> {
    pub mesh_positions: &'a [[f32; 3]],
    pub gs_centers: &'a [[f32; 3]],
}

impl DisplayColumns<'_> {
    pub fn counts(&self) -> (usize, usize) {
        (self.mesh_positions.len(), self.gs_centers.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_mesh_and_gaussians_separately() {
        let columns = DisplayColumns {
            mesh_positions: &[[0.0; 3]; 3],
            gs_centers: &[[1.0; 3]],
        };
        assert_eq!(columns.counts(), (3, 1));
    }
}
