//! CPU startup, protocol planning and private draft control flow. No scene publication.

#[cfg(test)]
mod a4;
pub mod condition;
mod engine;
mod json;
pub mod plan;
pub mod registry;
pub mod request;
pub mod snapshot;

use energon_domain::{DisplayColumns, DisplaySnapshot};
use std::{
    env,
    io::{self, Write},
    process::ExitCode,
};

pub fn run(name: &str) -> ExitCode {
    if name == "energon-mcp" {
        match (std::env::args().nth(1).as_deref(), std::env::args().nth(2)) {
            (Some("--version"), None) => println!("{name} {}", env!("CARGO_PKG_VERSION")),
            (Some("--self-check"), None) => println!("rev=0 mesh_vertices=0 gaussians=0"),
            (None, None) => return engine::run_mcp(None),
            (Some("--session-dir"), Some(path))
                if !path.is_empty() && env::args_os().nth(3).is_none() =>
            {
                return engine::run_mcp(Some(std::path::Path::new(&path)));
            }
            _ => {
                let _ = writeln!(
                    io::stderr(),
                    "Usage: {name} --version | --self-check | [--session-dir DIR] MCP JSON-RPC on stdin"
                );
                return ExitCode::FAILURE;
            }
        }
        return ExitCode::SUCCESS;
    }
    if std::env::args().nth(1).is_none()
        || matches!(
            std::env::args().nth(1).as_deref(),
            Some("inspect" | "eval" | "tx" | "output")
        )
    {
        return engine::run_cli(name);
    }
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
            let _ = writeln!(io::stderr(), "Usage: {name} --version | --self-check");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}
