use super::{Client, Value, compare_routes, fixture, fs};

const MESH: &str = "ply\nformat ascii 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n0 0 0\n1 0 0\n0 1 0\n3 0 1 2\n";

fn output_with(key: &str, path: &str, version: u32, revision: u64) -> String {
    format!(
        r#"{{"key":"{key}","kind":"export","scene_rev":0,"at":{{"m1":1,"g1":1}},"q":{{"path":"{path}","verify":"dual-asset-v1","package_version":{version},"package_revision":{revision},"max_distance_m":100.0}}}}"#
    )
}

fn output(path: &str) -> String {
    output_with("bundle", path, 1, 1)
}

#[test]
fn dual_asset_bundle_is_reachable_from_cli_and_mcp_output() {
    compare_routes(|bin, pipe| {
        let mut client = Client::new(bin, pipe);
        fs::write(client.dir.join("mesh.ply"), MESH).unwrap();
        fixture(&client.dir.join("gaussians.ply"));
        fs::create_dir(client.dir.join("bundle")).unwrap();
        let loaded = client.eval(
            "load",
            &[
                ("load", r#""mesh.ply","mesh""#.into()),
                ("load", r#""gaussians.ply","gs","world""#.into()),
            ],
            "",
        );
        assert_eq!(
            loaded.object().unwrap()["ok"],
            Value::Bool(true),
            "{loaded:?}"
        );
        let published = client.call("output", &output("bundle")).object().unwrap();
        assert_eq!(published["ok"], Value::Bool(true), "{published:?}");
        assert_eq!(published["verify"].text().unwrap(), "dual-asset-v1");
        assert_eq!(published["staged_readback"].text().unwrap(), "passed");
        assert_eq!(published["readback"].text().unwrap(), "passed");
        assert_eq!(published["dual_bind_calls"].number().unwrap(), "1");
        assert_eq!(published["dual_follow_calls"].number().unwrap(), "1");
        assert_eq!(published["bytes_equal"], Value::Bool(true));
        assert_eq!(published["current"].text().unwrap(), "versions/v1-1");
        assert_eq!(published["history_rev"].number().unwrap(), "0");
        assert_eq!(published["mesh_revision"].number().unwrap(), "1");
        assert_eq!(published["gaussians_revision"].number().unwrap(), "1");
        assert!(client.dir.join("bundle/current").is_file());
        assert!(client.dir.join("bundle/versions/v1-1/mesh.ply").is_file());
        assert!(
            client
                .dir
                .join("bundle/versions/v1-1/gaussians.ply")
                .is_file()
        );
        assert!(
            client
                .dir
                .join("bundle/versions/v1-1/proxy-binding.v1.json")
                .is_file()
        );
        assert!(
            client
                .dir
                .join("bundle/versions/v1-1/manifest.json")
                .is_file()
        );
        let upgraded = client
            .call("output", &output_with("bundle-retry", "bundle", 2, 2))
            .object()
            .unwrap();
        assert_eq!(upgraded["ok"], Value::Bool(true), "{upgraded:?}");
        assert_eq!(upgraded["dual_bind_calls"].number().unwrap(), "1");
        assert_eq!(upgraded["dual_follow_calls"].number().unwrap(), "1");
        assert_eq!(upgraded["bytes_equal"], Value::Bool(true));
        assert_eq!(upgraded["current"].text().unwrap(), "versions/v2-2");
        assert_eq!(upgraded["history_rev"].number().unwrap(), "0");
        assert_eq!(upgraded["mesh_revision"].number().unwrap(), "1");
        assert_eq!(upgraded["gaussians_revision"].number().unwrap(), "1");
        client.finish()
    });
}
