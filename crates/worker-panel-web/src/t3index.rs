//! Read-only view of T3 Code's thread list (`<T3 home>/userdata/statev2.sqlite`), so a `t3-<thread>`
//! settings file is listed under the title T3 itself shows. T3 owns the database: it is opened
//! read-only, any failure (missing file, a changed schema, a lock) yields no titles, and the page
//! falls back to its own label.

use rusqlite::{Connection, OpenFlags};
use std::{
    collections::HashMap,
    env,
    path::{Path, PathBuf},
    time::Duration,
};

// Titles are names in a list; anything longer is cut so one thread cannot fill the list's byte cap.
const MAX_TITLE_CHARS: usize = 200;
const MAX_THREADS: usize = 5000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct T3Thread {
    pub title: String,
    /// Archived or deleted in T3: the thread can no longer be opened there.
    pub gone: bool,
}

/// `$T3CODE_HOME` when set (as T3 itself reads it), else `~/.t3`.
pub fn default_db() -> Option<PathBuf> {
    let home = env::var_os("T3CODE_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .filter(|value| !value.is_empty())
                .map(|home| PathBuf::from(home).join(".t3"))
        })?;
    home.is_absolute()
        .then(|| home.join("userdata").join("statev2.sqlite"))
}

/// Thread ID to title and state. Empty when the database cannot be read.
pub fn threads(db: &Path) -> HashMap<String, T3Thread> {
    read(db).unwrap_or_default()
}

fn read(db: &Path) -> rusqlite::Result<HashMap<String, T3Thread>> {
    if !db.is_file() {
        return Ok(HashMap::new());
    }
    let connection = Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_millis(200))?;
    let mut statement = connection.prepare(
        "SELECT thread_id, title, archived_at IS NOT NULL OR deleted_at IS NOT NULL \
         FROM orchestration_v2_projection_threads ORDER BY updated_at DESC LIMIT ?1",
    )?;
    let rows = statement.query_map([MAX_THREADS as i64], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, Option<String>>(1)?,
            row.get::<_, bool>(2)?,
        ))
    })?;
    let mut threads = HashMap::new();
    for row in rows {
        let (id, title, gone) = row?;
        // Control characters become spaces and runs of whitespace collapse, as a list shows them.
        let title = title.unwrap_or_default().replace(char::is_control, " ");
        let title: String = title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(MAX_TITLE_CHARS)
            .collect();
        threads.insert(id, T3Thread { title, gone });
    }
    Ok(threads)
}
