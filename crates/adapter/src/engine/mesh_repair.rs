//! Stable JSON receipts for mesh repair source maps.
use energon_domain::mesh_repair::{
    FaceDisposition, OrientationReport, RepairReport, SplitNonManifoldReport, Verdict,
    VertexDisposition,
};
use std::fmt::Write;

pub(super) const HELP: &str = r#"{"ok":true,"topic":"mesh.repair","args":[],"scope":"whole mesh","operators":["exact_degenerate","duplicate_face","weld","split_non_manifold_fan"],"mapping":"inspect mesh.repair with eval key as id"}"#;

pub(super) const ORIENT_HELP: &str = r#"{"ok":true,"topic":"mesh.orient","args":[],"scope":"whole mesh or selected faces or all three vertices selected","changed":"flipped faces","mapping":"inspect mesh.orient with eval key as id"}"#;

pub(super) const SPLIT_NONMANIFOLD_HELP: &str = r#"{"ok":true,"topic":"mesh.split_nonmanifold","args":[],"scope":"whole mesh","changed":"added split vertices","mapping":"inspect mesh.split_nonmanifold with eval key as id"}"#;

pub(super) const FILL_HELP: &str = r#"{"ok":true,"topic":"mesh.fill_holes","args":"list preserves selection. To fill, select all loop vertices or boundary faces, or pass one boundary id without a selection","changed":"appended faces","mapping":"inspect mesh.fill_holes with eval key as id"}"#;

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

    pub fn push_fill(&mut self, step: usize, report: energon_domain::mesh_repair::FillReport) {
        use energon_domain::mesh_repair::FillStatus;
        let mut records = Vec::new();
        for boundary in report.boundaries {
            let status = match boundary.status {
                FillStatus::Preserved => r#""status":"preserved""#.to_owned(),
                FillStatus::Unrepaired(reason) => {
                    format!(r#""status":"unrepaired","reason":"{reason}""#)
                }
                FillStatus::Closed {
                    first_face,
                    corner_sources,
                } => format!(
                    r#""status":"closed","faces":[{first_face},{}],"corner_sources":{corner_sources:?}"#,
                    first_face as usize + corner_sources.len()
                ),
            };
            records.push(format!(
                r#"{{"id":"{}","edges":{},"bounds_bits":{:?},{status}}}"#,
                boundary.id, boundary.edges, boundary.bounds
            ));
        }
        let record = format!(
            r#"{{"step":{step},"changed":{},"boundaries":[{}]}}"#,
            report.added_faces,
            records.join(",")
        );
        self.summaries.push(record.clone());
        self.maps.push(record);
    }

    pub fn push_orientation(&mut self, step: usize, report: OrientationReport) {
        let changed = report.flipped_faces.len();
        let (mut non_orientable, mut insufficient) = (0, 0);
        let mut regions = Vec::new();
        for region in report.regions {
            let status = match region.verdict {
                Verdict::Closed { depth } => format!(r#""status":"closed","depth":{depth}"#),
                Verdict::Open => r#""status":"open""#.into(),
                Verdict::NonOrientable => {
                    non_orientable += region.faces.len();
                    r#""status":"unrepaired","reason":"non_orientable""#.into()
                }
                Verdict::InsufficientEvidence => {
                    insufficient += region.faces.len();
                    r#""status":"unrepaired","reason":"insufficient_evidence""#.into()
                }
            };
            regions.push(format!(r#"{{"faces":{:?},{status}}}"#, region.faces));
        }
        self.summaries.push(format!(
            r#"{{"step":{step},"changed":{changed},"unrepaired":{{"non_orientable":{non_orientable},"insufficient_evidence":{insufficient}}}}}"#
        ));
        self.maps.push(format!(
            r#"{{"step":{step},"changed":{changed},"face_map":"identity","vertex_map":"identity","flipped_faces":{:?},"flipped_corner_sources":[0,2,1],"regions":[{}]}}"#,
            report.flipped_faces, regions.join(",")
        ));
    }

    pub fn push_split_nonmanifold(&mut self, step: usize, report: SplitNonManifoldReport) {
        let changed = report.changed_count();
        self.summaries.push(format!(
            r#"{{"step":{step},"changed":{changed},"split_edges":{},"split_vertices":{},"added_vertices":{}}}"#,
            report.split_edges,
            report.split_vertices.len(),
            report.added_vertices
        ));
        self.maps.push(format!(
            r#"{{"step":{step},"changed":{changed},"split_edges":{},"split_vertices":{:?},"added_vertices":{}}}"#,
            report.split_edges, report.split_vertices, report.added_vertices
        ));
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

    #[test]
    fn orientation_storage_fault_receipts_preserve_the_code_and_failed_step() -> Result<(), String>
    {
        fn error(e: impl std::fmt::Debug) -> String {
            format!("{e:?}")
        }

        use energon_domain::{
            Fault, Mesh, MeshColumns, Metadata, Object, Options, Scene, SceneStore, Status, Step,
            StorageError,
        };
        let mut scene = Scene::default();
        let id = scene
            .insert(Object::Mesh(
                Mesh::new(MeshColumns::default()).map_err(error)?,
            ))
            .map_err(error)?;
        let store = SceneStore::new(scene, 1, usize::MAX, |name| Metadata {
            name: name.into(),
            rev: 1,
        })
        .map_err(error)?;
        for (fault, code) in [
            (StorageError::ColdIo, "cold_io"),
            (StorageError::ColdCorrupt, "cold_corrupt"),
        ] {
            let mut batch = store
                .begin(
                    Options {
                        if_rev: None,
                        reserve_bytes: 0,
                        budget_bytes: usize::MAX,
                    },
                    &[Step::On(id, 1), Step::Action],
                )
                .map_err(error)?;
            batch
                .step(|e| {
                    e.rename("discard");
                    Ok(())
                })
                .map_err(error)?;
            let failure = batch
                .step(|e| e.edit_mesh::<()>(|_| Err(Fault::Storage(fault))))
                .err()
                .ok_or("expected storage failure")?;
            let text = Dispatcher::status_body(None, Status::Rejected(failure), 1);
            let value = parse_value(&text).map_err(error)?;
            let body = value.object().map_err(error)?;
            assert_eq!(body["code"].text().map_err(error)?, code);
            assert_eq!(body["scene"].text().map_err(error)?, "rolled_back");
            assert_eq!(body["step"], parse_value("2").map_err(error)?);
            assert_eq!(body["changed"], parse_value("0").map_err(error)?);
        }
        Ok(())
    }
}
