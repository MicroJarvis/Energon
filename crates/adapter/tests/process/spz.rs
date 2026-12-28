use super::{Client, compare_routes, fixture, output, parse, reject};
use std::fs;

#[test]
fn spz_version_rejection_and_staged_readback() {
    compare_routes(|bin, pipe| {
        let mut c = Client::new(bin, pipe);
        // Independently gzipped v3 header for an empty cloud.
        fs::write(
            c.dir.join("v3.spz"),
            [
                31, 139, 8, 0, 0, 0, 0, 0, 2, 19, 243, 115, 15, 14, 96, 102, 128, 2, 30, 6, 6, 0,
                192, 205, 217, 159, 16, 0, 0, 0,
            ],
        )
        .unwrap();
        let child = super::export("no-write", "never.spz").replace("gs-v1", "gs-spz-v1");
        reject(
            c.eval("reject", &[("load", r#""v3.spz","gs""#.into())], &child),
            "unsupported",
            1,
            "aborted",
        );
        c.files(&["v3.spz"]);
        fixture(&c.dir.join("input.ply"));
        let result = c.eval(
            "load",
            &[("load", r#""input.ply","gs","world""#.into())],
            "",
        );
        assert_eq!(result.object().unwrap()["ok"], parse("true"));
        c.core(0, 40);
        let args = output("export", "out.spz", 0, 1).replace("gs-v1", "gs-spz-v1");
        let receipt = c.call("output", &args).object().unwrap();
        for field in ["staged_readback", "readback"] {
            assert_eq!(receipt[field].text().unwrap(), "passed");
        }
        c.files(&["input.ply", "out.spz", "v3.spz"]);
        let mut fresh = Client::new(bin, pipe);
        fs::copy(c.dir.join("out.spz"), fresh.dir.join("in.spz")).unwrap();
        let result = fresh.eval("reload", &[("load", r#""in.spz","gs""#.into())], "");
        assert_eq!(result.object().unwrap()["ok"], parse("true"));
        fresh.core(0, 40);
        (c.finish(), fresh.finish())
    });
}
