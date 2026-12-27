//! Right-handed metres, +Y up, camera looking along local -Z. Column vectors,
//! column-major matrices. NDC depth increases from 0 (near) to 1 (far).
use crate::Failure;
use energon_domain::{Mat3, Mat4};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Projection {
    Orthographic { height_m: f64 },
    Perspective { fov_y_radians: f64 },
}

/// One tile. The compositor owns its offset in the final image.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub world_to_view: Mat4,
    pub projection: Projection,
    pub near_m: f64,
    pub far_m: f64,
    pub width: u32,
    pub height: u32,
}

/// Four vec4 rows matching the shader: clip X, clip Y, positive view
/// distance, then (near, far, clip Z slope, perspective flag).
pub(crate) type CameraUniform = [[f32; 4]; 4];

// F5 returns a source-derived world component or an edited local component
// plus its offset, independently per axis. Transform the large terms together
// so the camera translation cancels before adding small local edits.
pub(crate) fn view_center(view: &Mat4, point: [f64; 3], shift: [f64; 3]) -> [f64; 3] {
    if shift == [0.; 3] {
        return view.mul_point3(point);
    }
    let mut base = point;
    let mut local = [0.; 3];
    for i in 0..3 {
        if shift[i] != 0. {
            base[i] = shift[i];
            local[i] = point[i];
        }
    }
    let base = view.mul_point3(base);
    let delta = view.mul_vec3(local);
    std::array::from_fn(|i| base[i] + delta[i])
}

impl Camera {
    /// Both G4 layers upload the same camera-space positions and projection.
    pub(crate) fn projection_uniform(self) -> Result<CameraUniform, Failure> {
        Self {
            world_to_view: Mat4::IDENTITY,
            ..self
        }
        .uniform([0.; 3])
    }

    /// Validate the camera and derive the projection for the effective f32 planes.
    pub fn view_to_clip(self) -> Result<Mat4, Failure> {
        use Failure::InvalidCamera;
        if self.width == 0 || self.height == 0 {
            return Err(InvalidCamera("viewport width and height must be positive"));
        }
        let view = self.world_to_view;
        let rotation = view.linear();
        if !view.is_affine(0.)
            || rotation.orthogonality_error() > 1e-6
            || (rotation.determinant() - 1.).abs() > 1e-6
        {
            return Err(InvalidCamera(
                "world_to_view must be a finite rigid right-handed transform",
            ));
        }
        if !(0. < self.near_m && self.near_m < self.far_m && self.far_m.is_finite()) {
            return Err(InvalidCamera("expected finite 0 < near_m < far_m"));
        }
        // Derive the slope and offset from the same planes the shader tests.
        // Rounding a narrow interval's endpoints can change its width substantially.
        let (n, f) = (self.near_m as f32, self.far_m as f32);
        if !n.is_normal() || !f.is_normal() || n >= f {
            return Err(InvalidCamera("projection exceeds f32 range or precision"));
        }
        let (n, f) = (f64::from(n), f64::from(f));
        let dz = 1. / (n - f);
        let (y, z, w, offset) = match self.projection {
            Projection::Orthographic { height_m } if height_m > 0. && height_m.is_finite() => {
                (2. / height_m, dz, 0., 1.)
            }
            Projection::Perspective { fov_y_radians }
                if fov_y_radians > 0. && fov_y_radians < std::f64::consts::PI =>
            {
                (1. / (0.5 * fov_y_radians).tan(), f * dz, -1., 0.)
            }
            _ => {
                return Err(InvalidCamera(
                    "expected finite height_m > 0 or 0 < fov_y_radians < pi",
                ));
            }
        };
        let x = y * self.height as f64 / self.width as f64;
        if ![x, y, z, n * z].iter().all(|v| (*v as f32).is_normal()) {
            return Err(InvalidCamera("projection exceeds f32 range or precision"));
        }
        Ok(Mat4::from_cols([
            [x, 0., 0., 0.],
            [0., y, 0., 0.],
            [0., 0., z, w],
            [0., 0., n * z, offset],
        ]))
    }

    fn local_to_view(self, origin_m: [f64; 3]) -> Mat4 {
        let local = Mat4::from_linear_translation(Mat3::IDENTITY, origin_m);
        self.world_to_view.mul_mat(&local)
    }

    /// Conventional column-major projection for replay. Do not use the
    /// independently rounded Z slope and offset for clip-plane decisions.
    pub fn local_to_clip(self, origin_m: [f64; 3]) -> Result<[[f32; 4]; 4], Failure> {
        let projection = self.view_to_clip()?;
        let matrix = projection.mul_mat(&self.local_to_view(origin_m));
        let cols = matrix.cols.map(|col| col.map(|x| x as f32));
        if !cols.iter().flatten().all(|x| x.is_finite()) {
            return Err(Failure::InvalidCamera("local_to_clip overflows f32"));
        }
        Ok(cols)
    }

    pub(crate) fn uniform(self, origin_m: [f64; 3]) -> Result<CameraUniform, Failure> {
        let projection = self.view_to_clip()?;
        let view = self.local_to_view(origin_m);
        let clip = projection.mul_mat(&view);
        let rows = [
            clip.cols.map(|col| col[0] as f32),
            clip.cols.map(|col| col[1] as f32),
            view.cols.map(|col| -col[2] as f32),
            [
                self.near_m as f32,
                self.far_m as f32,
                -projection.cols[2][2] as f32,
                -projection.cols[2][3] as f32,
            ],
        ];
        if !rows.iter().flatten().all(|x| x.is_finite()) {
            return Err(Failure::InvalidCamera("camera uniform overflows f32"));
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAMERA: Camera = Camera {
        width: 384,
        height: 384,
        near_m: 1.,
        far_m: 17.,
        projection: Projection::Orthographic { height_m: 6. },
        world_to_view: Mat4::IDENTITY,
    };

    #[test]
    fn projection_depth_aspect_and_rebased_translation() {
        let ortho = CAMERA.view_to_clip().unwrap();
        assert_eq!(ortho.mul_point3([3., -3., -1.]), [1., -1., 0.]);
        assert_eq!(ortho.mul_point3([0., 0., -17.]), [0., 0., 1.]);
        let perspective = Camera {
            projection: Projection::Perspective {
                fov_y_radians: std::f64::consts::FRAC_PI_2,
            },
            width: 768,
            ..CAMERA
        }
        .view_to_clip()
        .unwrap();
        for (d, z) in [(1., 0.), (17., 1.)] {
            let clip = perspective.mul_point3([2. * d, d, -d]);
            let w = -d * perspective.cols[2][3] + perspective.cols[3][3];
            assert_eq!(w, d);
            assert!((clip[0] / w - 1.).abs() < 1e-12 && (clip[1] / w - 1.).abs() < 1e-12);
            assert_eq!(clip[2] / w, z);
        }
        let view = Mat4::from_linear_translation(Mat3::IDENTITY, [-1e10, 0., -8.]);
        let matrix = Camera {
            world_to_view: view,
            ..CAMERA
        }
        .local_to_clip([1e10 + 3., 0., 0.])
        .unwrap();
        assert_eq!(matrix[3], [1., 0., 7. / 16., 1.]);
    }

    #[test]
    fn replay_and_uniform_share_the_uploaded_interval() {
        let u = 2_f64.powi(-26);
        for projection in [
            CAMERA.projection,
            Projection::Perspective {
                fov_y_radians: std::f64::consts::FRAC_PI_2,
            },
        ] {
            let camera = Camera {
                near_m: 1. + 3. * u,
                far_m: 1. + 21. * u,
                projection,
                ..CAMERA
            };
            let effective = Camera {
                near_m: 1.,
                far_m: 1. + 24. * u,
                ..camera
            };
            let origin = [1., 2., 3.];
            assert_eq!(
                camera.view_to_clip().unwrap(),
                effective.view_to_clip().unwrap()
            );
            assert_eq!(
                camera.local_to_clip(origin).unwrap(),
                effective.local_to_clip(origin).unwrap()
            );
            assert_eq!(
                camera.uniform(origin).unwrap(),
                effective.uniform(origin).unwrap()
            );
        }
    }

    #[test]
    fn invalid_camera_never_produces_a_matrix() {
        for camera in [
            Camera { width: 0, ..CAMERA },
            Camera {
                height: 0,
                ..CAMERA
            },
            Camera {
                near_m: 0.,
                ..CAMERA
            },
            Camera {
                near_m: -1.,
                ..CAMERA
            },
            Camera {
                near_m: 17.,
                ..CAMERA
            },
            Camera {
                near_m: 18.,
                ..CAMERA
            },
            Camera {
                near_m: f64::NAN,
                ..CAMERA
            },
            Camera {
                far_m: f64::INFINITY,
                ..CAMERA
            },
            Camera {
                far_m: 1. + f64::EPSILON,
                ..CAMERA
            },
        ] {
            assert!(matches!(
                camera.view_to_clip(),
                Err(Failure::InvalidCamera(_))
            ));
        }
        for value in [0., -1., f64::NAN, f64::INFINITY, f64::MIN_POSITIVE] {
            for projection in [
                Projection::Orthographic { height_m: value },
                Projection::Perspective {
                    fov_y_radians: value,
                },
            ] {
                assert!(
                    Camera {
                        projection,
                        ..CAMERA
                    }
                    .view_to_clip()
                    .is_err()
                );
            }
        }
        for value in [std::f64::consts::PI, 4.] {
            let projection = Projection::Perspective {
                fov_y_radians: value,
            };
            assert!(
                Camera {
                    projection,
                    ..CAMERA
                }
                .view_to_clip()
                .is_err()
            );
        }
        for (i, j, v) in [
            (0, 0, -1.),
            (0, 0, 0.),
            (1, 1, 2.),
            (2, 3, 1.),
            (3, 1, f64::NAN),
            (0, 1, f64::INFINITY),
            (3, 1, f64::MAX),
        ] {
            let mut camera = CAMERA;
            camera.world_to_view.cols[i][j] = v;
            assert!(camera.local_to_clip([0.; 3]).is_err());
        }
    }
}
