//! Opt-in, local, single-writer MCP sessions. Each immutable record contains
//! the request, input files, and terminal receipts. Only HEAD is replaced.
//! Replay executes scene operations against private files, never output I/O.
use super::{Dispatcher, Hub, Receipt, Value, parse_value, quote};
use std::{
    collections::HashSet,
    fs::{self, File},
    hash::{DefaultHasher, Hasher},
    io::{self, Read, Write},
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

const START: &str = "energon-session-v1";

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "missing, corrupt or incompatible session record",
    )
}

pub(super) fn save_file(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = File::create_new(path)?;
    file.write_all(data)?;
    file.sync_all()
}

// Detect truncation, swapped inputs and missing files. The directory must
// be private and trusted. This checksum does not authenticate the owner.
fn checksum(path: &Path, sync: bool) -> io::Result<u64> {
    let mut hash = DefaultHasher::new();
    let mut entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        hash.write_usize(name.len());
        hash.write(name.as_encoded_bytes());
        let ty = entry.file_type()?;
        if ty.is_dir() {
            hash.write_u8(1);
            hash.write_u64(checksum(&entry.path(), sync)?);
        } else if ty.is_file() {
            hash.write_u8(0);
            let mut file = File::open(entry.path())?;
            let size = file.metadata()?.len();
            hash.write_u64(size);
            let mut remaining = size;
            let mut buffer = vec![0; 65536];
            while remaining != 0 {
                let count = remaining.min(buffer.len() as u64) as usize;
                file.read_exact(&mut buffer[..count])?;
                hash.write(&buffer[..count]);
                remaining -= count as u64;
            }
        } else {
            return Err(invalid());
        }
    }
    if sync {
        File::open(path)?.sync_all()?;
    }
    Ok(hash.finish())
}

pub(super) struct Recording {
    dir: PathBuf,
    pub keys: Vec<String>,
    pub restoring: bool,
    pub child: Option<String>,
}

impl Recording {
    pub fn asset(
        &self,
        index: usize,
        source: &Path,
        bundle: bool,
    ) -> io::Result<(PathBuf, Option<PathBuf>)> {
        let dir = self.dir.join(index.to_string());
        let private = dir.join(source.file_name().ok_or_else(invalid)?);
        if self.restoring {
            return Ok((private, None));
        }
        fs::create_dir(&dir)?;
        if bundle {
            // Let the regular importer validate every path before capture.
            return Ok((source.into(), Some(dir)));
        }
        let mut input = File::open(source)?;
        if !input.metadata()?.is_file() {
            return Err(invalid());
        }
        let mut file = File::create_new(&private)?;
        io::copy(&mut input, &mut file)?;
        file.sync_all()?;
        Ok((private, None))
    }
}

pub(super) struct Journal {
    directory: File,
    path: PathBuf,
    head: String,
}

impl Journal {
    pub fn open(path: &Path, hub: &mut Hub) -> io::Result<Self> {
        if hub.session_ttl.is_some() {
            return Err(io::Error::other(
                "temporary session TTL cannot be combined with a session directory",
            ));
        }
        if !path.try_exists()? {
            fs::DirBuilder::new().mode(0o700).create(path)?;
        }
        if !path.symlink_metadata()?.is_dir() {
            return Err(invalid());
        }
        let path = path.canonicalize()?;
        let directory = File::open(&path)?;
        directory
            .try_lock()
            .map_err(|e| io::Error::other(format!("session lock: {e}")))?;
        let pointer = path.join("HEAD");
        if fs::read_dir(&path)?.next().is_none() {
            save_file(&pointer, START.as_bytes())?;
            directory.sync_all()?;
        }
        if !pointer.symlink_metadata()?.is_file() {
            return Err(invalid());
        }
        let head = fs::read_to_string(pointer)?;
        let mut cursor = head.clone();
        let mut seen = HashSet::new();
        let mut chain = Vec::new();
        while cursor != START {
            let (name, sum) = cursor.split_once(' ').ok_or_else(invalid)?;
            if name.parse::<u128>().is_err() || !seen.insert(name.to_owned()) {
                return Err(invalid());
            }
            let dir = path.join(name);
            if !dir.symlink_metadata()?.is_dir() || checksum(&dir, false)?.to_string() != sum {
                return Err(invalid());
            }
            let data = fs::read_to_string(dir.join("record"))?;
            let (previous, record) = data.split_once('\n').ok_or_else(invalid)?;
            cursor = previous.into();
            chain.push((dir, record.to_owned()));
        }
        for (dir, data) in chain.into_iter().rev() {
            restore(hub, dir, &data)?;
        }
        Ok(Self {
            directory,
            path,
            head,
        })
    }

    pub fn dispatch(&mut self, d: &mut Dispatcher, tool: &str, args: &str) -> io::Result<String> {
        let name = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos()
            .to_string();
        let dir = self.path.join(&name);
        fs::create_dir(&dir)?;
        d.recording = Some(Recording {
            dir: dir.clone(),
            keys: Vec::new(),
            restoring: false,
            child: None,
        });
        let reply = d.dispatch(tool, args);
        let recording = d.recording.take().ok_or_else(invalid)?;
        if recording.keys.is_empty() {
            fs::remove_dir(&dir)?;
            return Ok(reply);
        }
        let mut receipts = Vec::new();
        for key in recording.keys {
            let r = d.receipts.get(&key).ok_or_else(invalid)?;
            receipts.push(format!(
                "[{},{},{}]",
                quote(&key),
                quote(&r.fingerprint),
                quote(&r.body)
            ));
        }
        let counters = d
            .store
            .as_ref()
            .map_or([0, 0], |s| s.snapshot().state().objects().name_counters());
        let data = format!(
            "{}\n[{},{},{},{counters:?},[{}]]",
            self.head,
            quote(&d.session),
            quote(tool),
            quote(args),
            receipts.join(",")
        );
        save_file(&dir.join("record"), data.as_bytes())?;
        let head = format!("{name} {}", checksum(&dir, true)?);
        let temp = self.path.join(format!(".head-{name}"));
        save_file(&temp, head.as_bytes())?;
        self.directory.sync_all()?;
        fs::rename(temp, self.path.join("HEAD"))?;
        self.directory.sync_all()?;
        self.head = head;
        Ok(reply)
    }
}

fn text(value: &Value) -> io::Result<&str> {
    value.text().map_err(|_| invalid())
}

fn restore(hub: &mut Hub, dir: PathBuf, data: &str) -> io::Result<()> {
    let Value::Array(fields) = parse_value(data).map_err(|_| invalid())? else {
        return Err(invalid());
    };
    let [
        session,
        tool,
        args,
        Value::Array(counts),
        Value::Array(rows),
    ] = fields.as_slice()
    else {
        return Err(invalid());
    };
    let session = text(session)?;
    let tool = text(tool)?;
    let d = hub
        .sessions
        .entry(session.into())
        .or_insert_with(|| Dispatcher::with_controls(session, Arc::clone(&hub.controls)));
    let mut receipts = Vec::new();
    for row in rows {
        let [key, fingerprint, body] = row.array().map_err(|_| invalid())? else {
            return Err(invalid());
        };
        let key = text(key)?;
        if d.receipts.contains_key(key) {
            return Err(invalid());
        }
        receipts.push((
            key.to_owned(),
            Receipt {
                fingerprint: text(fingerprint)?.into(),
                body: text(body)?.into(),
            },
        ));
    }
    let (key, last) = receipts.last().ok_or_else(invalid)?;
    let Value::Object(body) = parse_value(&last.body).map_err(|_| invalid())? else {
        return Err(invalid());
    };
    // A failed post-commit export can still have a committed parent.
    if matches!(tool, "eval" | "tx")
        && (body.get("ok") == Some(&Value::Bool(true))
            || body.get("scene") == Some(&Value::String("committed".into())))
    {
        let child = (receipts.len() == 2).then(|| receipts[0].1.body.clone());
        d.recording = Some(Recording {
            dir,
            keys: Vec::new(),
            restoring: true,
            child,
        });
        let response = d.dispatch(tool, text(args)?);
        d.recording = None;
        if d.receipts
            .get(key)
            .is_none_or(|r| r.fingerprint != last.fingerprint)
        {
            return Err(invalid());
        }
        let normalize = |json: &str| -> io::Result<_> {
            let Value::Object(mut obj) = parse_value(json).map_err(|_| invalid())? else {
                return Err(invalid());
            };
            // A restored history edge can be hot even if originally cold.
            for k in ["source", "verified_pages", "cold_pages"] {
                obj.remove(k);
            }
            Ok(obj)
        };
        if normalize(&response)? != normalize(&last.body)? {
            return Err(invalid());
        }
    }
    if let Some(store) = &d.store {
        let [mesh, gs] = counts.as_slice() else {
            return Err(invalid());
        };
        let count = |v: &Value| {
            v.number()
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(invalid)
        };
        store
            .snapshot()
            .state()
            .objects()
            .reserve_names([count(mesh)?, count(gs)?]);
    }
    d.receipts.extend(receipts);
    Ok(())
}
