//! Round-trip a known +Y right-handed, meter-scale OBJ into a new file.
use energon_domain::{SourceTransform, read_mesh_obj_reader, write_mesh_obj_writer};
use std::{env, error::Error, fs::File};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = env::args_os().collect();
    let [_, input, output] = args.as_slice() else {
        return Err("usage: mesh_obj_roundtrip INPUT.obj OUTPUT.obj".into());
    };
    let mesh = read_mesh_obj_reader(File::open(input)?, &SourceTransform::identity())?;
    write_mesh_obj_writer(&mesh, File::create_new(output)?)?;
    Ok(())
}
