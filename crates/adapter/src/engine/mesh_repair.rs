//! Stable JSON receipts for mesh repair source maps.
use energon_domain::mesh_repair::{FaceDisposition, RepairReport, VertexDisposition};
use std::fmt::Write;

pub(super) const HELP: &str = r#"{"ok":true,"topic":"mesh.repair","args":[],"scope":"whole mesh","operators":["exact_degenerate","duplicate_face","weld","split_non_manifold_fan"],"mapping":"inspect mesh.repair with eval key as id"}"#;

#[derive(Default)]
pub(super) struct Receipts {
    summaries: Vec<String>,
    maps: Vec<String>,
}

impl Receipts {
    pub fn push(&mut self, step: usize, report: RepairReport) {
        self.summaries.push(format!(
            r#"{{"step":{step},"changed":{},"degenerate":{},"duplicates":{},"welds":{},"rejected_welds":{},"split_vertices":{}}}"#,
            report.changed_count(),
            report.removed_degenerate_faces.len(),
            report.removed_duplicate_faces.len(),
            report.welds.len(),
            report.rejected_welds.len(),
            report.split_vertices.len(),
        ));
        let mut map = format!(r#"{{"step":{step},"changed":{},"faces":["#, report.changed);
        for (index, face) in report.faces.iter().enumerate() {
            if index > 0 {
                map.push(',');
            }
            match face.disposition {
                FaceDisposition::Retained { output } => write!(
                    map,
                    r#"{{"source":{},"output":{},"status":"retained"}}"#,
                    face.source, output
                ),
                FaceDisposition::RemovedDegenerate => write!(
                    map,
                    r#"{{"source":{},"output":null,"status":"removed_degenerate"}}"#,
                    face.source
                ),
                FaceDisposition::RemovedDuplicate { retained } => write!(
                    map,
                    r#"{{"source":{},"output":null,"retained":{},"status":"removed_duplicate"}}"#,
                    face.source, retained
                ),
            }
            .unwrap();
        }
        map.push_str(r#"],"vertices":["#);
        for (index, vertex) in report.vertices.iter().enumerate() {
            if index > 0 {
                map.push(',');
            }
            map.push_str(&format!(r#"{{"source":{},"outputs":"#, vertex.source));
            match &vertex.disposition {
                VertexDisposition::Retained { output } => {
                    write!(map, "[{output}],\"status\":\"retained\"}}").unwrap();
                }
                VertexDisposition::Merged { output } => {
                    write!(map, "[{output}],\"status\":\"merged\"}}").unwrap();
                }
                VertexDisposition::Split { outputs } => {
                    write!(map, "{:?},\"status\":\"split\"}}", outputs).unwrap();
                }
                VertexDisposition::Removed => {
                    map.push_str(r#"[],"status":"removed"}"#);
                }
            }
        }
        map.push_str(&format!(
            r#"],"removed_degenerate_faces":{:?},"removed_duplicate_faces":{:?},"output_faces":{:?},"output_vertices":{:?}}}"#,
            report.removed_degenerate_faces,
            report.removed_duplicate_faces,
            report.output_faces,
            report.output_vertices,
        ));
        self.maps.push(map);
    }

    pub fn mapping(&self) -> Option<String> {
        (!self.maps.is_empty())
            .then(|| format!(r#"{{"ok":true,"repairs":[{}]}}"#, self.maps.join(",")))
    }

    pub fn attach(&self, mut body: String) -> String {
        if !self.summaries.is_empty() {
            body.pop();
            write!(body, r#","repairs":[{}]}}"#, self.summaries.join(",")).unwrap();
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Dispatcher, parse_value};

    #[test]
    fn repair_is_transactional_and_mapping_is_replayable() {
        let path = std::env::temp_dir().join(format!(
            "energon-repair-{}-{}.obj",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(
            &path,
            b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\nf 1 3 2\nf 1 1 2\n",
        )
        .unwrap();
        let mut dispatcher = Dispatcher::default();
        let load = format!(
            r#"{{"key":"load","p":[{{"op":"load","args":[{:?},"mesh"]}}]}}"#,
            path
        );
        let loaded = parse_value(&dispatcher.dispatch("eval", &load)).unwrap();
        assert_eq!(
            loaded.object().unwrap()["scene"].text().unwrap(),
            "unchanged"
        );
        let repair =
            r#"{"key":"repair","p":[{"op":"on","args":["m1",1]},{"op":"mesh.repair","args":[]}] }"#;
        let result = dispatcher.dispatch("eval", repair);
        let value = parse_value(&result).unwrap();
        let object = value.object().unwrap();
        assert_eq!(object["scene"].text().unwrap(), "committed");
        assert!(object.get("repairs").is_some());
        let map = dispatcher.dispatch("inspect", r#"{"topic":"mesh.repair","id":"repair"}"#);
        assert!(
            parse_value(&map)
                .unwrap()
                .object()
                .unwrap()
                .get("repairs")
                .is_some()
        );
        let tx = object["tx"].text().unwrap().to_owned();
        let undo = format!(r#"{{"key":"undo","action":"undo","head":"{tx}"}}"#);
        assert_eq!(
            parse_value(&dispatcher.dispatch("tx", &undo))
                .unwrap()
                .object()
                .unwrap()["scene"]
                .text()
                .unwrap(),
            "committed"
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn clean_repair_is_a_noop_without_history_or_revision_change() {
        let path = std::env::temp_dir().join(format!(
            "energon-repair-clean-{}-{}.obj",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, b"v 0 0 0\nv 1 0 0\nv 0 1 0\nf 1 2 3\n").unwrap();
        let mut dispatcher = Dispatcher::default();
        let load = format!(
            r#"{{"key":"load","p":[{{"op":"load","args":[{:?},"mesh"]}}]}}"#,
            path
        );
        assert!(
            dispatcher
                .dispatch("eval", &load)
                .contains(r#""scene":"unchanged""#)
        );
        let repair =
            r#"{"key":"repair","p":[{"op":"on","args":["m1",1]},{"op":"mesh.repair","args":[]}] }"#;
        let result = dispatcher.dispatch("eval", repair);
        assert!(result.contains(r#""scene":"unchanged""#));
        assert!(!result.contains(r#""tx":"#));
        assert!(dispatcher.dispatch("inspect", "{}").contains(r#""rev":0"#));
        let _ = std::fs::remove_file(path);
    }
}
