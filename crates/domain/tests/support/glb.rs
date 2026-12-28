//! Hand-built input independent of the production encoder. The three faces
//! share POSITION, but use two different sets of corner normals and UVs.
pub fn fixture(from: &str, to: &str) -> Vec<u8> {
    let mut bin = vec![0; 4];
    for p in [[0.0f32, 0., 0.], [1., 0., 0.], [0., 1., 0.]] {
        bin.extend(
            p.into_iter()
                .chain([0., 0., 1., 1., 0., 0.])
                .flat_map(f32::to_le_bytes),
        );
        bin.extend([0, 255, 0, 0]);
        bin.extend([65535u16, 0].into_iter().flat_map(u16::to_le_bytes));
    }
    bin.extend([42, 0, 1, 2]);
    let png = bin.len();
    bin.extend(PNG);
    while !bin.len().is_multiple_of(4) {
        bin.push(0)
    }
    let jpg = bin.len();
    bin.extend(JPEG);
    let mut json=r#"{
    "asset":{"version":"2.0"},"buffers":[{"byteLength":SIZE}],
    "bufferViews":[{"buffer":0,"byteOffset":4,"byteLength":132,"byteStride":44},
        {"buffer":0,"byteOffset":136,"byteLength":4},
        {"buffer":0,"byteOffset":PNG_START,"byteLength":PNG_LEN},
        {"buffer":0,"byteOffset":JPG_START,"byteLength":JPG_LEN}],
    "accessors":[
        {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","min":[0,0,0],"max":[1,1,0]},
        {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","byteOffset":12},
        {"bufferView":0,"componentType":5126,"count":3,"type":"VEC3","byteOffset":24},
        {"bufferView":0,"componentType":5121,"normalized":true,"count":3,"type":"VEC2","byteOffset":36},
        {"bufferView":0,"componentType":5123,"normalized":true,"count":3,"type":"VEC2","byteOffset":40},
        {"bufferView":1,"componentType":5121,"count":3,"type":"SCALAR","byteOffset":1}],
    "images":[{"bufferView":2,"mimeType":"image/png"},{"bufferView":3,"mimeType":"image/jpeg"}],
    "samplers":[{"wrapS":33071}],"textures":[{"source":1,"sampler":0},{"source":0},{"source":0,"sampler":0}],
    "materials":[{"name":"材质\ud83c\udfa8","pbrMetallicRoughness":{"baseColorTexture":{"index":1}}},
        {"pbrMetallicRoughness":{"baseColorTexture":{"index":0},"baseColorFactor":[1,0.5,1,1]}},
        {"pbrMetallicRoughness":{"baseColorTexture":{"index":1}}}],
    "meshes":[{"primitives":[
        {"attributes":{"POSITION":0,"NORMAL":1,"TEXCOORD_0":3},"indices":5,"material":2},
        {"attributes":{"POSITION":0,"NORMAL":2,"TEXCOORD_0":4},"mode":4,"material":1},
        {"attributes":{"POSITION":0,"NORMAL":1,"TEXCOORD_0":3},"material":0}]}],
    "nodes":[{"translation":[10,20,30],"scale":[2,3,4],"rotation":[0,0,0.7071067811865476,0.7071067811865476],"children":[1]},
        {"matrix":[1,0,0,0,0,1,0,0,0,0,1,0,1,2,3,1],"mesh":0,"children":[2]},{"name":"叶"}],
    "scene":0,"scenes":[{"nodes":[0]}]}"#.to_owned();
    for (key, n) in [
        ("SIZE", bin.len()),
        ("PNG_START", png),
        ("PNG_LEN", PNG.len()),
        ("JPG_START", jpg),
        ("JPG_LEN", JPEG.len()),
    ] {
        json = json.replace(key, &n.to_string())
    }
    if !from.is_empty() {
        assert!(json.contains(from));
        json = json.replacen(from, to, 1)
    }
    while !json.len().is_multiple_of(4) {
        json.push(' ')
    }
    while !bin.len().is_multiple_of(4) {
        bin.push(0)
    }
    let mut bytes = Vec::new();
    bytes.extend(
        [
            0x46546c67,
            2,
            (28 + json.len() + bin.len()) as u32,
            json.len() as u32,
            0x4e4f534a,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes),
    );
    bytes.extend(json.bytes());
    bytes.extend((bin.len() as u32).to_le_bytes());
    bytes.extend(b"BIN\0");
    bytes.extend(bin);
    bytes
}

pub fn invalid() -> Vec<(&'static str, Vec<u8>)> {
    let mut cases = Vec::new();
    for key in ["animations", "skins"] {
        cases.push((
            "unsupported",
            fixture("{", &format!(r#"{{"{key}":[{{}}],"#)),
        ))
    }
    for ext in [
        "KHR_draco_mesh_compression",
        "EXT_meshopt_compression",
        "VENDOR_unknown",
    ] {
        cases.push((
            "unsupported",
            fixture("{", &format!(r#"{{"extensionsRequired":["{ext}"],"#)),
        ))
    }
    for mode in [0, 1, 2, 3, 5, 6] {
        cases.push((
            "unsupported",
            fixture(r#""mode":4"#, &format!(r#""mode":{mode}"#)),
        ))
    }
    for (key, field) in [
        ("primitives", r#""weights":[1]"#),
        ("mesh", r#""weights":[1]"#),
        ("mesh", r#""skin":0"#),
        ("attributes", r#""targets":[{}]"#),
        ("componentType", r#""sparse":{}"#),
        ("byteLength", r#""uri":"never.bin""#),
        ("mimeType", r#""uri":"never.png""#),
    ] {
        let pattern = format!(r#""{key}":"#);
        cases.push((
            "unsupported",
            fixture(&pattern, &format!("{field},{pattern}")),
        ))
    }
    for (a, b) in [
        ("\"count\":3", "\"count\":4"),
        ("\"byteStride\":44", "\"byteStride\":42"),
        ("\"byteLength\":132", "\"byteLength\":131"),
        ("\"material\":2", "\"material\":3"),
        ("\"source\":1", "\"source\":2"),
        ("\"index\":1", "\"index\":3"),
        ("\"sampler\":0", "\"sampler\":1"),
        ("\"indices\":5", "\"indices\":50"),
        ("\"bufferView\":2", "\"bufferView\":4"),
        ("image/png", "image/jpeg"),
        ("\"children\":[2]", "\"children\":[0]"),
        ("\"children\":[1]", "\"children\":[1,2]"),
        ("\"nodes\":[0]", "\"nodes\":[1]"),
        ("\"scene\":0", "\"scene\":1"),
        ("\"byteOffset\":12", "\"byteOffset\":14"),
        ("\"normalized\":true", "\"normalized\":false"),
        ("\"componentType\":5126", "\"componentType\":5123"),
        ("\"max\":[1", "\"max\":[2"),
        ("\"version\":\"2.0\"", "\"version\":02"),
        ("\"matrix\":", "\"scale\":[1,1,1],\"matrix\":"),
    ] {
        cases.push(("bad_args", fixture(a, b)))
    }
    for at in [0, 4, 8, 12, 16] {
        let mut bytes = fixture("", "");
        bytes[at] ^= 1;
        cases.push(("bad_args", bytes));
    }
    let mut bytes = fixture("", "");
    let start = 28 + u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    bytes[start + 137] = 255;
    cases.push(("bad_args", bytes));
    cases
}
pub const JPEG: &[u8] = &[
    255, 216, 255, 224, 0, 16, 74, 70, 73, 70, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0, 255, 219, 0, 67, 0, 8,
    6, 6, 7, 6, 5, 8, 7, 7, 7, 9, 9, 8, 10, 12, 20, 13, 12, 11, 11, 12, 25, 18, 19, 15, 20, 29, 26,
    31, 30, 29, 26, 28, 28, 32, 36, 46, 39, 32, 34, 44, 35, 28, 28, 40, 55, 41, 44, 48, 49, 52, 52,
    52, 31, 39, 57, 61, 56, 50, 60, 46, 51, 52, 50, 255, 219, 0, 67, 1, 9, 9, 9, 12, 11, 12, 24,
    13, 13, 24, 50, 33, 28, 33, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50,
    50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50,
    50, 50, 50, 50, 50, 50, 50, 50, 50, 255, 192, 0, 17, 8, 0, 2, 0, 2, 3, 1, 34, 0, 2, 17, 1, 3,
    17, 1, 255, 196, 0, 21, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 6, 255, 196, 0,
    20, 16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 196, 0, 21, 1, 1, 1, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 7, 255, 196, 0, 20, 17, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 255, 218, 0, 12, 3, 1, 0, 2, 17, 3, 17, 0, 63, 0, 134, 0, 138, 155, 255, 217,
];
pub const PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2, 8, 2, 0,
    0, 0, 253, 212, 154, 115, 0, 0, 0, 22, 73, 68, 65, 84, 120, 218, 99, 20, 9, 184, 195, 192, 192,
    192, 196, 192, 192, 192, 192, 192, 0, 0, 14, 98, 1, 68, 132, 116, 199, 252, 0, 0, 0, 0, 73, 69,
    78, 68, 174, 66, 96, 130,
];
