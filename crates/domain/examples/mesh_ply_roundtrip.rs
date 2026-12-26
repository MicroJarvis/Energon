//! Round-trip a known +Y right-handed, meter-scale file into a new file.
use energon_domain::{SourceTransform, read_mesh_ply_reader, write_mesh_ply_writer};
use std::{env, error::Error, fs::File};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().collect();
    let [_, input, output] = args.as_slice() else {
        return Err("usage: mesh_ply_roundtrip INPUT.ply OUTPUT.ply".into());
    };
    let mesh = read_mesh_ply_reader(File::open(input)?, &SourceTransform::identity())?;
    write_mesh_ply_writer(&mesh, File::create_new(output)?)?;
    Ok(())
}
