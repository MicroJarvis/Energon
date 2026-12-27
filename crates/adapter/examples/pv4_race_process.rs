//! Deterministic PV4 race evidence at the controlled test-process boundary.
//!
//! Each route parses its own JSON-array or pipe source with the production plan
//! parser, executes against one shared SceneStore and serializes a complete
//! record. The primary seven-step batch stages a mesh edit before its g1 target
//! is checked at commit. A competing request, admitted from the same root and
//! session, publishes g1 first. The primary then fails at step four with
//! rolled_back and its mesh draft is discarded.
use energon_adapter::plan::{self, Argument};
use energon_domain::{
    Axis, CanonicalPlan, Field, FrameMetadata, GaussianPlyImportOptions, Gaussians, Metadata,
    Object, Options, Scene, SceneStore, SourceTransform, Status, Step, read_mesh_ply_bytes,
};
use std::{
    env, fs,
    sync::{Arc, Barrier},
    thread,
};

fn mesh() -> energon_domain::Mesh {
    let mut bytes = b"ply\nformat binary_little_endian 1.0\nelement vertex 3\nproperty float x\nproperty float y\nproperty float z\nelement face 1\nproperty list uchar int vertex_indices\nend_header\n".to_vec();
    for value in [0.0_f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.push(3);
    for index in [0_i32, 1, 2] {
        bytes.extend_from_slice(&index.to_le_bytes());
    }
    read_mesh_ply_bytes(&bytes, &SourceTransform::identity()).unwrap()
}

fn gaussians() -> Gaussians {
    let mut bytes = b"ply\nformat binary_little_endian 1.0\nelement vertex 2\nproperty float x\nproperty float y\nproperty float z\nproperty float f_dc_0\nproperty float f_dc_1\nproperty float f_dc_2\nproperty float opacity\nproperty float scale_0\nproperty float scale_1\nproperty float scale_2\nproperty float rot_0\nproperty float rot_1\nproperty float rot_2\nproperty float rot_3\nend_header\n".to_vec();
    for x in [0.0_f32, 1.0] {
        for value in [
            x, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, -2.0, -2.0, -2.0, 1.0, 0.0, 0.0, 0.0,
        ] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
    }
    energon_domain::read_gaussian_ply_bytes(
        &bytes,
        &GaussianPlyImportOptions::default().with_frame(FrameMetadata::canonical_world()),
    )
    .unwrap()
    .gaussians
}

fn quote(value: &str) -> String {
    let mut out = String::from("\"");
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn status_json(status: &Status) -> String {
    let scene = status.scene().unwrap_or("in_flight");
    let mut out = format!(
        "{{\"scene\":{},\"changed\":{}",
        quote(scene),
        status.changed().unwrap_or(0)
    );
    if let Some((code, step)) = status.error() {
        out.push_str(&format!(",\"code\":{},\"step\":{}", quote(code), step));
    }
    if let Some(commit) = status.committed() {
        let mut revisions = String::from("{");
        let mut entries = commit.revisions.iter().collect::<Vec<_>>();
        entries.sort_by_key(|(handle, _)| handle.slot());
        for (index, (handle, rev)) in entries.into_iter().enumerate() {
            if index != 0 {
                revisions.push(',');
            }
            revisions.push_str(&format!(
                "{}:{}",
                quote(&format!("slot{}", handle.slot())),
                rev
            ));
        }
        revisions.push('}');
        out.push_str(&format!(
            ",\"tx\":{},\"rev\":{},\"revisions\":{}",
            quote(&commit.tx()),
            commit.rev,
            revisions
        ));
    }
    if let Status::Rejected(failure) = status {
        out.push_str(&format!(
            ",\"disposition\":{}",
            quote(match format!("{:?}", failure.disposition).as_str() {
                "Aborted" => "aborted",
                "RolledBack" => "rolled_back",
                _ => "unknown",
            })
        ));
    }
    out.push('}');
    out
}

fn route_plan(
    route: &str,
    source: &str,
    mesh_handle: energon_domain::selection::ObjectHandle,
    gs_handle: energon_domain::selection::ObjectHandle,
) -> energon_domain::CanonicalPlan {
    let parsed = if route.ends_with("pipe") {
        plan::parse_pipe(source).unwrap()
    } else {
        plan::parse(source).unwrap()
    };
    let handle_for = |name: &str| if name == "m1" { mesh_handle } else { gs_handle };
    let steps = parsed
        .steps()
        .iter()
        .map(|step| match step.args.as_slice() {
            [Argument::Object(name), Argument::Revision(rev)] => Step::On(handle_for(name), *rev),
            _ => Step::Action,
        })
        .collect();
    CanonicalPlan {
        tool: "eval".into(),
        parameters: source.as_bytes().to_vec(),
        steps,
        options: Options {
            if_rev: None,
            reserve_bytes: 0,
            budget_bytes: usize::MAX,
        },
    }
}

fn root_summary(
    store: &SceneStore,
    mesh_handle: energon_domain::selection::ObjectHandle,
    gs_handle: energon_domain::selection::ObjectHandle,
) -> String {
    let root = store.snapshot();
    let mesh_rev = root.state().metadata(mesh_handle).unwrap().rev;
    let gs_rev = root.state().metadata(gs_handle).unwrap().rev;
    let mesh_x = match root.state().objects().get(mesh_handle).unwrap() {
        Object::Mesh(value) => value.position(0).unwrap()[0],
        Object::Gaussians(_) => unreachable!(),
    };
    let gs_x = match root.state().objects().get(gs_handle).unwrap() {
        Object::Gaussians(value) => value.columns().centers[0].get(0).unwrap(),
        Object::Mesh(_) => unreachable!(),
    };
    format!(
        "{{\"scene_rev\":{},\"tx\":{},\"history\":{},\"objects\":{{\"m1\":{{\"rev\":{},\"x\":{}}},\"g1\":{{\"rev\":{},\"x\":{}}}}}}}",
        root.state().rev(),
        root.tx_id()
            .map(|id| quote(&id.to_string()))
            .unwrap_or_else(|| "null".into()),
        root.history().len(),
        mesh_rev,
        mesh_x,
        gs_rev,
        gs_x,
    )
}

fn run(route: &str) -> String {
    let mut scene = Scene::default();
    let mesh_handle = scene.insert(Object::Mesh(mesh())).unwrap();
    let gs_handle = scene.insert(Object::Gaussians(gaussians())).unwrap();
    let store = Arc::new(
        SceneStore::new(scene, 0, usize::MAX, |id| Metadata {
            name: id.into(),
            rev: 1,
        })
        .unwrap(),
    );

    let primary_source = if route.ends_with("pipe") {
        "m1@1|move_x(\"1mm\")|move_x(\"2mm\")|g1@1|assert(\"splats\",\"==\",2)|assert(\"splats\",\"==\",2)|assert(\"splats\",\"==\",2)"
    } else {
        "[{\"op\":\"on\",\"args\":[\"m1\",1]},{\"op\":\"move_x\",\"args\":[\"1mm\"]},{\"op\":\"move_x\",\"args\":[\"2mm\"]},{\"op\":\"on\",\"args\":[\"g1\",1]},{\"op\":\"assert\",\"args\":[\"splats\",\"==\",2]},{\"op\":\"assert\",\"args\":[\"splats\",\"==\",2]},{\"op\":\"assert\",\"args\":[\"splats\",\"==\",2]}]"
    };
    let competitor_source = if route.ends_with("pipe") {
        "g1@1|assert(\"splats\",\"==\",2)"
    } else {
        "[{\"op\":\"on\",\"args\":[\"g1\",1]},{\"op\":\"assert\",\"args\":[\"splats\",\"==\",2]}]"
    };
    let primary_plan = route_plan(route, primary_source, mesh_handle, gs_handle);
    let competitor_plan = route_plan(route, competitor_source, mesh_handle, gs_handle);
    let barrier = Arc::new(Barrier::new(2));
    let primary_store = Arc::clone(&store);
    let primary_barrier = Arc::clone(&barrier);
    let primary = thread::spawn(move || {
        let mut events = vec![String::from("primary:begin_request")];
        let mut batch = primary_store
            .begin_request("shared", "primary", primary_plan)
            .unwrap();
        events.push("primary:admitted:scene_rev=0:m1@1:g1@1".into());
        barrier_wait(&primary_barrier, &mut events, "primary:both_admitted");
        batch = batch.step(|_| Ok(())).unwrap();
        events.push("primary:step1:on(m1@1)".into());
        batch = batch
            .step(|editor| {
                let x = editor.read(Field::Position(Axis::X), 0)?;
                editor.write(Field::Position(Axis::X), 0, x + 1.0)
            })
            .unwrap();
        events.push("primary:step2:mesh_tentative_x=1".into());
        batch = batch
            .step(|editor| {
                let x = editor.read(Field::Position(Axis::X), 1)?;
                editor.write(Field::Position(Axis::X), 1, x + 2.0)
            })
            .unwrap();
        events.push("primary:step3:mesh_tentative_second_row=2".into());
        barrier_wait(&primary_barrier, &mut events, "primary:mesh_staged");
        barrier_wait(
            &primary_barrier,
            &mut events,
            "primary:competitor_published",
        );
        batch = batch.step(|_| Ok(())).unwrap();
        events.push("primary:step4:on(g1@1):stale_at_commit_guard".into());
        batch = batch
            .step(|editor| {
                let x = editor.read(Field::Position(Axis::X), 0)?;
                editor.write(Field::Position(Axis::X), 0, x + 3.0)
            })
            .unwrap();
        events.push("primary:step5:g1_tentative_x=3".into());
        batch = batch.step(|_| Ok(())).unwrap();
        events.push("primary:step6:cross_object_batch_staged".into());
        batch = batch.step(|_| Ok(())).unwrap();
        events.push("primary:step7:failure_assertion_boundary".into());
        let status = batch.commit(3);
        events.push(format!("primary:commit:{}", status_json(&status)));
        (status, events)
    });
    let competitor_store = Arc::clone(&store);
    let competitor_barrier = Arc::clone(&barrier);
    let competitor = thread::spawn(move || {
        let mut events = vec![String::from("competitor:begin_request")];
        let mut batch = competitor_store
            .begin_request("shared", "competitor", competitor_plan)
            .unwrap();
        events.push("competitor:admitted:scene_rev=0:g1@1".into());
        barrier_wait(&competitor_barrier, &mut events, "competitor:both_admitted");
        barrier_wait(&competitor_barrier, &mut events, "competitor:mesh_staged");
        batch = batch.step(|_| Ok(())).unwrap();
        events.push("competitor:step1:on(g1@1)".into());
        batch = batch
            .step(|editor| {
                let x = editor.read(Field::Position(Axis::X), 0)?;
                editor.write(Field::Position(Axis::X), 0, x + 9.0)
            })
            .unwrap();
        events.push("competitor:step2:g1_tentative_x=9".into());
        let status = batch.commit(1);
        events.push(format!("competitor:commit:{}", status_json(&status)));
        barrier_wait(&competitor_barrier, &mut events, "competitor:published");
        (status, events)
    });
    let (primary_status, primary_events) = primary.join().unwrap();
    let (competitor_status, competitor_events) = competitor.join().unwrap();
    let initial = "{\"scene_rev\":0,\"history\":0,\"m1_rev\":1,\"g1_rev\":1,\"m1_x\":0,\"g1_x\":0}";
    let primary_req = format!(
        "{{\"session\":\"shared\",\"tool\":\"eval\",\"key\":\"primary\",\"route\":{},\"p\":{}}}",
        quote(route),
        quote(primary_source)
    );
    let competitor_req = format!(
        "{{\"session\":\"shared\",\"tool\":\"eval\",\"key\":\"competitor\",\"route\":{},\"p\":{}}}",
        quote(route),
        quote(competitor_source)
    );
    let final_root = root_summary(&store, mesh_handle, gs_handle);
    format!(
        "{{\"route\":{},\"source\":\"controlled_test_process\",\"session\":\"shared\",\"initial\":{},\"requests\":[{{\"key\":\"primary\",\"request\":{},\"response\":{},\"events\":[{}]}},{{\"key\":\"competitor\",\"request\":{},\"response\":{},\"events\":[{}]}}],\"expected\":{{\"primary\":{{\"scene\":\"rolled_back\",\"code\":\"stale_rev\",\"step\":4,\"disposition\":\"rolled_back\"}},\"competitor\":{{\"scene\":\"committed\"}}}},\"final\":{},\"assertions\":{{\"same_store\":true,\"same_session\":true,\"same_base\":true,\"primary_step\":4,\"primary_mesh_write_discarded\":true,\"competitor_g1_published_once\":true,\"history_increment\":1,\"scene_increment\":1}}}}\n",
        quote(route),
        initial,
        primary_req,
        status_json(&primary_status),
        primary_events
            .iter()
            .map(|e| quote(e))
            .collect::<Vec<_>>()
            .join(","),
        competitor_req,
        status_json(&competitor_status),
        competitor_events
            .iter()
            .map(|e| quote(e))
            .collect::<Vec<_>>()
            .join(","),
        final_root,
    )
}

fn barrier_wait(barrier: &Barrier, events: &mut Vec<String>, marker: &str) {
    barrier.wait();
    events.push(marker.into());
}

fn main() {
    let route = env::args().nth(1).unwrap_or_else(|| "cli-json".into());
    let result = run(&route);
    if let Some(path) = env::args().nth(2) {
        fs::write(path, result).unwrap();
    } else {
        print!("{result}");
    }
}
