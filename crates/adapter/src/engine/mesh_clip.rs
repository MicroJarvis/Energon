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
