use crate::{Camera, ImportanceCameraSet, ImportanceError, ImportanceView, Projection};
use energon_core::coord::{cross3, normalize3};
use energon_domain::{Mat3, Mat4};
const SIDE: u32 = super::SIDE as u32;

fn camera(id: &str, direction: [i32; 3]) -> Result<ImportanceView, ImportanceError> {
    let back = normalize3(direction.map(f64::from))
        .map_err(|_| ImportanceError::Serialization("invalid camera basis"))?;
    let up = if back[1].abs() == 1. {
        [0., 0., 1.]
    } else {
        [0., 1., 0.]
    };
    let right = normalize3(cross3(up, back))
        .map_err(|_| ImportanceError::Serialization("invalid camera basis"))?;
    let rotation = Mat3::from_rows([right, cross3(back, right), back]);
    let mut translation = rotation.mul_vec3([-0.4, -0.4, -0.5]);
    translation[2] -= 9.;
    ImportanceView::new(
        id,
        Camera {
            world_to_view: Mat4::from_linear_translation(rotation, translation),
            projection: Projection::Orthographic { height_m: 1.8 },
            near_m: 1.,
            far_m: 17.,
            width: SIDE,
            height: SIDE,
        },
    )
}

/// The original L1 manifest, also used for the G04 reference scene.
pub fn reference_cameras() -> Result<ImportanceCameraSet, ImportanceError> {
    let statistical = [
        ("ppp", [1, 1, 1]),
        ("ppn", [1, 1, -1]),
        ("pnp", [1, -1, 1]),
        ("pnn", [1, -1, -1]),
        ("npp", [-1, 1, 1]),
        ("npn", [-1, 1, -1]),
        ("nnp", [-1, -1, 1]),
        ("nnn", [-1, -1, -1]),
    ];
    let holdout = [
        ("px", [1, 0, 0]),
        ("nx", [-1, 0, 0]),
        ("py", [0, 1, 0]),
        ("ny", [0, -1, 0]),
        ("pz", [0, 0, 1]),
        ("nz", [0, 0, -1]),
    ];
    ImportanceCameraSet::new(
        statistical
            .into_iter()
            .map(|(id, dir)| camera(id, dir))
            .collect::<Result<_, _>>()?,
        holdout
            .into_iter()
            .map(|(id, dir)| camera(id, dir))
            .collect::<Result<_, _>>()?,
    )
}
