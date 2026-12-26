//! Standalone GPU helper. Check the upload boundary without opening a device.

use energon_domain::{DisplayColumns, DisplaySnapshot};
use std::{env, process::ExitCode};

fn upload_size(snapshot: &DisplaySnapshot<'_>, revision: u64) -> Option<usize> {
    let columns = snapshot.read_at(revision)?;
    size_of_val(columns.mesh_positions).checked_add(size_of_val(columns.gs_centers))
}

fn main() -> ExitCode {
    if !env::args_os().skip(1).eq(["--self-check"]) {
        eprintln!("Usage: energon-gpu --self-check");
        return ExitCode::FAILURE;
    }

    let columns = DisplayColumns {
        mesh_positions: &[[0.0; 3]; 3],
        gs_centers: &[[1.0; 3]],
    };
    let snapshot = DisplaySnapshot::new(1, columns);
    let Some(bytes) = upload_size(&snapshot, 1) else {
        return ExitCode::FAILURE;
    };
    println!("rev=1 upload_bytes={bytes} device=uninitialized");
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_revision_is_distinct_from_empty_upload() {
        let snapshot = DisplaySnapshot::new(2, DisplayColumns::default());
        assert_eq!(upload_size(&snapshot, 1), None);
        assert_eq!(upload_size(&snapshot, 2), Some(0));
    }

    #[test]
    fn upload_includes_both_position_columns() {
        let columns = DisplayColumns {
            mesh_positions: &[[0.0; 3]; 3],
            gs_centers: &[[1.0; 3]],
        };
        assert_eq!(upload_size(&DisplaySnapshot::new(1, columns), 1), Some(48));
    }
}
