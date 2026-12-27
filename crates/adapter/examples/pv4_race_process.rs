//! Controlled B4 race evidence. Both requests are parsed from a real JSON or
//! pipe plan, admitted into one SceneStore, staged past the write barrier, and
//! then committed in a deterministic order. This is a test-process boundary,
//! never a production fault or transport control frame.
use energon_adapter::plan;
use energon_domain::{
    Axis, CanonicalPlan, Field, Metadata, Object, Options, Scene, SceneStore, Status, Step,
    read_mesh_ply_bytes,
};
use std::{
    env, fs,
    sync::{Arc, Barrier},
    thread,
    time::Duration,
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
    read_mesh_ply_bytes(&bytes, &energon_domain::SourceTransform::identity()).unwrap()
}

fn run(route: &str, pipe: bool) -> String {
    let mut scene = Scene::default();
    let handle = scene.insert(Object::Mesh(mesh())).unwrap();
    let store = Arc::new(
        SceneStore::new(scene, 0, usize::MAX, |id| Metadata {
            name: id.into(),
            rev: 1,
        })
        .unwrap(),
    );
    let source = if pipe {
        "m1@1|move_x(\"1mm\")".to_owned()
    } else {
        r#"[{"op":"on","args":["m1",1]},{"op":"move_x","args":["1mm"]}]"#.to_owned()
    };
    let parsed = if pipe {
        plan::parse_pipe(&source).unwrap()
    } else {
        plan::parse(&source).unwrap()
    };
    let steps = parsed
        .steps()
        .iter()
        .map(|step| match step.args.as_slice() {
            [plan::Argument::Object(name), plan::Argument::Revision(rev)] => Step::On(
                store
                    .snapshot()
                    .state()
                    .objects()
                    .resolve(name.as_str())
                    .unwrap(),
                *rev,
            ),
            _ => Step::Action,
        })
        .collect::<Vec<_>>();
    let canonical = CanonicalPlan {
        tool: "eval".into(),
        parameters: source.as_bytes().to_vec(),
        steps: steps.clone(),
        options: Options {
            if_rev: Some(0),
            reserve_bytes: 0,
            budget_bytes: usize::MAX,
        },
    };
    let barrier = Arc::new(Barrier::new(2));
    let first_plan = canonical.clone();
    let first = {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            let batch = store.begin_request("shared", "first", first_plan).unwrap();
            let batch = batch.step(|_| Ok(())).unwrap();
            barrier.wait();
            let batch = batch
                .step(|editor| {
                    let value = editor.read(Field::Position(Axis::X), 0)?;
                    editor.write(Field::Position(Axis::X), 0, value + 1.0)?;
                    Ok(())
                })
                .unwrap();
            barrier.wait();
            batch.commit(1)
        })
    };
    let second_plan = canonical.clone();
    let second = {
        let store = Arc::clone(&store);
        let barrier = Arc::clone(&barrier);
        thread::spawn(move || {
            let batch = store
                .begin_request("shared", "second", second_plan)
                .unwrap();
            let batch = batch.step(|_| Ok(())).unwrap();
            barrier.wait();
            let batch = batch
                .step(|editor| {
                    let value = editor.read(Field::Position(Axis::X), 0)?;
                    editor.write(Field::Position(Axis::X), 0, value + 2.0)?;
                    Ok(())
                })
                .unwrap();
            barrier.wait();
            thread::sleep(Duration::from_millis(10));
            batch.commit(1)
        })
    };
    let first = first.join().unwrap();
    let second = second.join().unwrap();
    let root = store.snapshot();
    let first_scene = first.scene().unwrap_or("pending");
    let second_scene = second.scene().unwrap_or("pending");
    let failure = [(&first, first_scene), (&second, second_scene)]
        .into_iter()
        .find_map(|(status, scene)| match status {
            Status::Rejected(failure) => Some(format!(
                r#"{{"scene":"{scene}","code":"{}","step":{},"disposition":"{:?}"}}"#,
                status.error().unwrap().0,
                failure.step,
                failure.disposition
            )),
            _ => None,
        })
        .unwrap_or_else(|| "null".into());
    format!(
        r#"{{"route":"{route}","source":"controlled_test_process","requests":2,"first":"{first_scene}","second":"{second_scene}","failure":{failure},"scene_rev":{},"history":{},"x":{}}}"#,
        root.state().rev(),
        root.history().len(),
        match root.state().objects().get(handle).unwrap() {
            Object::Mesh(mesh) => mesh.position(0).unwrap()[0],
            Object::Gaussians(_) => unreachable!(),
        }
    )
}

fn main() {
    let route = env::args().nth(1).unwrap_or_else(|| "cli-json".into());
    let result = run(&route, route.ends_with("pipe"));
    if let Some(path) = env::args().nth(2) {
        fs::write(path, format!("{result}\n")).unwrap();
    } else {
        println!("{result}");
    }
}
