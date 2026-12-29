use super::*;
use crate::sqlite_ffi::{SqlParam::Text, SqliteConn};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;

fn invalid() -> ServerError {
    ServerError::Projection("Invalid priority history".into())
}
fn options() -> fs::OpenOptions {
    let mut o = fs::OpenOptions::new();
    o.custom_flags((rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK).bits() as i32)
        .mode(0o600);
    o
}
pub fn read(dir: &Path, p: &str) -> Result<(usize, Ratings), ServerError> {
    let mut ratings = Ratings::new();
    let mut seq = 0;
    let mut file = match options().read(true).open(dir.join("priorities.jsonl")) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((seq, ratings)),
        Err(e) => return Err(e.into()),
    };
    if !file.metadata()?.is_file() {
        return Err(invalid());
    }
    let mut raw = String::new();
    std::io::Read::read_to_string(&mut file, &mut raw)?;
    if !raw.is_empty() && !raw.ends_with('\n') {
        return Err(invalid());
    }
    for row in raw.lines() {
        let e: Event = serde_json::from_str(row).map_err(|_| invalid())?;
        seq += 1;
        if e.seq != seq
            || e.project_id != p
            || !matches!(e.kind.as_str(), "story" | "epic")
            || !line(&e.by)
            || e.id.is_empty()
            || chrono::DateTime::parse_from_rfc3339(&e.ts).is_err()
            || e.goal_list_revision.len() != 64
            || !e.goal_list_revision.bytes().all(|b| b.is_ascii_hexdigit())
            || e.rating.as_ref().is_some_and(|r| !r.valid())
            || e.clear != e.rating.is_none()
        {
            return Err(invalid());
        }
        ratings.insert((e.kind.clone(), e.id.clone()), e);
    }
    Ok((seq, ratings))
}
fn upsert(db: &SqliteConn, e: &Event) -> Result<(), ServerError> {
    db.execute(
        "INSERT OR REPLACE INTO priority_ratings(project_id,kind,id,record) VALUES(?,?,?,?)",
        &[
            Text(&e.project_id),
            Text(&e.kind),
            Text(&e.id),
            Text(&serde_json::to_string(e)?),
        ],
    )
}

// Only startup and explicit reconciliation rebuild the disposable table.
// Seed the read snapshot from the rows that SQLite actually persisted.
pub fn rebuild(dir: &Path, ratings: &Ratings) -> Result<Ratings, ServerError> {
    let db = SqliteConn::open(&dir.join("index.sqlite"))?;
    db.with_transaction(|db|{
        db.execute_batch("CREATE TABLE IF NOT EXISTS priority_ratings(project_id TEXT,kind TEXT,id TEXT,record TEXT NOT NULL,PRIMARY KEY(project_id,kind,id)); DELETE FROM priority_ratings;")?;
        for e in ratings.values(){upsert(db,e)?;}
        db.query_map("SELECT record FROM priority_ratings",&[],|r|{
            let e:Event=serde_json::from_str(&r.get_string(0)?)?;
            Ok(((e.kind.clone(),e.id.clone()),e))
        }).map(|rows|rows.into_iter().collect())
    })
}
pub fn project(dir: &Path, e: &Event) -> Result<(), ServerError> {
    upsert(&SqliteConn::open(&dir.join("index.sqlite"))?, e)
}

#[derive(PartialEq, Eq)]
pub(super) struct Stamp(u64, u64, i64, i64);
pub fn stamp(dir: &Path) -> Result<Option<Stamp>, ServerError> {
    use std::os::unix::fs::MetadataExt;
    match dir.join("priorities.jsonl").symlink_metadata() {
        Ok(m) if m.is_file() => Ok(Some(Stamp(m.ino(), m.len(), m.ctime(), m.ctime_nsec()))),
        Ok(_) => Err(invalid()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn append(dir: &Path, e: &Event) -> Result<(), ServerError> {
    let mut bytes = serde_json::to_vec(e)?;
    bytes.push(b'\n');
    let mut f = options()
        .append(true)
        .create(true)
        .open(dir.join("priorities.jsonl"))?;
    let before = f.metadata()?.len();
    if let Err(error) = f.write_all(&bytes).and_then(|_| f.sync_all()) {
        f.set_len(before)?;
        f.sync_all()?;
        return Err(error.into());
    }
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_gaps_wrong_project_and_partial_rows() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path();
        let event = Event {
            seq: 1,
            kind: "story".into(),
            id: "s".into(),
            project_id: "p".into(),
            rating: None,
            clear: true,
            by: "owner".into(),
            goal_list_revision: hash("g"),
            ts: "2026-02-01T00:00:00Z".into(),
        };
        append(dir, &event).unwrap();
        assert_eq!(read(dir, "p").unwrap().0, 1);
        assert!(read(dir, "q").is_err());
        append(
            dir,
            &Event {
                seq: 2,
                goal_list_revision: "z".repeat(64),
                ..event.clone()
            },
        )
        .unwrap();
        assert!(read(dir, "p").is_err());
        fs::remove_file(dir.join("priorities.jsonl")).unwrap();
        append(dir, &event).unwrap();
        append(dir, &Event { seq: 3, ..event }).unwrap();
        assert!(read(dir, "p").is_err());
        fs::write(dir.join("priorities.jsonl"), "{").unwrap();
        assert!(read(dir, "p").is_err());
    }
}
