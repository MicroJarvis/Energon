//! RGBA8, filter None, RFC 1950 stream with stored DEFLATE blocks.
use super::SIDE;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};

fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) -> io::Result<()> {
    let n = i32::try_from(payload.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
    out.extend(n.to_be_bytes());
    out.extend(tag);
    out.extend(payload);
    let mut crc = !0u32;
    for &b in tag.iter().chain(payload) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    out.extend((!crc).to_be_bytes());
    Ok(())
}

pub(super) fn encode(rgba: &[u8], json: &str) -> io::Result<Vec<u8>> {
    encode_grid(rgba, json, SIDE, SIDE, None)
}

pub(super) fn encode_grid(
    rgba: &[u8],
    json: &str,
    width: usize,
    height: usize,
    diagnostics: Option<&[u8]>,
) -> io::Result<Vec<u8>> {
    if ![super::TILE, SIDE].contains(&width)
        || ![super::TILE, SIDE].contains(&height)
        || rgba.len() != width * height * 4
        || diagnostics.is_some_and(|bytes| bytes.len() != width * height * 5)
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = [0u8; 13];
    header[..4].copy_from_slice(&(width as u32).to_be_bytes());
    header[4..8].copy_from_slice(&(height as u32).to_be_bytes());
    header[8..10].copy_from_slice(&[8, 6]);
    chunk(&mut out, b"IHDR", &header)?;
    chunk(&mut out, b"sRGB", &[0])?;
    let mut manifest = b"energon.view\0\0\0\0\0".to_vec();
    manifest.extend(json.as_bytes());
    chunk(&mut out, b"iTXt", &manifest)?;
    if let Some(bytes) = diagnostics {
        chunk(&mut out, b"enDZ", bytes)?;
    }
    let mut stream = vec![0x78, 0x01];
    let (mut a, mut b) = (1u32, 0u32);
    // One independently byte-aligned stored block per filtered row.
    let len = (1 + width * 4) as u16;
    for (y, row) in rgba.chunks_exact(4 * width).enumerate() {
        stream.push(u8::from(y + 1 == height));
        stream.extend(len.to_le_bytes());
        stream.extend((!len).to_le_bytes());
        stream.push(0);
        stream.extend(row);
        for &byte in std::iter::once(&0).chain(row) {
            a = (a + u32::from(byte)) % 65521;
            b = (b + a) % 65521;
        }
    }
    stream.extend(((b << 16) | a).to_be_bytes());
    chunk(&mut out, b"IDAT", &stream)?;
    chunk(&mut out, b"IEND", &[])?;
    Ok(out)
}

pub(crate) fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    stage(path, |f| f.write_all(bytes))
}

fn stage(path: &Path, write: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    for _ in 0..32 {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_file_name(format!(".energon-view-{}-{n}", std::process::id()));
        if temp.file_name().unwrap().eq_ignore_ascii_case(name) {
            continue;
        }
        let mut file = match File::create_new(&temp) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            other => other?,
        };
        let result = write(&mut file).and_then(|()| file.sync_all());
        drop(file);
        // hard_link is a single no-replace publication on the same filesystem.
        let result = result.and_then(|()| fs::hard_link(&temp, path));
        let cleanup = fs::remove_file(temp);
        return result.and(cleanup);
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_png_decode_every_pixel() {
        let dir = std::env::temp_dir().join(format!("g4-png-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let mut rgba = Vec::with_capacity(SIDE * SIDE * 4);
        for y in 0..SIDE {
            for x in 0..SIDE {
                rgba.extend([x as u8, y as u8, ((y >> 8) * 3 + (x >> 8)) as u8, 255]);
            }
        }
        let bytes = encode(&rgba, r#"{"synthetic":true}"#).unwrap();
        let path = dir.join("out.png");
        let raw = dir.join("original.rgba");
        publish(&path, &bytes).unwrap();
        fs::write(&raw, &rgba).unwrap();
        let result = std::process::Command::new("python3")
            .args(["-I", "-B", "tests/four_view.py", "synthetic"])
            .arg(&dir)
            .arg("pattern")
            .status();
        fs::remove_file(path).unwrap();
        fs::remove_file(raw).unwrap();
        fs::remove_dir(dir).unwrap();
        assert!(result.unwrap().success());
        assert!(encode(&rgba[1..], "{}").is_err());
    }

    #[test]
    fn partial_write_and_collision_leave_no_stage() {
        let dir = std::env::temp_dir().join(format!("g4-write-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("out.png");
        let failed = stage(&file, |f| {
            f.write_all(b"partial")?;
            assert!(!file.exists());
            Err(io::ErrorKind::WriteZero.into())
        });
        assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::WriteZero);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        publish(&file, b"original").unwrap();
        assert_eq!(
            publish(&file, b"replacement").unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read(&file).unwrap(), b"original");
        fs::remove_file(&file).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
