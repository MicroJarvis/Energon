//! Borrowed display inputs. Authoritative storage stays on the CPU.

use energon_core::Snapshot;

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
