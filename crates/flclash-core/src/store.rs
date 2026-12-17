//! SQLite persistence for settings and profiles.
//!
//! Owner: core-data (B).
//!
//! The store is deliberately minimal: a single SQLite database (WAL mode)
//! holding a JSON blob per row.  The schema mirrors what `docs/CONTRACTS.md`
//! §4.2 prescribes:
//!
//! ```sql
//! CREATE TABLE kv(key TEXT PRIMARY KEY, value TEXT);
//! CREATE TABLE profiles(id INTEGER PRIMARY KEY, data TEXT NOT NULL);
//! ```
//!
//! * `kv['settings']` holds the serialized [`AppSettings`].
//! * `profiles.data` holds the serialized [`Profile`].
//!
//! All access goes through a `Mutex<Connection>` so the type is `Send + Sync`
//! and can be shared between the GUI, the engine and async tasks.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};

use crate::error::{CoreError, Result};
use crate::model::{AppSettings, Profile};

/// Key used for the application settings blob inside `kv`.
const SETTINGS_KEY: &str = "settings";

/// How long a writer waits for a competing writer before failing.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    /// Open (or create) the database at `path`, enable WAL + a busy timeout and
    /// run the idempotent schema migration.
    pub fn open(path: &Path) -> Result<Store> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        // Busy timeout first: switching to WAL may itself need to wait for a
        // competing process.
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // `PRAGMA journal_mode` returns a row; query_row is the reliable way to
        // execute it through rusqlite.
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        conn.execute_batch(
            "PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             CREATE TABLE IF NOT EXISTS kv (
                 key   TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS profiles (
                 id   INTEGER PRIMARY KEY,
                 data TEXT NOT NULL
             );",
        )?;
        Ok(Store {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| CoreError::Other("store lock poisoned".into()))
    }

    /// Load the persisted settings, or defaults when nothing has been saved
    /// yet (or the stored blob is unreadable — a warning is logged then).
    pub fn load_settings(&self) -> Result<AppSettings> {
        let conn = self.lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT value FROM kv WHERE key = ?1",
                params![SETTINGS_KEY],
                |row| row.get(0),
            )
            .optional()?;
        let Some(raw) = raw else {
            return Ok(AppSettings::default());
        };
        match serde_json::from_str::<AppSettings>(&raw) {
            Ok(settings) => Ok(settings),
            Err(err) => {
                eprintln!("[store] warning: ignoring unreadable settings blob: {err}");
                Ok(AppSettings::default())
            }
        }
    }

    /// Persist the settings blob, replacing any previous value.
    pub fn save_settings(&self, settings: &AppSettings) -> Result<()> {
        let raw = serde_json::to_string(settings)?;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![SETTINGS_KEY, raw],
        )?;
        Ok(())
    }

    /// `true` when neither a settings row nor any profile exists yet.  Used to
    /// decide whether the one-time FlClash import should run.
    pub fn is_first_run(&self) -> Result<bool> {
        let conn = self.lock()?;
        let has_settings: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM kv WHERE key = ?1)",
            params![SETTINGS_KEY],
            |row| row.get(0),
        )?;
        let has_profiles: bool =
            conn.query_row("SELECT EXISTS(SELECT 1 FROM profiles)", [], |row| {
                row.get(0)
            })?;
        Ok(!has_settings && !has_profiles)
    }

    /// All profiles ordered by `order` then `id` (ascending).
    ///
    /// Rows whose JSON blob cannot be parsed are skipped with a warning so a
    /// single corrupted row never prevents the application from starting.
    pub fn list_profiles(&self) -> Result<Vec<Profile>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare("SELECT id, data FROM profiles")?;
        let rows = stmt.query_map([], |row| {
            let id: i64 = row.get(0)?;
            let data: String = row.get(1)?;
            Ok((id, data))
        })?;
        let mut profiles = Vec::new();
        for row in rows {
            let (id, data) = row?;
            match serde_json::from_str::<Profile>(&data) {
                Ok(profile) => profiles.push(profile),
                Err(err) => {
                    eprintln!("[store] warning: skipping unreadable profile row {id}: {err}");
                }
            }
        }
        profiles.sort_by(|a, b| a.order.cmp(&b.order).then_with(|| a.id.cmp(&b.id)));
        Ok(profiles)
    }

    /// Fetch a single profile by id.
    pub fn get_profile(&self, id: i64) -> Result<Option<Profile>> {
        let conn = self.lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT data FROM profiles WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        Ok(Some(serde_json::from_str::<Profile>(&raw)?))
    }

    /// Insert or replace a profile.
    pub fn upsert_profile(&self, profile: &Profile) -> Result<()> {
        let raw = serde_json::to_string(profile)?;
        let conn = self.lock()?;
        conn.execute(
            "INSERT INTO profiles (id, data) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET data = excluded.data",
            params![profile.id, raw],
        )?;
        Ok(())
    }

    /// Read-modify-write a profile in place.  Returns the updated profile, or
    /// `None` when no profile with that id exists.
    pub fn update_profile(&self, id: i64, f: impl FnOnce(&mut Profile)) -> Result<Option<Profile>> {
        let conn = self.lock()?;
        let raw: Option<String> = conn
            .query_row(
                "SELECT data FROM profiles WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(raw) = raw else {
            return Ok(None);
        };
        let mut profile: Profile = serde_json::from_str(&raw)?;
        f(&mut profile);
        // Keep the row key consistent with the (possibly mutated) model.
        profile.id = id;
        let updated = serde_json::to_string(&profile)?;
        conn.execute(
            "UPDATE profiles SET data = ?1 WHERE id = ?2",
            params![updated, id],
        )?;
        Ok(Some(profile))
    }

    /// Delete a profile row.  Deleting a missing id is a no-op.
    pub fn delete_profile(&self, id: i64) -> Result<()> {
        let conn = self.lock()?;
        conn.execute("DELETE FROM profiles WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Allocate a fresh profile id: the smallest value strictly greater than
    /// every existing id.  Handles large snowflake-like ids safely (they fit in
    /// `i64`); if the maximum id is `i64::MAX` the smallest unused positive id
    /// is returned instead so the call never overflows.
    pub fn next_profile_id(&self) -> Result<i64> {
        let conn = self.lock()?;
        let max: i64 = conn.query_row("SELECT COALESCE(MAX(id), 0) FROM profiles", [], |row| {
            row.get(0)
        })?;
        let base = max.max(0);
        if base < i64::MAX {
            return Ok(base + 1);
        }
        // Degenerate case: i64::MAX is already taken.  Scan for a free slot.
        let mut stmt = conn.prepare("SELECT id FROM profiles ORDER BY id ASC")?;
        let ids: Vec<i64> = stmt
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut candidate: i64 = 1;
        for id in ids {
            if id == candidate {
                candidate = candidate.saturating_add(1);
            } else if id > candidate {
                break;
            }
        }
        Ok(candidate)
    }
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ProfileType;

    fn temp_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = Store::open(&dir.path().join("nested").join("store.sqlite")).expect("open");
        (dir, store)
    }

    #[test]
    fn first_run_and_settings_defaults() {
        let (_dir, store) = temp_store();
        assert!(store.is_first_run().unwrap());
        assert_eq!(store.load_settings().unwrap(), AppSettings::default());

        let mut settings = AppSettings::default();
        settings.mixed_port = 7897;
        settings.locale = crate::model::Lang::En;
        settings.tun_enable = true;
        settings.current_profile_id = Some(42);
        store.save_settings(&settings).unwrap();

        assert!(!store.is_first_run().unwrap());
        assert_eq!(store.load_settings().unwrap(), settings);

        // Saving again replaces the previous blob.
        settings.mixed_port = 7999;
        store.save_settings(&settings).unwrap();
        assert_eq!(store.load_settings().unwrap().mixed_port, 7999);
    }

    #[test]
    fn invalid_settings_blob_falls_back_to_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite");
        let store = Store::open(&path).unwrap();
        // Write a bogus blob through a second connection (WAL allows it).
        let raw = Connection::open(&path).unwrap();
        raw.execute(
            "INSERT INTO kv (key, value) VALUES ('settings', 'not json at all')",
            [],
        )
        .unwrap();
        drop(raw);

        assert_eq!(store.load_settings().unwrap(), AppSettings::default());
        // The row exists, so this is no longer a first run.
        assert!(!store.is_first_run().unwrap());
    }

    #[test]
    fn profile_crud_and_ordering() {
        let (_dir, store) = temp_store();
        assert!(store.list_profiles().unwrap().is_empty());
        assert!(store.get_profile(1).unwrap().is_none());

        let mut a = Profile::new_url("A", "https://a.example/sub");
        a.id = 10;
        a.order = 2;
        let mut b = Profile::new_url("B", "https://b.example/sub");
        b.id = 20;
        b.order = 1;
        let mut c = Profile::new_custom("C", "proxies: []");
        c.id = 30;
        c.order = 1; // same order as B: tie broken by id
        store.upsert_profile(&a).unwrap();
        store.upsert_profile(&b).unwrap();
        store.upsert_profile(&c).unwrap();

        let listed = store.list_profiles().unwrap();
        let ids: Vec<i64> = listed.iter().map(|p| p.id).collect();
        assert_eq!(ids, vec![20, 30, 10]);
        assert_eq!(listed[0].label, "B");
        assert_eq!(listed[2].kind, ProfileType::Url);

        // get
        let got = store.get_profile(20).unwrap().unwrap();
        assert_eq!(got, b);

        // upsert replaces
        let mut b2 = b.clone();
        b2.label = "B2".into();
        b2.selected_map.insert("PROXY".into(), "HK".into());
        store.upsert_profile(&b2).unwrap();
        assert_eq!(store.get_profile(20).unwrap().unwrap().label, "B2");
        assert_eq!(store.list_profiles().unwrap().len(), 3);

        // update closure
        let updated = store
            .update_profile(20, |p| {
                p.selected_map.insert("Auto".into(), "SG".into());
                p.last_update = 1234;
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            updated.selected_map.get("Auto").map(String::as_str),
            Some("SG")
        );
        assert_eq!(updated.last_update, 1234);
        let stored = store.get_profile(20).unwrap().unwrap();
        assert_eq!(stored, updated);
        assert_eq!(
            stored.selected_map.get("PROXY").map(String::as_str),
            Some("HK")
        );

        // update missing id
        assert!(store
            .update_profile(999, |p| p.label = "x".into())
            .unwrap()
            .is_none());

        // delete
        store.delete_profile(20).unwrap();
        assert!(store.get_profile(20).unwrap().is_none());
        store.delete_profile(20).unwrap(); // idempotent
        let ids: Vec<i64> = store
            .list_profiles()
            .unwrap()
            .iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, vec![30, 10]);

        // is_first_run becomes false once a profile exists
        let dir = tempfile::tempdir().unwrap();
        let fresh = Store::open(&dir.path().join("fresh.sqlite")).unwrap();
        assert!(fresh.is_first_run().unwrap());
        fresh.upsert_profile(&a).unwrap();
        assert!(!fresh.is_first_run().unwrap());
    }

    #[test]
    fn next_profile_id_is_unique_and_handles_large_ids() {
        let (_dir, store) = temp_store();
        assert_eq!(store.next_profile_id().unwrap(), 1);

        let mut p = Profile::new_url("big", "https://example.com/sub");
        p.id = 391_641_275_637_436_416; // a real FlClash snowflake id
        store.upsert_profile(&p).unwrap();
        let next = store.next_profile_id().unwrap();
        assert_eq!(next, 391_641_275_637_436_417);
        assert!(next > p.id);
        assert!(store.get_profile(next).unwrap().is_none());

        // After inserting the next id, allocation moves on again.
        p.id = next;
        store.upsert_profile(&p).unwrap();
        assert_eq!(store.next_profile_id().unwrap(), next + 1);

        // i64::MAX must not overflow.
        let mut maxed = Profile::new_url("max", "https://example.com/max");
        maxed.id = i64::MAX;
        store.upsert_profile(&maxed).unwrap();
        let fallback = store.next_profile_id().unwrap();
        assert!(fallback > 0 && fallback < i64::MAX);
        assert!(store.get_profile(fallback).unwrap().is_none());
    }

    #[test]
    fn data_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("persist.sqlite");
        let mut settings = AppSettings::default();
        settings.delay_test_url = "https://example.com/204".into();
        let mut profile = Profile::new_url("Persisted", "https://example.com/sub");
        profile.id = 7;
        profile.last_update = 1_700_000_000;
        {
            let store = Store::open(&path).unwrap();
            store.save_settings(&settings).unwrap();
            store.upsert_profile(&profile).unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.load_settings().unwrap(), settings);
        assert_eq!(store.get_profile(7).unwrap().unwrap(), profile);
        assert!(!store.is_first_run().unwrap());
        // WAL mode is enabled.
        let raw = Connection::open(&path).unwrap();
        let mode: String = raw
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(mode.to_ascii_lowercase(), "wal");
    }

    #[test]
    fn corrupted_profile_rows_are_skipped_in_listing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("corrupt.sqlite");
        let store = Store::open(&path).unwrap();
        let mut good = Profile::new_custom("Good", "{}");
        good.id = 2;
        store.upsert_profile(&good).unwrap();
        {
            let raw = Connection::open(&path).unwrap();
            raw.execute(
                "INSERT INTO profiles (id, data) VALUES (1, '{not json')",
                [],
            )
            .unwrap();
        }
        let listed = store.list_profiles().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, 2);
        // Explicit fetch surfaces the corruption instead of silently hiding it.
        assert!(store.get_profile(1).is_err());
    }
}
