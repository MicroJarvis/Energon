//! Keep the eval delta small. Full mappings are immutable and keyed by
//! the original eval, including after undo, redo and idempotent retries.
use energon_domain::mesh_clip::Report;
use std::fmt::Write;

pub(super) const HELP: &str = r#"{"ok":true,"topic":"mesh.clip_box","args":["min_xyz","max_xyz"],"units":"closed world metres","scope":"whole mesh, no cap","mapping":"inspect mesh.clip_box with eval key as id"}"#;

#[derive(Default)]
pub(super) struct Receipts {
    summaries: Vec<String>,
    maps: Vec<String>,
}

impl Receipts {
    pub fn push(&mut self, step: usize, r: Report) {
        self.summaries.push(format!(
            r#"{{"step":{step},"clipped_faces":{},"removed_faces":{},"new_vertices":{},"removed_vertices":{},"faces":{},"vertices":{}}}"#,
            r.clipped_faces,
            r.removed_faces.len(),
            r.new_vertices.len(),
            r.removed_vertices.len(),
            r.face_sources.len(),
            r.vertices
        ));
        let mut map = format!(
            r#"{{"step":{step},"face_sources":{:?},"removed_faces":{:?},"removed_vertices":{:?},"new_vertices":["#,
            r.face_sources, r.removed_faces, r.removed_vertices
        );
        for (i, v) in r.new_vertices.iter().enumerate() {
            if i > 0 {
                map.push(',');
            }
            write!(
                map,
                r#"{{"id":{},"source_vertices":{:?},"weights":{:?}}}"#,
                v.id, v.source_vertices, v.weights
            )
            .unwrap();
        }
        map.push_str(r#"],"new_corners":["#);
        for (i, corner) in r.new_corners.iter().enumerate() {
            if i > 0 {
                map.push(',');
            }
            write!(
                map,
                r#"{{"id":{},"weights":{:?}}}"#,
                corner.id, corner.weights
            )
            .unwrap();
        }
        map.push_str("]}");
        self.maps.push(map);
    }

    pub fn mapping(&self) -> Option<String> {
        (!self.maps.is_empty())
            .then(|| format!(r#"{{"ok":true,"clips":[{}]}}"#, self.maps.join(",")))
    }

    pub fn attach(&self, mut body: String) -> String {
        if !self.summaries.is_empty() {
            body.pop();
            write!(body, r#","clips":[{}]}}"#, self.summaries.join(",")).unwrap();
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Dispatcher, SelectionState, parse_value};
    use energon_domain::{
        Metadata, Object, Scene, SceneStore, SourceTransform, read_mesh_obj_bytes,
        selection::{Domain, SelectionIndex},
    };

    #[test]
    fn rebind_after_real_topology_change_reports_ambiguous_mapping() {
        let path = std::env::temp_dir().join(format!(
            "energon-rebind-{}-{}.obj",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, b"v -1 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let mut dispatcher = Dispatcher::default();
        let load = format!(
            r#"{{"key":"load","p":[{{"op":"load","args":[{:?},"mesh"]}}]}}"#,
            path
        );
        assert_eq!(
            parse_value(&dispatcher.dispatch("eval", &load))
                .unwrap()
                .object()
                .unwrap()["scene"]
                .text()
                .unwrap(),
            "unchanged"
        );
        let select = r#"{"key":"select","p":[{"op":"on","args":["m1",1]},{"op":"select","args":["vertex","x>=-1m"]}]}"#;
        assert_eq!(
            parse_value(&dispatcher.dispatch("eval", select))
                .unwrap()
                .object()
                .unwrap()["sel"]
                .text()
                .unwrap(),
            "s1"
        );
        let clip = r#"{"key":"clip","p":[{"op":"on","args":["m1",1]},{"op":"mesh.clip_box","args":[[-0.5,-0.5,-0.5],[0.5,0.5,0.5]]}]}"#;
        let clipped = parse_value(&dispatcher.dispatch("eval", clip)).unwrap();
        assert_eq!(
            clipped.object().unwrap()["scene"].text().unwrap(),
            "committed"
        );
        let rebind = r#"{"key":"rebind","p":[{"op":"on","args":["m1",2]},{"op":"rebind","args":["s1"]},{"op":"move_x","args":["selection","1um"]}]}"#;
        let result = parse_value(&dispatcher.dispatch("eval", rebind)).unwrap();
        let result = result.object().unwrap();
        assert_eq!(result["scene"].text().unwrap(), "aborted");
        assert_eq!(result["code"].text().unwrap(), "ambiguous_mapping");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn guarded_selection_cannot_widen_to_whole_mesh() {
        // The public predicate builder currently creates only Gaussian
        // selections. Seed a real pinned face selection at the session boundary.
        for empty in [false, true] {
            let mut dispatcher = Dispatcher::default();
            let mut scene = Scene::default();
            let mesh = read_mesh_obj_bytes(
                b"v -1 0 0\nv 1 0 0\nv 1 2 0\nf 1 2 3\n",
                &SourceTransform::identity(),
            )
            .unwrap();
            let handle = scene.insert(Object::Mesh(mesh)).unwrap();
            let store = SceneStore::new(scene, 0, usize::MAX, |_| Metadata {
                rev: 1,
                name: "m1".into(),
            })
            .unwrap();
            let root = store.snapshot();
            let frozen = SelectionIndex::at(&root, handle, Domain::Face)
                .unwrap()
                .explicit((!empty).then_some(0))
                .unwrap();
            dispatcher.selections.insert(
                "s1".into(),
                SelectionState {
                    object: "m1".into(),
                    rev: 1,
                    domain: Domain::Face,
                    frozen,
                    source_scene: root.state().rev(),
                },
            );
            dispatcher.store = Some(store);
            let before = dispatcher.dispatch("inspect", "{}");
            let args = r#"{"key":"taken","p":[{"op":"on","args":["m1",1]},{"op":"when","args":["vertices",">",0,[{"op":"use","args":["s1"]}]]},{"op":"mesh.clip_box","args":[[0,0,0],[1,2,0]]}]}"#;
            let failed = dispatcher.dispatch("eval", args);
            let parsed = parse_value(&failed).unwrap();
            let error = parsed.object().unwrap();
            assert_eq!(error["step"], parse_value("4").unwrap());
            assert_eq!(error["scene"].text().unwrap(), "aborted");
            assert_eq!(
                error["code"].text().unwrap(),
                if empty { "empty_selection" } else { "bad_args" }
            );
            assert_eq!(failed, dispatcher.dispatch("eval", args));
            assert_eq!(before, dispatcher.dispatch("inspect", "{}"));
            assert!(dispatcher.clip_maps.is_empty());
            let dirty = args
                .replace("taken", "dirty")
                .replace(r#""use""#, r#""rebind""#)
                .replace(
                    r#"{"op":"when""#,
                    r#"{"op":"rename","args":["draft"]},{"op":"when""#,
                );
            let parsed = parse_value(&dispatcher.dispatch("eval", &dirty)).unwrap();
            let error = parsed.object().unwrap();
            assert_eq!(error["step"], parse_value("5").unwrap());
            assert_eq!(error["scene"].text().unwrap(), "rolled_back");
            assert_eq!(before, dispatcher.dispatch("inspect", "{}"));
            assert!(dispatcher.clip_maps.is_empty());
            let skipped = args.replace("taken", "skipped").replace('>', "<");
            let parsed = parse_value(&dispatcher.dispatch("eval", &skipped)).unwrap();
            let reply = parsed.object().unwrap();
            assert_eq!(reply["tx"].text().unwrap(), "t1");
            assert_eq!(reply["revisions"], parse_value(r#"{"m1":2}"#).unwrap());
        }
    }
}
