use super::{Client, compare_routes, fixture, parse};

#[test]
fn soft_clip_uses_scene_store_and_matches_cli_pipe_and_mcp() {
    compare_routes(|bin, pipe| {
        let mut client = Client::new(bin, pipe);
        fixture(&client.dir.join("input.ply"));
        let load = ("load", r#""input.ply","gs","world""#.into());
        let clip = ("gs.soft_clip", "[-1,-1,-1],[1,1,1],100,0.000001".into());
        assert_eq!(
            client.eval("clip", &[load.clone(), clip.clone()], ""),
            &parse(
                r#"{"ok":true,"scene":"committed","rev":1,"revisions":{"g1":2},"tx":"t1","changed":40}"#,
            )
        );
        client.core(1, 36);
        {
            let receipt = client.receipt("clip").object().unwrap();
            assert_eq!(receipt["scene"], parse(r#""committed""#));
            assert_eq!(receipt["changed"], parse("40"));
            assert_eq!(receipt["tx"], parse(r#""t1""#));
        }
        let replay = client.eval("clip", &[load, clip], "");
        let replay = replay.object().unwrap();
        assert_eq!(replay["scene"], parse(r#""committed""#));
        assert_eq!(replay["changed"], parse("40"));
        assert_eq!(replay["tx"], parse(r#""t1""#));
        client.finish()
    });
}
