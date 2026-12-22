//! Persistent prepared-timeline cache (SQLite, WAL, single serialized writer).
//!
//! Every row is untrusted on read: malformed or invalid timelines are deleted
//! and treated as misses. A corrupt database file is moved aside and recreated
//! so cache problems never prevent launch.

use rusqlite::{Connection, OptionalExtension, params};
use spotvisual_core::hash::fingerprint;
use spotvisual_core::planner::PLANNER_VERSION;
use spotvisual_core::timeline::{SCHEMA_VERSION, Timeline};
use spotvisual_core::{Track, TrackKey};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Bump and append a migration when the table layout changes.
const MIGRATIONS: &[&str] = &[
    // v1
    "CREATE TABLE timelines (
        cache_key    TEXT PRIMARY KEY,
        track_key    TEXT NOT NULL,
        payload      BLOB NOT NULL,
        size_bytes   INTEGER NOT NULL,
        created_at   INTEGER NOT NULL,
        last_used_at INTEGER NOT NULL,
        expires_at   INTEGER
     );
     CREATE INDEX timelines_last_used ON timelines(last_used_at);
     CREATE INDEX timelines_track ON timelines(track_key);",
];
/// Avoid a write on every hit: last-used is refreshed at most this often.
const TOUCH_INTERVAL_SECS: i64 = 60;

#[derive(Debug, Error)]
pub enum CacheError {
    #[error("cache database error: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("cache io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    pub entries: u64,
    pub bytes: u64,
    pub expired: u64,
}

/// Cache identity: track identity AND the metadata the planner consumes
/// (duration, title, artists) + lyrics source revision + schema/planner/config.
/// Duration matters: the same track key with a different duration must not
/// reuse a timeline clamped to the old length.
pub fn cache_key(track: &Track, revision: &str, config_hash: &str) -> String {
    fingerprint(&[
        track.key.to_string().as_bytes(),
        track
            .duration_ms
            .map_or(String::from("?"), |d| d.to_string())
            .as_bytes(),
        track.title.as_bytes(),
        track.artist_line().as_bytes(),
        revision.as_bytes(),
        SCHEMA_VERSION.to_string().as_bytes(),
        PLANNER_VERSION.as_bytes(),
        config_hash.as_bytes(),
    ])
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub struct TimelineCache {
    conn: Mutex<Connection>,
    max_bytes: u64,
    path: Option<PathBuf>,
}

fn migrate(conn: &Connection) -> Result<(), rusqlite::Error> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version as usize > MIGRATIONS.len() {
        return Err(rusqlite::Error::InvalidQuery); // newer app wrote this: treat as unusable
    }
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", (i + 1) as i64)?;
        tx.commit()?;
    }
    // Cheap integrity probe; a corrupt file fails here.
    conn.query_row("SELECT count(*) FROM timelines", [], |r| r.get::<_, i64>(0))?;
    Ok(())
}

fn open_conn(path: &Path) -> Result<Connection, rusqlite::Error> {
    let conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_secs(2))?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    migrate(&conn)?;
    Ok(conn)
}

impl TimelineCache {
    pub fn open(path: &Path, max_bytes: u64) -> Result<Self, CacheError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let conn = match open_conn(path) {
            Ok(c) => c,
            Err(e) => {
                let aside = path.with_extension(format!("corrupt-{}", now_secs()));
                tracing::warn!(
                    "cache unusable ({e}); moving it to {} and starting fresh",
                    aside.display()
                );
                std::fs::rename(path, &aside)?;
                for ext in ["-wal", "-shm"] {
                    let _ = std::fs::remove_file(PathBuf::from(format!("{}{ext}", path.display())));
                }
                open_conn(path)?
            }
        };
        Ok(Self {
            conn: Mutex::new(conn),
            max_bytes,
            path: Some(path.to_path_buf()),
        })
    }

    pub fn in_memory(max_bytes: u64) -> Result<Self, CacheError> {
        let conn = Connection::open_in_memory()?;
        migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            max_bytes,
            path: None,
        })
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Connection> {
        // A panic while holding the lock leaves SQLite consistent (transactions).
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Valid, unexpired timeline for `key`, or `None`. Invalid rows are removed.
    pub fn get(&self, key: &str) -> Result<Option<Timeline>, CacheError> {
        let conn = self.lock();
        let now = now_secs();
        let row: Option<(Vec<u8>, i64, Option<i64>)> = conn
            .query_row(
                "SELECT payload, last_used_at, expires_at FROM timelines WHERE cache_key = ?1",
                [key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((payload, last_used, expires)) = row else {
            return Ok(None);
        };
        if expires.is_some_and(|e| e <= now) {
            conn.execute("DELETE FROM timelines WHERE cache_key = ?1", [key])?;
            return Ok(None);
        }
        let parsed = serde_json::from_slice::<Timeline>(&payload)
            .ok()
            .filter(|t| t.validate().is_ok());
        let Some(timeline) = parsed else {
            tracing::warn!("dropping malformed cache row");
            conn.execute("DELETE FROM timelines WHERE cache_key = ?1", [key])?;
            return Ok(None);
        };
        if now - last_used >= TOUCH_INTERVAL_SECS {
            conn.execute(
                "UPDATE timelines SET last_used_at = ?2 WHERE cache_key = ?1",
                params![key, now],
            )?;
        }
        Ok(Some(timeline))
    }

    /// Store atomically. `ttl` = None keeps until evicted (LRU).
    pub fn put(
        &self,
        key: &str,
        timeline: &Timeline,
        ttl: Option<Duration>,
    ) -> Result<(), CacheError> {
        let payload = serde_json::to_vec(timeline).expect("timeline serializes");
        let now = now_secs();
        let conn = self.lock();
        conn.execute(
            "INSERT OR REPLACE INTO timelines (cache_key, track_key, payload, size_bytes, created_at, last_used_at, expires_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6)",
            params![key, timeline.track_key.to_string(), payload, payload.len() as i64, now, ttl.map(|t| now + t.as_secs() as i64)],
        )?;
        Ok(())
    }

    pub fn stats(&self) -> Result<CacheStats, CacheError> {
        let conn = self.lock();
        let now = now_secs();
        Ok(conn.query_row(
            "SELECT count(*), coalesce(sum(size_bytes),0), coalesce(sum(expires_at IS NOT NULL AND expires_at <= ?1),0) FROM timelines",
            [now],
            |r| Ok(CacheStats { entries: r.get::<_, i64>(0)? as u64, bytes: r.get::<_, i64>(1)? as u64, expired: r.get::<_, i64>(2)? as u64 }),
        )?)
    }

    /// Remove expired rows, then least-recently-used rows until under the cap.
    /// Rows for `protected` track keys (current/next) are never evicted.
    pub fn prune(&self, protected: &[TrackKey]) -> Result<u64, CacheError> {
        let protected: Vec<String> = protected.iter().map(ToString::to_string).collect();
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        let mut removed = tx.execute(
            "DELETE FROM timelines WHERE expires_at IS NOT NULL AND expires_at <= ?1",
            [now_secs()],
        )? as u64;
        let mut total: i64 = tx.query_row(
            "SELECT coalesce(sum(size_bytes),0) FROM timelines",
            [],
            |r| r.get(0),
        )?;
        if total as u64 > self.max_bytes {
            let victims: Vec<(String, String, i64)> = {
                let mut stmt = tx.prepare("SELECT cache_key, track_key, size_bytes FROM timelines ORDER BY last_used_at ASC, created_at ASC")?;
                stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                    .collect::<Result<_, _>>()?
            };
            for (key, track, size) in victims {
                if total as u64 <= self.max_bytes {
                    break;
                }
                if protected.contains(&track) {
                    continue;
                }
                tx.execute("DELETE FROM timelines WHERE cache_key = ?1", [key])?;
                total -= size;
                removed += 1;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn clear(&self) -> Result<u64, CacheError> {
        Ok(self.lock().execute("DELETE FROM timelines", [])? as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use spotvisual_core::lyrics::parse_lrc;
    use spotvisual_core::planner::{PlannerConfig, ProceduralPlanner, TimelinePlanner};

    fn timeline(id: &str) -> Timeline {
        let (l, _) = parse_lrc(
            "[00:01.00]hello cache\n[00:03.00]second line here\n",
            Some(10_000),
        )
        .unwrap();
        let t = Track {
            key: TrackKey::new("demo", id),
            title: id.into(),
            artists: vec![],
            album: None,
            duration_ms: Some(10_000),
            art: None,
            link: None,
        };
        ProceduralPlanner
            .plan(&t, Some(&l), &PlannerConfig::default())
            .unwrap()
    }

    #[test]
    fn key_changes_with_inputs() {
        let t = |id: &str, dur: u64| Track {
            key: TrackKey::new("demo", id),
            title: "T".into(),
            artists: vec![],
            album: None,
            duration_ms: Some(dur),
            art: None,
            link: None,
        };
        let k = t("a", 36_000);
        let base = cache_key(&k, "r1", "c1");
        assert_ne!(base, cache_key(&k, "r2", "c1"));
        assert_ne!(base, cache_key(&k, "r1", "c2"));
        assert_ne!(base, cache_key(&t("b", 36_000), "r1", "c1"));
        // Regression: same track at a different duration (demo --track-seconds)
        // previously reused a timeline clamped to the old length.
        assert_ne!(base, cache_key(&t("a", 6_000), "r1", "c1"));
        assert_eq!(base, cache_key(&k, "r1", "c1"));
    }

    #[test]
    fn persists_across_restart_and_migrates() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.sqlite");
        let tl = timeline("a");
        {
            let c = TimelineCache::open(&path, 1 << 20).unwrap();
            c.put("k1", &tl, None).unwrap();
        }
        let c = TimelineCache::open(&path, 1 << 20).unwrap();
        assert_eq!(c.get("k1").unwrap(), Some(tl));
        assert_eq!(c.get("missing").unwrap(), None);
        let v: i64 = c
            .lock()
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(v as usize, MIGRATIONS.len());
    }

    #[test]
    fn corrupt_rows_and_files_recover() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cache.sqlite");
        let c = TimelineCache::open(&path, 1 << 20).unwrap();
        c.lock()
            .execute(
                "INSERT INTO timelines VALUES ('bad','demo:x',x'7b6e6f',3,0,0,NULL)",
                [],
            )
            .unwrap();
        let mut tl = timeline("a");
        tl.scenes[0].intensity = 7.0; // passes JSON, fails validation
        c.put("invalid", &tl, None).unwrap();
        assert_eq!(c.get("bad").unwrap(), None);
        assert_eq!(c.get("invalid").unwrap(), None);
        assert_eq!(c.stats().unwrap().entries, 0, "malformed rows deleted");
        drop(c);
        std::fs::write(
            &path,
            b"this is not a sqlite database at all, definitely corrupt..............",
        )
        .unwrap();
        let c = TimelineCache::open(&path, 1 << 20).unwrap();
        c.put("k", &timeline("a"), None).unwrap();
        assert!(c.get("k").unwrap().is_some());
        assert!(std::fs::read_dir(dir.path()).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .contains("corrupt-")
        }));
    }

    #[test]
    fn ttl_and_lru_eviction_preserve_protected() {
        let c = TimelineCache::in_memory(0).unwrap();
        let (a, b, d) = (timeline("a"), timeline("b"), timeline("d"));
        c.put("a", &a, None).unwrap();
        c.put("b", &b, None).unwrap();
        c.put("d", &d, Some(Duration::ZERO)).unwrap();
        assert_eq!(c.get("d").unwrap(), None, "expired");
        c.lock()
            .execute(
                "UPDATE timelines SET last_used_at = 1 WHERE cache_key = 'a'",
                [],
            )
            .unwrap();
        let removed = c.prune(std::slice::from_ref(&b.track_key)).unwrap();
        assert_eq!(removed, 1);
        assert!(c.get("a").unwrap().is_none());
        assert!(c.get("b").unwrap().is_some(), "protected survives over-cap");
        assert_eq!(c.clear().unwrap(), 1);
        assert_eq!(c.stats().unwrap(), CacheStats::default());
    }
}
