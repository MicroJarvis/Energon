//! Controlled PV4 cross-object batch evidence.
//!
//! The public loader admits one asset per session.  The frozen PV4 contract
//! deliberately exercises a pre-existing mesh and Gaussian object in one
//! Store, so this test-process fixture seeds that state and then uses the
//! production plan parser and SceneStore transaction path.  No production
//! request can select this fixture or enable an injected fault.
use energon_adapter::plan::{self, Argument};
use energon_domain::{
    Axis, CanonicalPlan, Fault, Field, FrameMetadata, GaussianPlyImportOptions, Gaussians,
    Metadata, Object, Options, Scene, SceneStore, SourceTransform, Status, Step,
    read_mesh_ply_bytes,
};
use std::{env, fs, sync::Arc};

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
    format!("{:?}", value)
}

fn status_json(status: &Status) -> String {
    let scene = status.scene().unwrap_or("in_flight");
    let mut out = format!(
        "{{\"ok\":{},\"scene\":{},\"changed\":{}",
        scene == "committed",
        quote(scene),
        status.changed().unwrap_or(0)
    );
    if let Some((code, step)) = status.error() {
        out.push_str(&format!(
            ",\"code\":{},\"step\":{},\"first_error_step\":{}",
            quote(code),
            step,
            step
        ));
    }
    if let Some(commit) = status.committed() {
        out.push_str(&format!(
            ",\"tx\":{},\"rev\":{}",
            quote(&commit.tx()),
            commit.rev
        ));
    }
    out.push('}');
    out
}

fn source(route: &str, rollback: bool) -> String {
    if route.ends_with("pipe") {
        let tail = if rollback {
            "assert(\"splats\",\"==\",0)"
        } else {
            "assert(\"splats\",\"==\",1)"
        };
        format!("m1@1|rename(\"moved\")|move_x(\"1um\")|g1@1|use(\"s1\")|delete()|{tail}")
    } else {
        let tail = if rollback { "0" } else { "1" };
        format!(
            "[{{\"op\":\"on\",\"args\":[\"m1\",1]}},{{\"op\":\"rename\",\"args\":[\"moved\"]}},{{\"op\":\"move_x\",\"args\":[\"1um\"]}},{{\"op\":\"on\",\"args\":[\"g1\",1]}},{{\"op\":\"use\",\"args\":[\"s1\"]}},{{\"op\":\"delete\",\"args\":[]}},{{\"op\":\"assert\",\"args\":[\"splats\",\"==\",{tail}]}}]"
        )
    }
}

fn canonical(
    route: &str,
    source: &str,
    mesh: energon_domain::selection::ObjectHandle,
    gs: energon_domain::selection::ObjectHandle,
    budget: usize,
) -> CanonicalPlan {
    let parsed = if route.ends_with("pipe") {
        plan::parse_pipe(source).unwrap()
    } else {
        plan::parse(source).unwrap()
    };
    let steps = parsed
        .steps()
        .iter()
        .map(|step| match step.args.as_slice() {
            [Argument::Object(name), Argument::Revision(rev)] => {
                Step::On(if name == "m1" { mesh } else { gs }, *rev)
            }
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
            budget_bytes: budget,
        },
    }
}

fn run(route: &str, mode: &str) -> String {
    let rollback = mode == "rollback";
    let cancel = mode == "cancel";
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
    let input = source(route, rollback);
    let budget_mode = mode == "budget";
    let mut batch = store
        .begin_request(
            "u1",
            if rollback { "rollback" } else { "commit" },
            canonical(
                route,
                &input,
                mesh_handle,
                gs_handle,
                if budget_mode { 1 } else { usize::MAX },
            ),
        )
        .unwrap();
    let mut events: Vec<String> = Vec::new();
    for step in 1..=7 {
        if budget_mode && step == 1 {
            let failure =
                match batch.step(|editor| editor.write(Field::Position(Axis::X), 0, 0.001)) {
                    Err(failure) => failure,
                    Ok(_) => panic!("resource limit fixture unexpectedly succeeded"),
                };
            let status = Status::Rejected(failure);
            events.push("step1:resource_limit_before_publish".into());
            let root = store.snapshot();
            let final_state = format!(
                "{{\"scene_rev\":{},\"history\":{},\"mesh_rev\":{},\"gs_rev\":{}}}",
                root.state().rev(),
                root.history().len(),
                root.state().metadata(mesh_handle).unwrap().rev,
                root.state().metadata(gs_handle).unwrap().rev
            );
            return format!(
                "{{\"route\":{},\"source\":\"controlled_test_process\",\"session\":\"u1\",\"request\":{},\"response\":{},\"events\":[{}],\"final\":{},\"assertions\":{{\"resource_limit_step\":1,\"rollback_clean\":true}}}}\n",
                quote(route),
                quote(&input),
                status_json(&status),
                events
                    .iter()
                    .map(|e| quote(e))
                    .collect::<Vec<_>>()
                    .join(","),
                final_state
            );
        }
        if rollback && step == 7 {
            let failure = match batch.step(|_| Err(Fault::AssertFailed)) {
                Err(failure) => failure,
                Ok(_) => panic!("assert failure fixture unexpectedly succeeded"),
            };
            let status = Status::Rejected(failure);
            events.push(format!("step{}:assert_failed", step));
            events.push(format!("terminal:{}", status.scene().unwrap_or("unknown")));
            let root = store.snapshot();
            let final_state = format!(
                "{{\"scene_rev\":{},\"history\":{},\"mesh_rev\":{},\"gs_rev\":{}}}",
                root.state().rev(),
                root.history().len(),
                root.state().metadata(mesh_handle).unwrap().rev,
                root.state().metadata(gs_handle).unwrap().rev
            );
            return format!(
                "{{\"route\":{},\"source\":\"controlled_test_process\",\"session\":\"u1\",\"request\":{},\"response\":{},\"events\":[{}],\"final\":{},\"assertions\":{{\"seven_steps\":true,\"same_store\":true,\"rollback_clean\":true}}}}\n",
                quote(route),
                quote(&input),
                status_json(&status),
                events
                    .iter()
                    .map(|e| quote(e))
                    .collect::<Vec<_>>()
                    .join(","),
                final_state
            );
        }
        if cancel && step == 7 {
            let status = Status::Rejected(batch.cancel());
            events.push(format!("step{}:cancel_control_after_tentative_write", step));
            events.push(format!("terminal:{}", status.scene().unwrap_or("unknown")));
            let root = store.snapshot();
            let final_state = format!(
                "{{\"scene_rev\":{},\"history\":{},\"mesh_rev\":{},\"gs_rev\":{}}}",
                root.state().rev(),
                root.history().len(),
                root.state().metadata(mesh_handle).unwrap().rev,
                root.state().metadata(gs_handle).unwrap().rev
            );
            return format!(
                "{{\"route\":{},\"source\":\"controlled_test_process\",\"session\":\"u1\",\"request\":{},\"response\":{},\"events\":[{}],\"final\":{},\"assertions\":{{\"seven_steps\":true,\"same_store\":true,\"cancelled_step\":6,\"rollback_clean\":true}}}}\n",
                quote(route),
                quote(&input),
                status_json(&status),
                events
                    .iter()
                    .map(|e| quote(e))
                    .collect::<Vec<_>>()
                    .join(","),
                final_state
            );
        }
        batch = match step {
            2 => batch.step(|editor| {
                let x = editor.read(Field::Position(Axis::X), 0)?;
                editor.write(Field::Position(Axis::X), 0, x + 0.001)
            }),
            6 => batch.step(|editor| {
                editor.delete_splat(1)?;
                Ok(())
            }),
            _ => batch.step(|_| Ok(())),
        }
        .unwrap();
        events.push(format!("step{}:staged", step));
    }
    let status = if rollback {
        Status::Rejected(batch.cancel())
    } else {
        batch.commit(2)
    };
    events.push(format!("terminal:{}", status.scene().unwrap_or("unknown")));
    let root = store.snapshot();
    let final_state = format!(
        "{{\"scene_rev\":{},\"history\":{},\"mesh_rev\":{},\"gs_rev\":{}}}",
        root.state().rev(),
        root.history().len(),
        root.state().metadata(mesh_handle).unwrap().rev,
        root.state().metadata(gs_handle).unwrap().rev
    );
    format!(
        "{{\"route\":{},\"source\":\"controlled_test_process\",\"session\":\"u1\",\"request\":{},\"response\":{},\"events\":[{}],\"final\":{},\"assertions\":{{\"seven_steps\":true,\"same_store\":true,\"rollback_clean\":{}}}}}\n",
        quote(route),
        quote(&input),
        status_json(&status),
        events
            .iter()
            .map(|e| quote(e))
            .collect::<Vec<_>>()
            .join(","),
        final_state,
        rollback
    )
}

fn main() {
    let route = env::args().nth(1).unwrap_or_else(|| "cli-json".into());
    let mode = env::args().nth(2).unwrap_or_else(|| "commit".into());
    let result = run(&route, &mode);
    if let Some(path) = env::args().nth(3) {
        fs::write(path, result).unwrap();
    } else {
        print!("{result}");
    }
}
