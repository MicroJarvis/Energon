//! Small eval summaries and on-demand sparse physical source maps.
use energon_domain::mesh_simplify::Report;

pub(super) const HELP: &str = r#"{"ok":true,"topic":"mesh.simplify","args":["target_faces: positive u32"],"scope":"whole or active face/vertex selection, target counts all faces","changed":"edge collapses","conflict":"target_conflict rejects batch, reachable_faces is a trial count","mapping":"inspect mesh.simplify with eval key as id, unlisted live IDs unchanged"}"#;

#[derive(Default)]
pub(super) struct Receipts {
    summaries: Vec<String>,
    maps: Vec<String>,
}

impl Receipts {
    pub fn push(&mut self, step: usize, r: Report) {
        let l = &r.locks;
        let b = &r.blocked;
        let locks = format!(
            r#"{{"total":{},"vertices":{},"boundary":{},"marked":{},"material":{},"group":{},"uv":{:?},"normal":{},"topology":{},"invalid_vertices":{},"selection":{}}}"#,
            l.total,
            l.vertices,
            l.boundary,
            l.marked,
            l.material,
            l.group,
            l.uv,
            l.normal,
            l.topology,
            l.invalid_vertices,
            l.selection
        );
        let blocked = format!(
            r#"{{"link":{},"flip":{},"degenerate":{},"intersection":{},"attributes":{},"parity":{}}}"#,
            b.link, b.flip, b.degenerate, b.intersection, b.attributes, b.parity
        );
        self.summaries.push(format!(r#"{{"step":{step},"input_faces":{},"target":{},"reachable_faces":{},"conflict":{},"changed":{},"locked_edges":{locks},"blocked":{blocked}}}"#,r.input_faces,r.target,r.reachable_faces,r.conflict(),r.changed()));
        self.maps.push(format!(
            r#"{{"step":{step},"removed_faces":{:?},"merged":{:?}}}"#,
            r.removed_faces, r.merged
        ));
    }
    pub fn diagnostic(&self, success: bool) -> Option<String> {
        if self.summaries.is_empty() {
            return None;
        }
        let maps = if success {
            self.maps.join(",")
        } else {
            String::new()
        };
        Some(self.attach(format!(r#"{{"ok":true,"maps":[{maps}]}}"#)))
    }
    pub fn attach(&self, mut body: String) -> String {
        if !self.summaries.is_empty() {
            body.pop();
            body.push_str(&format!(
                r#","simplifications":[{}]}}"#,
                self.summaries.join(",")
            ));
        }
        body
    }
}
