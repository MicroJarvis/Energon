"""Generate only the frozen X02 meshes and check the Rust outputs with A3."""
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "benchmarks" / "m0"))
import generate
import verify


def main():
    if not __debug__:
        raise SystemExit("The independent A3 reader requires Python assertions")
    with TemporaryDirectory() as directory:
        root = Path(directory)
        output = root / "output"
        output.mkdir()
        for variant in range(1, 6):
            name = f"X02-{variant}"
            record = verify.MANIFEST["cases"][name]["files"][1]
            source = root / record["path"]
            with source.open("xb") as stream:
                stream.write(generate.ply(51106, generate.XYZ + generate.NORMAL, 100000))
                generate.panels(stream, variant)
            verify.checked(root, record)
            subprocess.run([
                "cargo", "run", "--quiet", "--release", "--offline", "--locked",
                "-p", "energon-domain", "--example", "mesh_ply_roundtrip", "--",
                source, output / source.name,
            ], cwd=ROOT, check=True)
            exported = verify.checked(output, record)
            bounds = verify.mesh_bounds(verify.read_ply(exported, record))
            assert list(map(list, bounds)) == record["world_aabb_m"]
            print(f"{name}  {record['vertices']} vertices  {record['faces']} faces  "
                  "SHA-256 and independent read-back OK")


if __name__ == "__main__":
    main()
