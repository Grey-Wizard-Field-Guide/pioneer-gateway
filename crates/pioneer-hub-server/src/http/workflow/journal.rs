//! One writer per data root. Rename the synced intent before touching either log.
//! Recovery may only complete an exact prefix at the recorded offsets.
use super::*;
use crate::sqlite_ffi::{SqlParam::Text, SqliteConn};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::OpenOptionsExt;
const PRE: &str = ".workflow.prepare";
const END: &str = ".workflow.commit";
const LOG: &str = "workflow.jsonl";
fn invalid() -> ServerError {
    ServerError::EventLog("Workflow journal pending or inconsistent. Stop writes and restart Hub to reconcile before downgrade".into())
}
fn sync(dir: &Path) -> Result<()> {
    Ok(fs::File::open(dir)?.sync_all()?)
}
fn size(path: &Path) -> Result<u64> {
    match path.symlink_metadata() {
        Ok(m) if m.is_file() => Ok(m.len()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        _ => Err(invalid()),
    }
}
#[derive(Serialize, Deserialize)]
struct Part {
    offset: u64,
    bytes: String,
    digest: String,
}
impl Part {
    fn new(path: &Path, bytes: String) -> Result<Self> {
        let offset = size(path)?;
        Ok(Self {
            offset,
            digest: hash(&(offset, &bytes)),
            bytes,
        })
    }
    fn apply(&self, path: &Path, partial: bool) -> Result<()> {
        if self.digest != hash(&(self.offset, &self.bytes)) {
            return Err(invalid());
        }
        if self.bytes.is_empty() {
            return Ok(());
        }
        let len = size(path)?;
        if len < self.offset || len - self.offset > self.bytes.len() as u64 {
            return Err(invalid());
        }
        let mut f = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .mode(0o600)
            .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits() as i32)
            .open(path)?;
        f.seek(SeekFrom::Start(self.offset))?;
        let mut tail = Vec::new();
        f.read_to_end(&mut tail)?;
        let rest = self
            .bytes
            .as_bytes()
            .strip_prefix(tail.as_slice())
            .ok_or_else(invalid)?;
        if partial {
            f.write_all(&rest[..rest.len() / 2])?;
            f.sync_all()?;
            return Err(invalid());
        }
        f.write_all(rest)?;
        f.sync_all()?;
        Ok(())
    }
}
#[derive(Serialize, Deserialize)]
struct Intent {
    segment: u32,
    main: Part,
    side: Part,
}
fn file(dir: &Path, n: u32) -> PathBuf {
    dir.join(format!("events-{n:04}.jsonl"))
}
fn finish(dir: &Path, cut: u8) -> Result<()> {
    let prepare = dir.join(PRE);
    let commit = dir.join(END);
    let pending = prepare.try_exists()?;
    if pending && commit.try_exists()? {
        return Err(invalid());
    }
    if !pending && !commit.try_exists()? {
        return Ok(());
    }
    let (txn, digest): (Intent, String) =
        serde_json::from_slice(&fs::read(if pending { &prepare } else { &commit })?)?;
    if hash(&txn) != digest {
        return Err(invalid());
    }
    txn.main.apply(&file(dir, txn.segment), cut == 3)?;
    if cut == 4 {
        return Err(invalid());
    }
    txn.side.apply(&dir.join(LOG), cut == 5)?;
    sync(dir)?;
    if cut == 6 {
        return Err(invalid());
    }
    if pending {
        fs::rename(prepare, &commit)?;
        sync(dir)?;
    }
    if cut == 7 {
        return Err(invalid());
    }
    Ok(())
}
pub fn ready(dir: &Path) -> Result<()> {
    if dir.join(PRE).try_exists()? || dir.join(END).try_exists()? {
        return Err(invalid());
    }
    Ok(())
}
pub fn clear(dir: &Path) -> Result<()> {
    if dir.join(END).try_exists()? {
        fs::remove_file(dir.join(END))?;
        sync(dir)?;
    }
    Ok(())
}
pub fn start(root: &Path, enabled: bool) -> Result<HubLockGuard> {
    let lock = HubLockGuard::acquire(root, None)?;
    if root.join("projects").is_dir() {
        for e in fs::read_dir(root.join("projects"))? {
            let e = e?;
            if !e.file_type()?.is_dir() {
                continue;
            }
            let dir = e.path();
            if enabled {
                finish(&dir, 0)?;
                clear(&dir)?;
            } else {
                ready(&dir)?;
            }
        }
    }
    Ok(lock)
}
pub fn commit(log: &EventLog, events: &[EventRecord], record: &Value, cut: u8) -> Result<()> {
    let dir = log.project_dir();
    ready(dir)?;
    let mut main = String::new();
    for e in events {
        main += &serde_json::to_string(e)?;
        main.push('\n');
    }
    let mut segment = match log.list_segments()?.last() {
        None => 1,
        Some(p) => p
            .file_stem()
            .and_then(|v| v.to_str())
            .and_then(|v| v.strip_prefix("events-"))
            .and_then(|v| v.parse::<u32>().ok())
            .ok_or_else(invalid)?,
    };
    let len = size(&file(dir, segment))?;
    if len > 0 && len + main.len() as u64 > crate::event_log::DEFAULT_MAX_SEGMENT_BYTES {
        segment = segment.checked_add(1).ok_or_else(invalid)?;
    }
    let txn = Intent {
        segment,
        main: Part::new(&file(dir, segment), main)?,
        side: Part::new(
            &dir.join(LOG),
            serde_json::to_string(&(record, hash(record)))? + "\n",
        )?,
    };
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    let bytes = serde_json::to_vec(&(&txn, hash(&txn)))?;
    if cut == 1 {
        temp.write_all(&bytes[..bytes.len() / 2])?;
        return Err(invalid());
    }
    temp.write_all(&bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(dir.join(PRE)).map_err(|e| e.error)?;
    sync(dir)?;
    if cut == 2 {
        return Err(invalid());
    }
    finish(dir, cut)
}
pub fn project(db: &SqliteConn, row: &Value) -> Result<()> {
    db.execute(
        "INSERT INTO workflow_events(seq,record) VALUES(?,?)",
        &[Text(&row["seq"].to_string()), Text(&row.to_string())],
    )
}
pub fn rebuild(dir: &Path, p: &str) -> Result<Vec<Value>> {
    let path = dir.join(LOG);
    let len = size(&path)?;
    let text = if len > 0 {
        fs::read_to_string(path)?
    } else {
        String::new()
    };
    if len > 0 && !text.ends_with('\n') {
        return Err(invalid());
    }
    let db = SqliteConn::open(&dir.join("index.sqlite"))?;
    db.with_transaction(|db|{
 db.execute_batch("CREATE TABLE IF NOT EXISTS workflow_events(seq INTEGER PRIMARY KEY,record TEXT NOT NULL); DELETE FROM workflow_events;")?;
 for (i,line) in text.lines().enumerate(){
 let (r,d):(Value,String)=serde_json::from_str(line)?;
 if r["seq"]!=i+1||r["project"]!=p||hash(&r)!=d{return Err(invalid())}
 project(db,&r)?;}
 db.query_map("SELECT record FROM workflow_events ORDER BY seq",&[],|r|Ok(serde_json::from_str(&r.get_string(0)?)?))
 })
}
#[test]
fn recover_each_boundary() {
    for cut in 1..=7 {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        crate::seed::seed_pioneer_0_1_0(root).unwrap();
        let dir = root.join("projects/pioneer");
        let log = EventLog::open(&dir).unwrap();
        let mut events = log.read_all().unwrap();
        let (baseline, _) = HubState::open(root, LiveProbeConfig::default()).unwrap();
        let mut story = baseline.snapshot().unwrap().0.stories[0].clone();
        drop(baseline);
        story.summary = "Recovered human outcome.".into();
        let event = EventRecord::from_entity(
            events.len() as u64 + 1,
            &events[0].ts,
            "fixture",
            story.id.as_str(),
            EntityKind::Story,
            &story,
        )
        .unwrap();
        let row = json!({"seq":1,"project":"pioneer","story":story.id,"kind":"outcome"});
        assert!(commit(&log, &[event.clone()], &row, cut).is_err());
        if cut > 1 {
            assert!(start(root, false).is_err());
            events.push(event);
        }
        for _ in 0..2 {
            let guard = start(root, true).unwrap();
            assert_eq!(log.read_all().unwrap(), events);
            let index = dir.join("index.sqlite");
            if index.exists() {
                fs::remove_file(index).unwrap();
            }
            let (hub, _) = HubState::open_with_lock(
                root,
                guard,
                crate::projection::PROJECTION_SCHEMA_VERSION,
                LiveProbeConfig::default(),
                Arc::new(SystemClock),
            )
            .unwrap();
            assert_eq!(hub.snapshot().unwrap().0.stories.contains(&story), cut > 1);
            assert_eq!(
                rebuild(&dir, "pioneer").unwrap(),
                if cut > 1 { vec![row.clone()] } else { vec![] }
            );
        }
    }
}
