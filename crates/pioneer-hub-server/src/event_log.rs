//! Per-project append-only JSONL event log (`events-0001.jsonl`, rotating segments).
//!
//! Each line is a serialized [`EventRecord`] with strictly sequential `seq`
//! numbers starting at `1`.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use pioneer_hub_contract::EventRecord;

use crate::error::ServerError;

/// Default maximum segment size (16 MiB) before rotating to the next segment.
pub const DEFAULT_MAX_SEGMENT_BYTES: u64 = 16 * 1024 * 1024;

const SEGMENT_PREFIX: &str = "events-";
const SEGMENT_SUFFIX: &str = ".jsonl";

/// Append-only rotating JSONL event log for a single Pioneer Hub project.
#[derive(Debug, Clone)]
pub struct EventLog {
    project_dir: PathBuf,
    max_segment_bytes: u64,
}

impl EventLog {
    /// Open (or prepare) an event log rooted in `project_dir` using the default rotation limit.
    pub fn open(project_dir: impl Into<PathBuf>) -> Result<Self, ServerError> {
        Self::open_with_max_segment_bytes(project_dir, DEFAULT_MAX_SEGMENT_BYTES)
    }

    /// Open (or prepare) an event log with a custom segment size rotation threshold.
    pub fn open_with_max_segment_bytes(
        project_dir: impl Into<PathBuf>,
        max_segment_bytes: u64,
    ) -> Result<Self, ServerError> {
        let project_dir = project_dir.into();
        if max_segment_bytes == 0 {
            return Err(ServerError::EventLog(
                "max_segment_bytes must be greater than zero".into(),
            ));
        }
        fs::create_dir_all(&project_dir)?;
        Ok(Self {
            project_dir,
            max_segment_bytes,
        })
    }

    /// Project directory containing `events-XXXX.jsonl` segments.
    pub fn project_dir(&self) -> &Path {
        &self.project_dir
    }

    /// List all existing event segment files in strictly ascending segment-number order.
    pub fn list_segments(&self) -> Result<Vec<PathBuf>, ServerError> {
        if !self.project_dir.exists() {
            return Ok(Vec::new());
        }
        let mut numbered: Vec<(u32, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&self.project_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            if let Some(num) = entry
                .file_name()
                .to_str()
                .and_then(parse_segment_number)
            {
                numbered.push((num, path));
            }
        }
        numbered.sort_by_key(|(num, _)| *num);
        Ok(numbered.into_iter().map(|(_, p)| p).collect())
    }

    /// Read and validate every event across all segments in order.
    ///
    /// Enforces strictly sequential `seq` starting at `1` (`1, 2, 3, ...`).
    pub fn read_all(&self) -> Result<Vec<EventRecord>, ServerError> {
        self.read_after(0)
    }

    /// Read all events with `seq > after_seq`, validating sequence continuity across the log.
    pub fn read_after(&self, after_seq: u64) -> Result<Vec<EventRecord>, ServerError> {
        let segments = self.list_segments()?;
        let mut expected_seq: u64 = 1;
        let mut out = Vec::new();

        for seg_path in segments {
            let file = File::open(&seg_path)?;
            let reader = BufReader::new(file);
            for (line_idx, line_res) in reader.lines().enumerate() {
                let line_no = line_idx + 1;
                let line = line_res?;
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let rec: EventRecord = serde_json::from_str(trimmed).map_err(|e| {
                    ServerError::EventLog(format!(
                        "invalid JSON in {} line {line_no}: {e}",
                        seg_path.display()
                    ))
                })?;

                if rec.seq != expected_seq {
                    return Err(ServerError::EventLog(format!(
                        "non-sequential seq in {} line {line_no}: expected {expected_seq}, got {}",
                        seg_path.display(),
                        rec.seq
                    )));
                }
                expected_seq += 1;

                if rec.seq > after_seq {
                    out.push(rec);
                }
            }
        }

        Ok(out)
    }

    /// Return the highest `seq` currently persisted in the log (`0` if empty).
    pub fn last_seq(&self) -> Result<u64, ServerError> {
        let segments = self.list_segments()?;
        let mut expected_seq: u64 = 1;
        let mut highest: u64 = 0;

        for seg_path in segments {
            let file = File::open(&seg_path)?;
            let reader = BufReader::new(file);
            for (line_idx, line_res) in reader.lines().enumerate() {
                let line_no = line_idx + 1;
                let line = line_res?;
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let rec: EventRecord = serde_json::from_str(trimmed).map_err(|e| {
                    ServerError::EventLog(format!(
                        "invalid JSON in {} line {line_no}: {e}",
                        seg_path.display()
                    ))
                })?;
                if rec.seq != expected_seq {
                    return Err(ServerError::EventLog(format!(
                        "non-sequential seq in {} line {line_no}: expected {expected_seq}, got {}",
                        seg_path.display(),
                        rec.seq
                    )));
                }
                highest = rec.seq;
                expected_seq += 1;
            }
        }

        Ok(highest)
    }

    /// Explicitly rotate to a brand-new empty segment file (`events-{N+1:04}.jsonl`).
    pub fn rotate_segment(&self) -> Result<PathBuf, ServerError> {
        fs::create_dir_all(&self.project_dir)?;
        let next_num = self.next_segment_number()?;
        let path = self.segment_path(next_num);
        write_new_segment_atomic(&path, &[])?;
        Ok(path)
    }

    /// Atomically append a contiguous batch of `EventRecord`s to the log.
    ///
    /// Validates that the batch begins at `last_seq() + 1` and increments by 1
    /// for every subsequent record. Rotates to a new segment automatically when
    /// appending would exceed `max_segment_bytes` on a non-empty segment.
    pub fn append(&self, records: &[EventRecord]) -> Result<u64, ServerError> {
        if records.is_empty() {
            return self.last_seq();
        }

        let current_last = self.last_seq()?;
        let mut expected = current_last + 1;
        let mut buf = Vec::new();
        for rec in records {
            if rec.seq != expected {
                return Err(ServerError::EventLog(format!(
                    "cannot append seq {}: expected next seq {expected}",
                    rec.seq
                )));
            }
            serde_json::to_writer(&mut buf, rec)?;
            buf.push(b'\n');
            expected += 1;
        }

        fs::create_dir_all(&self.project_dir)?;
        let segments = self.list_segments()?;

        let (target_path, is_new_segment) = match segments.last() {
            None => (self.segment_path(1), true),
            Some(active) => {
                let current_len = fs::metadata(active)?.len();
                if current_len > 0 && current_len + (buf.len() as u64) > self.max_segment_bytes {
                    let next_num = self.next_segment_number()?;
                    (self.segment_path(next_num), true)
                } else {
                    (active.clone(), false)
                }
            }
        };

        if is_new_segment {
            write_new_segment_atomic(&target_path, &buf)?;
        } else {
            let mut file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&target_path)?;
            file.write_all(&buf)?;
            file.sync_data()?;
        }

        Ok(expected - 1)
    }

    fn next_segment_number(&self) -> Result<u32, ServerError> {
        let segments = self.list_segments()?;
        let highest = segments
            .last()
            .and_then(|p| p.file_name().and_then(|n| n.to_str()))
            .and_then(parse_segment_number)
            .unwrap_or(0);
        highest
            .checked_add(1)
            .ok_or_else(|| ServerError::EventLog("segment number overflow".into()))
    }

    fn segment_path(&self, num: u32) -> PathBuf {
        self.project_dir
            .join(format!("{SEGMENT_PREFIX}{num:04}{SEGMENT_SUFFIX}"))
    }
}

fn parse_segment_number(file_name: &str) -> Option<u32> {
    let rest = file_name.strip_prefix(SEGMENT_PREFIX)?;
    let num_str = rest.strip_suffix(SEGMENT_SUFFIX)?;
    if num_str.is_empty() || !num_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num: u32 = num_str.parse().ok()?;
    (num >= 1).then_some(num)
}

fn write_new_segment_atomic(target: &Path, bytes: &[u8]) -> Result<(), ServerError> {
    let parent = target.parent().ok_or_else(|| {
        ServerError::EventLog(format!("segment path has no parent: {}", target.display()))
    })?;
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ServerError::EventLog("invalid segment filename".into()))?;
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));

    {
        let mut tmp = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp_path)?;
        tmp.write_all(bytes)?;
        tmp.sync_data()?;
    }

    fs::rename(&tmp_path, target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use pioneer_hub_contract::{EntityKind, Relation};
    use serde_json::json;

    #[test]
    fn append_read_and_rotate_segments() {
        let dir = tempfile::tempdir().unwrap();
        let log = EventLog::open_with_max_segment_bytes(dir.path(), 200).unwrap();

        assert_eq!(log.last_seq().unwrap(), 0);
        assert!(log.read_all().unwrap().is_empty());

        let r1 = EventRecord::node(
            1,
            "2026-02-01T10:00:00Z",
            "test",
            "pioneer",
            EntityKind::Project,
            json!({"id": "pioneer", "slug": "pioneer", "name": "Pioneer"}),
        );
        let r2 = EventRecord::edge(
            2,
            "2026-02-01T10:00:01Z",
            "test",
            "story-1",
            Relation::InRelease,
            "0.1.0",
            None,
        );
        log.append(std::slice::from_ref(&r1)).unwrap();
        log.append(std::slice::from_ref(&r2)).unwrap();

        let segments = log.list_segments().unwrap();
        assert!(segments.len() >= 2, "expected rotation into >=2 segments, got {segments:?}");
        assert_eq!(log.last_seq().unwrap(), 2);
        assert_eq!(log.read_all().unwrap(), vec![r1, r2.clone()]);
        assert_eq!(log.read_after(1).unwrap(), vec![r2]);
    }

    #[test]
    fn rejects_non_sequential_seq() {
        let dir = tempfile::tempdir().unwrap();
        let log = EventLog::open(dir.path()).unwrap();
        let bad = EventRecord::node(
            2,
            "2026-02-01T10:00:00Z",
            "test",
            "pioneer",
            EntityKind::Project,
            json!({"id": "pioneer"}),
        );
        assert!(log.append(&[bad]).is_err());
    }
}
