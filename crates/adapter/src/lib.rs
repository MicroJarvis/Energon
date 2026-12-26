//! CPU startup, protocol planning and private draft control flow. No scene publication.

#[cfg(test)]
mod a4;
pub mod condition;
mod json;
pub mod plan;
pub mod registry;
pub mod request;
pub mod snapshot;

use energon_domain::{DisplayColumns, DisplaySnapshot};
use std::{env, process::ExitCode};

pub fn run(name: &str) -> ExitCode {
    let mut args = env::args_os().skip(1);
    match (args.next().as_deref(), args.next()) {
        (Some(flag), None) if flag == "--version" => {
            println!("{name} {}", env!("CARGO_PKG_VERSION"));
        }
        (Some(flag), None) if flag == "--self-check" => {
            let snapshot = DisplaySnapshot::new(0, DisplayColumns::default());
            let Some(columns) = snapshot.read_at(0) else {
                return ExitCode::FAILURE;
            };
            let (mesh, gs) = columns.counts();
            println!("rev=0 mesh_vertices={mesh} gaussians={gs}");
        }
        _ => {
            eprintln!("Usage: {name} --version | --self-check");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
