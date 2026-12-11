use crate::models::*;
use rusqlite::{Connection, OptionalExtension, Result as SqliteResult};
use std::collections::HashSet;
use std::path::Path;

pub struct Database;

struct Migration {
  version: i64,
  apply: fn(&Connection) -> SqliteResult<()>,
}

/// Append new migrations here; never edit or reorder one that has shipped.
const MIGRATIONS: &[Migration] = &[
  Migration {
    version: 1,
    apply: Database::migration_001_baseline,
  },
  Migration {
    version: 2,
    apply: Database::migration_002_audit_hash_chain,
  },
];

pub const LATEST_SCHEMA_VERSION: i64 = MIGRATIONS[MIGRATIONS.len() - 1].version;

impl Database {
  #[cfg(test)]
  pub fn in_memory() -> SqliteResult<Connection> {
    let mut conn = Connection::open_in_memory()?;
    Self::configure_connection(&conn)?;
    Self::run_migrations(&mut conn)?;
    Ok(conn)
  }

  pub fn new(path: &Path) -> Result<Self, String> {
    let mut conn = Connection::open(path).map_err(|e| e.to_string())?;
    Self::configure_connection(&conn).map_err(|e| e.to_string())?;

    let current = Self::schema_version(&conn).map_err(|e| e.to_string())?;
    if current > LATEST_SCHEMA_VERSION {
      return Err(format!(
        "This database was written by a newer version of Cell Culture Tracker \
         (schema v{current}, this build supports up to v{LATEST_SCHEMA_VERSION}). \
         Update the app instead of opening it with this version."
      ));
    }
    if current < LATEST_SCHEMA_VERSION && Self::has_user_tables(&conn).map_err(|e| e.to_string())? {
      Self::snapshot_before_migration(&conn, path, current)?;
    }

    Self::run_migrations(&mut conn).map_err(|e| e.to_string())?;
    Ok(Database)
  }

  /// Schema version recorded in the SQLite header (`PRAGMA user_version`).
  /// Databases created before versioned migrations report 0.
  pub fn schema_version(conn: &Connection) -> SqliteResult<i64> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
  }

  fn has_user_tables(conn: &Connection) -> SqliteResult<bool> {
    let count: i64 = conn.query_row(
      "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
      [],
      |row| row.get(0),
    )?;
    Ok(count > 0)
  }

  /// Copies the database next to itself before a schema upgrade, so a failed
  /// or unwanted upgrade can be undone by hand.
  fn snapshot_before_migration(conn: &Connection, path: &Path, from_version: i64) -> Result<(), String> {
    Self::snapshot(conn, path, &format!("pre-v{LATEST_SCHEMA_VERSION}-from-v{from_version}"))
      .map(|_| ())
      .map_err(|e| format!("Could not back up the database before upgrading it: {e}"))
  }

  /// Copies the database next to itself as `<file>.<label>-<timestamp>.bak`
  /// and returns the copy's path. `VACUUM INTO` cannot run inside a
  /// transaction, so call this before beginning one.
  pub fn snapshot(conn: &Connection, path: &Path, label: &str) -> Result<std::path::PathBuf, String> {
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ");
    let file_name = path
      .file_name()
      .and_then(|n| n.to_str())
      .unwrap_or("cell_culture.db");
    let snapshot = path.with_file_name(format!("{file_name}.{label}-{stamp}.bak"));
    conn
      .execute("VACUUM INTO ?1", [snapshot.to_string_lossy().to_string()])
      .map_err(|e| e.to_string())?;
    Ok(snapshot)
  }

  /// Applies every migration newer than the database's `user_version`, each in
  /// its own transaction, and records the new version after each one.
  pub fn run_migrations(conn: &mut Connection) -> SqliteResult<()> {
    let current = Self::schema_version(conn)?;
    for migration in MIGRATIONS.iter().filter(|m| m.version > current) {
      let tx = conn.transaction()?;
      (migration.apply)(&tx)?;
      tx.pragma_update(None, "user_version", migration.version)?;
      tx.commit()?;
    }
    Ok(())
  }

  fn configure_connection(conn: &Connection) -> SqliteResult<()> {
    conn.execute_batch(
      r#"
      PRAGMA foreign_keys = ON;
      PRAGMA busy_timeout = 5000;
      "#,
    )?;
    Ok(())
  }

  /// Migration 1: the schema as it stood before versioned migrations.
  /// Written with IF NOT EXISTS and column checks so it also upgrades
  /// unversioned databases created by older builds.
  fn migration_001_baseline(conn: &Connection) -> SqliteResult<()> {
    conn.execute_batch(
      r#"
      CREATE TABLE IF NOT EXISTS incubators (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        temperature REAL NOT NULL,
        description TEXT,
        created_at TEXT NOT NULL
      );

      CREATE TABLE IF NOT EXISTS cell_lines (
        id TEXT PRIMARY KEY,
        name TEXT NOT NULL,
        doubling_time REAL NOT NULL,
        max_density REAL NOT NULL,
        yellow_alert_threshold REAL NOT NULL,
        red_alert_threshold REAL NOT NULL,
        created_at TEXT NOT NULL,
        UNIQUE(name)
      );

      CREATE TABLE IF NOT EXISTS flasks (
        id TEXT PRIMARY KEY,
        incubator_id TEXT NOT NULL,
        cell_line_id TEXT NOT NULL,
        flask_name TEXT,
        flask_type TEXT NOT NULL DEFAULT 'T75',
        medium TEXT,
        passage_number INTEGER NOT NULL,
        volume REAL NOT NULL,
        initial_cell_density REAL NOT NULL DEFAULT 0.0,
        initial_cell_count REAL NOT NULL DEFAULT 0.0,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        FOREIGN KEY (incubator_id) REFERENCES incubators(id) ON DELETE CASCADE,
        FOREIGN KEY (cell_line_id) REFERENCES cell_lines(id)
      );

      CREATE TABLE IF NOT EXISTS flask_measurements (
        id TEXT PRIMARY KEY,
        flask_id TEXT NOT NULL,
        timestamp TEXT NOT NULL,
        measured_cell_density REAL NOT NULL,
        volume REAL NOT NULL,
        operator_initials TEXT,
        notes TEXT,
        FOREIGN KEY (flask_id) REFERENCES flasks(id) ON DELETE CASCADE
      );

      CREATE TABLE IF NOT EXISTS flask_passage_history (
        id TEXT PRIMARY KEY,
        flask_id TEXT NOT NULL,
        passage_number INTEGER NOT NULL,
        timestamp TEXT NOT NULL,
        dilution_factor REAL NOT NULL,
        cell_density_at_passage REAL NOT NULL,
        volume REAL NOT NULL,
        operator_initials TEXT,
        FOREIGN KEY (flask_id) REFERENCES flasks(id) ON DELETE CASCADE
      );

      CREATE TABLE IF NOT EXISTS plates (
        id TEXT PRIMARY KEY,
        incubator_id TEXT NOT NULL,
        name TEXT NOT NULL,
        format INTEGER NOT NULL,
        is_mixed INTEGER NOT NULL DEFAULT 0,
        primary_cell_line_id TEXT,
        created_at TEXT NOT NULL,
        updated_at TEXT NOT NULL,
        FOREIGN KEY (incubator_id) REFERENCES incubators(id) ON DELETE CASCADE,
        FOREIGN KEY (primary_cell_line_id) REFERENCES cell_lines(id) ON DELETE SET NULL
      );

      CREATE TABLE IF NOT EXISTS plate_wells (
        id TEXT PRIMARY KEY,
        plate_id TEXT NOT NULL,
        well_key TEXT NOT NULL,
        cell_line_id TEXT,
        seeding_density REAL,
        notes TEXT,
        updated_at TEXT NOT NULL,
        FOREIGN KEY (plate_id) REFERENCES plates(id) ON DELETE CASCADE,
        FOREIGN KEY (cell_line_id) REFERENCES cell_lines(id) ON DELETE SET NULL,
        UNIQUE(plate_id, well_key)
      );

      CREATE TABLE IF NOT EXISTS audit_events (
        id TEXT PRIMARY KEY,
        timestamp TEXT NOT NULL,
        action TEXT NOT NULL,
        entity_type TEXT NOT NULL,
        entity_id TEXT NOT NULL,
        operator_initials TEXT,
        details TEXT
      );

      CREATE INDEX IF NOT EXISTS idx_flasks_incubator ON flasks(incubator_id);
      CREATE INDEX IF NOT EXISTS idx_flasks_cell_line ON flasks(cell_line_id);
      CREATE INDEX IF NOT EXISTS idx_measurements_flask ON flask_measurements(flask_id);
      CREATE INDEX IF NOT EXISTS idx_passage_history_flask ON flask_passage_history(flask_id);
      CREATE INDEX IF NOT EXISTS idx_plates_incubator ON plates(incubator_id);
      CREATE INDEX IF NOT EXISTS idx_plate_wells_plate ON plate_wells(plate_id);
      CREATE INDEX IF NOT EXISTS idx_audit_events_timestamp ON audit_events(timestamp);
      "#,
    )?;

    // Migration safety for older local databases.
    Self::ensure_column(
      conn,
      "flasks",
      "flask_name",
      "TEXT",
    )?;
    Self::ensure_column(
      conn,
      "flasks",
      "flask_type",
      "TEXT NOT NULL DEFAULT 'T75'",
    )?;
    Self::ensure_column(
      conn,
      "flasks",
      "medium",
      "TEXT",
    )?;
    Self::ensure_column(
      conn,
      "flasks",
      "initial_cell_density",
      "REAL NOT NULL DEFAULT 0.0",
    )?;
    Self::ensure_column(
      conn,
      "flasks",
      "initial_cell_count",
      "REAL NOT NULL DEFAULT 0.0",
    )?;
    Self::ensure_column(
      conn,
      "flask_measurements",
      "operator_initials",
      "TEXT",
    )?;
    Self::ensure_column(
      conn,
      "flask_passage_history",
      "operator_initials",
      "TEXT",
    )?;

    Ok(())
  }

  /// Migration 2: make the audit trail tamper-evident.
  ///
  /// Adds a sequence number and a SHA-256 hash chain to audit_events,
  /// backfills the chain over existing events in timestamp order, and adds
  /// triggers that reject UPDATE and DELETE on the table.
  fn migration_002_audit_hash_chain(conn: &Connection) -> SqliteResult<()> {
    Self::ensure_column(conn, "audit_events", "seq", "INTEGER")?;
    Self::ensure_column(conn, "audit_events", "prev_hash", "TEXT")?;
    Self::ensure_column(conn, "audit_events", "hash", "TEXT")?;

    let existing: Vec<AuditEvent> = {
      let mut stmt = conn.prepare(
        "SELECT id, timestamp, action, entity_type, entity_id, operator_initials, details
         FROM audit_events ORDER BY timestamp ASC, id ASC",
      )?;
      let rows = stmt.query_map([], audit_event_from_row)?;
      rows.collect::<SqliteResult<_>>()?
    };
    let mut prev = AUDIT_GENESIS_HASH.to_string();
    for (index, event) in existing.iter().enumerate() {
      let seq = index as i64 + 1;
      let hash = audit_event_hash(&prev, seq, event);
      conn.execute(
        "UPDATE audit_events SET seq = ?1, prev_hash = ?2, hash = ?3 WHERE id = ?4",
        rusqlite::params![seq, &prev, &hash, &event.id],
      )?;
      prev = hash;
    }

    conn.execute_batch(
      r#"
      CREATE UNIQUE INDEX IF NOT EXISTS idx_audit_events_seq ON audit_events(seq);

      CREATE TRIGGER IF NOT EXISTS audit_events_no_update
      BEFORE UPDATE ON audit_events
      BEGIN
        SELECT RAISE(ABORT, 'audit_events is append-only');
      END;

      CREATE TRIGGER IF NOT EXISTS audit_events_no_delete
      BEFORE DELETE ON audit_events
      BEGIN
        SELECT RAISE(ABORT, 'audit_events is append-only');
      END;
      "#,
    )?;
    Ok(())
  }

  fn ensure_column(
    conn: &Connection,
    table: &str,
    column: &str,
    definition: &str,
  ) -> SqliteResult<()> {
    let columns = Self::table_columns(conn, table)?;
    if !columns.contains(column) {
      let sql = format!("ALTER TABLE {table} ADD COLUMN {column} {definition}");
      conn.execute(&sql, [])?;
    }
    Ok(())
  }

  fn table_columns(conn: &Connection, table: &str) -> SqliteResult<HashSet<String>> {
    let mut columns = HashSet::new();
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let mapped = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for column in mapped {
      columns.insert(column?);
    }
    Ok(columns)
  }

  pub fn get_connection(path: &Path) -> SqliteResult<Connection> {
    let conn = Connection::open(path)?;
    Self::configure_connection(&conn)?;
    Ok(conn)
  }
}

// Incubator operations
pub fn create_incubator(db: &Connection, incubator: &Incubator) -> SqliteResult<()> {
  db.execute(
    "INSERT INTO incubators (id, name, temperature, description, created_at)
     VALUES (?1, ?2, ?3, ?4, ?5)",
    rusqlite::params![
      &incubator.id,
      &incubator.name,
      incubator.temperature,
      &incubator.description,
      &incubator.created_at
    ],
  )?;
  Ok(())
}

pub fn get_incubators(db: &Connection) -> SqliteResult<Vec<Incubator>> {
  let mut stmt = db.prepare(
    "SELECT id, name, temperature, description, created_at
     FROM incubators
     ORDER BY name ASC",
  )?;
  let incubators = stmt.query_map([], |row| {
    Ok(Incubator {
      id: row.get(0)?,
      name: row.get(1)?,
      temperature: row.get(2)?,
      description: row.get(3)?,
      created_at: row.get(4)?,
    })
  })?;

  let mut result = vec![];
  for incubator in incubators {
    result.push(incubator?);
  }
  Ok(result)
}

pub fn get_incubator_by_id(db: &Connection, id: &str) -> SqliteResult<Option<Incubator>> {
  db.query_row(
    "SELECT id, name, temperature, description, created_at
     FROM incubators
     WHERE id = ?1",
    rusqlite::params![id],
    |row| {
      Ok(Incubator {
        id: row.get(0)?,
        name: row.get(1)?,
        temperature: row.get(2)?,
        description: row.get(3)?,
        created_at: row.get(4)?,
      })
    },
  )
  .optional()
}

pub fn update_incubator(
  db: &Connection,
  id: &str,
  name: &str,
  temperature: f64,
  description: Option<String>,
) -> SqliteResult<()> {
  db.execute(
    "UPDATE incubators
     SET name = ?2, temperature = ?3, description = ?4
     WHERE id = ?1",
    rusqlite::params![id, name, temperature, description],
  )?;
  Ok(())
}

pub fn delete_incubator(db: &Connection, id: &str) -> SqliteResult<()> {
  // Explicit cleanup keeps behavior stable for old databases that predate ON DELETE CASCADE.
  db.execute(
    "DELETE FROM flask_measurements
     WHERE flask_id IN (SELECT id FROM flasks WHERE incubator_id = ?1)",
    rusqlite::params![id],
  )?;
  db.execute(
    "DELETE FROM flask_passage_history
     WHERE flask_id IN (SELECT id FROM flasks WHERE incubator_id = ?1)",
    rusqlite::params![id],
  )?;
  db.execute(
    "DELETE FROM plate_wells
     WHERE plate_id IN (SELECT id FROM plates WHERE incubator_id = ?1)",
    rusqlite::params![id],
  )?;
  db.execute(
    "DELETE FROM plates WHERE incubator_id = ?1",
    rusqlite::params![id],
  )?;
  db.execute(
    "DELETE FROM flasks WHERE incubator_id = ?1",
    rusqlite::params![id],
  )?;
  db.execute("DELETE FROM incubators WHERE id = ?1", rusqlite::params![id])?;
  Ok(())
}

// Flask operations
pub fn create_flask(db: &Connection, flask: &Flask) -> SqliteResult<()> {
  db.execute(
    "INSERT INTO flasks (
      id, incubator_id, cell_line_id, flask_name, flask_type, medium, passage_number, volume,
      initial_cell_density, initial_cell_count, created_at, updated_at
    )
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
    rusqlite::params![
      &flask.id,
      &flask.incubator_id,
      &flask.cell_line_id,
      &flask.flask_name,
      &flask.flask_type,
      &flask.medium,
      flask.passage_number,
      flask.volume,
      flask.initial_cell_density,
      flask.initial_cell_count,
      &flask.created_at,
      &flask.updated_at
    ],
  )?;
  Ok(())
}

pub fn get_flasks(db: &Connection, incubator_id: &str) -> SqliteResult<Vec<Flask>> {
  let mut stmt = db.prepare(
    "SELECT
      id, incubator_id, cell_line_id, flask_name, flask_type, medium, passage_number, volume,
      initial_cell_density, initial_cell_count, created_at, updated_at
     FROM flasks
     WHERE incubator_id = ?1
     ORDER BY created_at ASC",
  )?;
  let flasks = stmt.query_map(rusqlite::params![incubator_id], |row| {
    Ok(Flask {
      id: row.get(0)?,
      incubator_id: row.get(1)?,
      cell_line_id: row.get(2)?,
      flask_name: row.get(3)?,
      flask_type: row.get(4)?,
      medium: row.get(5)?,
      passage_number: row.get(6)?,
      volume: row.get(7)?,
      initial_cell_density: row.get(8)?,
      initial_cell_count: row.get(9)?,
      created_at: row.get(10)?,
      updated_at: row.get(11)?,
    })
  })?;

  let mut result = vec![];
  for flask in flasks {
    result.push(flask?);
  }
  Ok(result)
}

pub fn get_all_flasks(db: &Connection) -> SqliteResult<Vec<Flask>> {
  let mut stmt = db.prepare(
    "SELECT
      id, incubator_id, cell_line_id, flask_name, flask_type, medium, passage_number, volume,
      initial_cell_density, initial_cell_count, created_at, updated_at
     FROM flasks
     ORDER BY created_at ASC",
  )?;
  let flasks = stmt.query_map([], |row| {
    Ok(Flask {
      id: row.get(0)?,
      incubator_id: row.get(1)?,
      cell_line_id: row.get(2)?,
      flask_name: row.get(3)?,
      flask_type: row.get(4)?,
      medium: row.get(5)?,
      passage_number: row.get(6)?,
      volume: row.get(7)?,
      initial_cell_density: row.get(8)?,
      initial_cell_count: row.get(9)?,
      created_at: row.get(10)?,
      updated_at: row.get(11)?,
    })
  })?;

  let mut result = vec![];
  for flask in flasks {
    result.push(flask?);
  }
  Ok(result)
}

pub fn get_flask_by_id(db: &Connection, id: &str) -> SqliteResult<Option<Flask>> {
  db.query_row(
    "SELECT
      id, incubator_id, cell_line_id, flask_name, flask_type, medium, passage_number, volume,
      initial_cell_density, initial_cell_count, created_at, updated_at
     FROM flasks
     WHERE id = ?1",
    rusqlite::params![id],
    |row| {
      Ok(Flask {
        id: row.get(0)?,
        incubator_id: row.get(1)?,
        cell_line_id: row.get(2)?,
        flask_name: row.get(3)?,
        flask_type: row.get(4)?,
        medium: row.get(5)?,
        passage_number: row.get(6)?,
        volume: row.get(7)?,
        initial_cell_density: row.get(8)?,
        initial_cell_count: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
      })
    },
  )
  .optional()
}

pub fn update_flask_name(
  db: &Connection,
  id: &str,
  flask_name: Option<String>,
  updated_at: &str,
) -> SqliteResult<()> {
  db.execute(
    "UPDATE flasks
     SET flask_name = ?2,
         updated_at = ?3
     WHERE id = ?1",
    rusqlite::params![id, flask_name, updated_at],
  )?;
  Ok(())
}

pub fn update_flask_medium(
  db: &Connection,
  id: &str,
  medium: Option<String>,
  updated_at: &str,
) -> SqliteResult<()> {
  db.execute(
    "UPDATE flasks
     SET medium = ?2,
         updated_at = ?3
     WHERE id = ?1",
    rusqlite::params![id, medium, updated_at],
  )?;
  Ok(())
}

pub fn update_flask_after_passage(
  db: &Connection,
  id: &str,
  passage_number: i32,
  volume: f64,
  initial_cell_density: f64,
  initial_cell_count: f64,
  updated_at: &str,
) -> SqliteResult<()> {
  db.execute(
    "UPDATE flasks
     SET passage_number = ?2,
         volume = ?3,
         initial_cell_density = ?4,
         initial_cell_count = ?5,
         updated_at = ?6
     WHERE id = ?1",
    rusqlite::params![
      id,
      passage_number,
      volume,
      initial_cell_density,
      initial_cell_count,
      updated_at
    ],
  )?;
  Ok(())
}

pub fn touch_flask_updated_at(
  db: &Connection,
  id: &str,
  updated_at: &str,
) -> SqliteResult<()> {
  db.execute(
    "UPDATE flasks
     SET updated_at = ?2
     WHERE id = ?1",
    rusqlite::params![id, updated_at],
  )?;
  Ok(())
}

pub fn delete_flask(db: &Connection, id: &str) -> SqliteResult<()> {
  db.execute(
    "DELETE FROM flask_measurements WHERE flask_id = ?1",
    rusqlite::params![id],
  )?;
  db.execute(
    "DELETE FROM flask_passage_history WHERE flask_id = ?1",
    rusqlite::params![id],
  )?;
  db.execute("DELETE FROM flasks WHERE id = ?1", rusqlite::params![id])?;
  Ok(())
}

// Plate operations
pub fn create_plate(db: &Connection, plate: &Plate) -> SqliteResult<()> {
  db.execute(
    "INSERT INTO plates (
      id, incubator_id, name, format, is_mixed, primary_cell_line_id, created_at, updated_at
    )
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    rusqlite::params![
      &plate.id,
      &plate.incubator_id,
      &plate.name,
      plate.format,
      if plate.is_mixed { 1 } else { 0 },
      &plate.primary_cell_line_id,
      &plate.created_at,
      &plate.updated_at
    ],
  )?;
  Ok(())
}

pub fn get_plates(db: &Connection, incubator_id: &str) -> SqliteResult<Vec<Plate>> {
  let mut stmt = db.prepare(
    "SELECT
      id, incubator_id, name, format, is_mixed, primary_cell_line_id, created_at, updated_at
     FROM plates
     WHERE incubator_id = ?1
     ORDER BY created_at ASC",
  )?;
  let rows = stmt.query_map(rusqlite::params![incubator_id], |row| {
    Ok(Plate {
      id: row.get(0)?,
      incubator_id: row.get(1)?,
      name: row.get(2)?,
      format: row.get(3)?,
      is_mixed: row.get::<_, i32>(4)? != 0,
      primary_cell_line_id: row.get(5)?,
      created_at: row.get(6)?,
      updated_at: row.get(7)?,
    })
  })?;

  let mut result = vec![];
  for row in rows {
    result.push(row?);
  }
  Ok(result)
}

pub fn get_all_plates(db: &Connection) -> SqliteResult<Vec<Plate>> {
  let mut stmt = db.prepare(
    "SELECT
      id, incubator_id, name, format, is_mixed, primary_cell_line_id, created_at, updated_at
     FROM plates
     ORDER BY created_at ASC",
  )?;
  let rows = stmt.query_map([], |row| {
    Ok(Plate {
      id: row.get(0)?,
      incubator_id: row.get(1)?,
      name: row.get(2)?,
      format: row.get(3)?,
      is_mixed: row.get::<_, i32>(4)? != 0,
      primary_cell_line_id: row.get(5)?,
      created_at: row.get(6)?,
      updated_at: row.get(7)?,
    })
  })?;

  let mut result = vec![];
  for row in rows {
    result.push(row?);
  }
  Ok(result)
}

pub fn get_plate_by_id(db: &Connection, id: &str) -> SqliteResult<Option<Plate>> {
  db.query_row(
    "SELECT
      id, incubator_id, name, format, is_mixed, primary_cell_line_id, created_at, updated_at
     FROM plates
     WHERE id = ?1",
    rusqlite::params![id],
    |row| {
      Ok(Plate {
        id: row.get(0)?,
        incubator_id: row.get(1)?,
        name: row.get(2)?,
        format: row.get(3)?,
        is_mixed: row.get::<_, i32>(4)? != 0,
        primary_cell_line_id: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
      })
    },
  )
  .optional()
}

pub fn touch_plate_updated_at(db: &Connection, id: &str, updated_at: &str) -> SqliteResult<()> {
  db.execute(
    "UPDATE plates
     SET updated_at = ?2
     WHERE id = ?1",
    rusqlite::params![id, updated_at],
  )?;
  Ok(())
}

pub fn delete_plate(db: &Connection, id: &str) -> SqliteResult<()> {
  db.execute(
    "DELETE FROM plate_wells WHERE plate_id = ?1",
    rusqlite::params![id],
  )?;
  db.execute("DELETE FROM plates WHERE id = ?1", rusqlite::params![id])?;
  Ok(())
}

pub fn create_plate_well(db: &Connection, well: &PlateWell) -> SqliteResult<()> {
  db.execute(
    "INSERT INTO plate_wells (
      id, plate_id, well_key, cell_line_id, seeding_density, notes, updated_at
    )
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    rusqlite::params![
      &well.id,
      &well.plate_id,
      &well.well_key,
      &well.cell_line_id,
      well.seeding_density,
      &well.notes,
      &well.updated_at
    ],
  )?;
  Ok(())
}

pub fn get_plate_wells(db: &Connection, plate_id: &str) -> SqliteResult<Vec<PlateWell>> {
  let mut stmt = db.prepare(
    "SELECT
      id, plate_id, well_key, cell_line_id, seeding_density, notes, updated_at
     FROM plate_wells
     WHERE plate_id = ?1
     ORDER BY well_key ASC",
  )?;
  let rows = stmt.query_map(rusqlite::params![plate_id], |row| {
    Ok(PlateWell {
      id: row.get(0)?,
      plate_id: row.get(1)?,
      well_key: row.get(2)?,
      cell_line_id: row.get(3)?,
      seeding_density: row.get(4)?,
      notes: row.get(5)?,
      updated_at: row.get(6)?,
    })
  })?;

  let mut result = vec![];
  for row in rows {
    result.push(row?);
  }
  Ok(result)
}

pub fn get_all_plate_wells(db: &Connection) -> SqliteResult<Vec<PlateWell>> {
  let mut stmt = db.prepare(
    "SELECT
      id, plate_id, well_key, cell_line_id, seeding_density, notes, updated_at
     FROM plate_wells
     ORDER BY plate_id ASC, well_key ASC",
  )?;
  let rows = stmt.query_map([], |row| {
    Ok(PlateWell {
      id: row.get(0)?,
      plate_id: row.get(1)?,
      well_key: row.get(2)?,
      cell_line_id: row.get(3)?,
      seeding_density: row.get(4)?,
      notes: row.get(5)?,
      updated_at: row.get(6)?,
    })
  })?;

  let mut result = vec![];
  for row in rows {
    result.push(row?);
  }
  Ok(result)
}

pub fn upsert_plate_well_assignment(
  db: &Connection,
  plate_id: &str,
  well_key: &str,
  cell_line_id: Option<String>,
  seeding_density: Option<f64>,
  notes: Option<String>,
  updated_at: &str,
) -> SqliteResult<()> {
  db.execute(
    "INSERT INTO plate_wells (
      id, plate_id, well_key, cell_line_id, seeding_density, notes, updated_at
    )
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
    ON CONFLICT(plate_id, well_key)
    DO UPDATE SET
      cell_line_id = excluded.cell_line_id,
      seeding_density = excluded.seeding_density,
      notes = excluded.notes,
      updated_at = excluded.updated_at",
    rusqlite::params![
      uuid::Uuid::new_v4().to_string(),
      plate_id,
      well_key,
      cell_line_id,
      seeding_density,
      notes,
      updated_at
    ],
  )?;
  Ok(())
}

// Cell line operations
pub fn create_cell_line(db: &Connection, cell_line: &CellLine) -> SqliteResult<()> {
  db.execute(
    "INSERT INTO cell_lines (
      id, name, doubling_time, max_density,
      yellow_alert_threshold, red_alert_threshold, created_at
    )
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    rusqlite::params![
      &cell_line.id,
      &cell_line.name,
      cell_line.doubling_time,
      cell_line.max_density,
      cell_line.yellow_alert_threshold,
      cell_line.red_alert_threshold,
      &cell_line.created_at
    ],
  )?;
  Ok(())
}

pub fn get_cell_lines(db: &Connection) -> SqliteResult<Vec<CellLine>> {
  let mut stmt = db.prepare(
    "SELECT
      id, name, doubling_time, max_density,
      yellow_alert_threshold, red_alert_threshold, created_at
     FROM cell_lines
     ORDER BY name ASC",
  )?;
  let cell_lines = stmt.query_map([], |row| {
    Ok(CellLine {
      id: row.get(0)?,
      name: row.get(1)?,
      doubling_time: row.get(2)?,
      max_density: row.get(3)?,
      yellow_alert_threshold: row.get(4)?,
      red_alert_threshold: row.get(5)?,
      created_at: row.get(6)?,
    })
  })?;

  let mut result = vec![];
  for line in cell_lines {
    result.push(line?);
  }
  Ok(result)
}

pub fn get_cell_line_by_id(db: &Connection, id: &str) -> SqliteResult<Option<CellLine>> {
  db.query_row(
    "SELECT
      id, name, doubling_time, max_density,
      yellow_alert_threshold, red_alert_threshold, created_at
     FROM cell_lines
     WHERE id = ?1",
    rusqlite::params![id],
    |row| {
      Ok(CellLine {
        id: row.get(0)?,
        name: row.get(1)?,
        doubling_time: row.get(2)?,
        max_density: row.get(3)?,
        yellow_alert_threshold: row.get(4)?,
        red_alert_threshold: row.get(5)?,
        created_at: row.get(6)?,
      })
    },
  )
  .optional()
}

pub fn update_cell_line(
  db: &Connection,
  id: &str,
  name: &str,
  doubling_time: f64,
  max_density: f64,
  yellow_alert_threshold: f64,
  red_alert_threshold: f64,
) -> SqliteResult<()> {
  db.execute(
    "UPDATE cell_lines
     SET name = ?2,
         doubling_time = ?3,
         max_density = ?4,
         yellow_alert_threshold = ?5,
         red_alert_threshold = ?6
     WHERE id = ?1",
    rusqlite::params![
      id,
      name,
      doubling_time,
      max_density,
      yellow_alert_threshold,
      red_alert_threshold
    ],
  )?;
  Ok(())
}

pub fn delete_cell_line(db: &Connection, id: &str) -> SqliteResult<()> {
  // Explicit cleanup keeps behavior stable for old databases that predate ON DELETE CASCADE.
  db.execute(
    "DELETE FROM flask_measurements
     WHERE flask_id IN (SELECT id FROM flasks WHERE cell_line_id = ?1)",
    rusqlite::params![id],
  )?;
  db.execute(
    "DELETE FROM flask_passage_history
     WHERE flask_id IN (SELECT id FROM flasks WHERE cell_line_id = ?1)",
    rusqlite::params![id],
  )?;
  db.execute(
    "DELETE FROM flasks WHERE cell_line_id = ?1",
    rusqlite::params![id],
  )?;
  db.execute("DELETE FROM cell_lines WHERE id = ?1", rusqlite::params![id])?;
  Ok(())
}

// Measurement operations
pub fn add_measurement(db: &Connection, measurement: &FlaskMeasurement) -> SqliteResult<()> {
  db.execute(
    "INSERT INTO flask_measurements (
      id, flask_id, timestamp, measured_cell_density, volume, operator_initials, notes
    )
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    rusqlite::params![
      &measurement.id,
      &measurement.flask_id,
      &measurement.timestamp,
      measurement.measured_cell_density,
      measurement.volume,
      &measurement.operator_initials,
      &measurement.notes
    ],
  )?;
  Ok(())
}

pub fn get_measurements(db: &Connection, flask_id: &str) -> SqliteResult<Vec<FlaskMeasurement>> {
  let mut stmt = db.prepare(
    "SELECT id, flask_id, timestamp, measured_cell_density, volume, operator_initials, notes
     FROM flask_measurements
     WHERE flask_id = ?1
     ORDER BY timestamp ASC",
  )?;
  let measurements = stmt.query_map(rusqlite::params![flask_id], |row| {
    Ok(FlaskMeasurement {
      id: row.get(0)?,
      flask_id: row.get(1)?,
      timestamp: row.get(2)?,
      measured_cell_density: row.get(3)?,
      volume: row.get(4)?,
      operator_initials: row.get(5)?,
      notes: row.get(6)?,
    })
  })?;

  let mut result = vec![];
  for measurement in measurements {
    result.push(measurement?);
  }
  Ok(result)
}

pub fn get_all_measurements(db: &Connection) -> SqliteResult<Vec<FlaskMeasurement>> {
  let mut stmt = db.prepare(
    "SELECT id, flask_id, timestamp, measured_cell_density, volume, operator_initials, notes
     FROM flask_measurements
     ORDER BY timestamp ASC",
  )?;
  let measurements = stmt.query_map([], |row| {
    Ok(FlaskMeasurement {
      id: row.get(0)?,
      flask_id: row.get(1)?,
      timestamp: row.get(2)?,
      measured_cell_density: row.get(3)?,
      volume: row.get(4)?,
      operator_initials: row.get(5)?,
      notes: row.get(6)?,
    })
  })?;

  let mut result = vec![];
  for measurement in measurements {
    result.push(measurement?);
  }
  Ok(result)
}

pub fn get_measurement_by_id(
  db: &Connection,
  id: &str,
) -> SqliteResult<Option<FlaskMeasurement>> {
  db.query_row(
    "SELECT id, flask_id, timestamp, measured_cell_density, volume, operator_initials, notes
     FROM flask_measurements
     WHERE id = ?1",
    rusqlite::params![id],
    |row| {
      Ok(FlaskMeasurement {
        id: row.get(0)?,
        flask_id: row.get(1)?,
        timestamp: row.get(2)?,
        measured_cell_density: row.get(3)?,
        volume: row.get(4)?,
        operator_initials: row.get(5)?,
        notes: row.get(6)?,
      })
    },
  )
  .optional()
}

pub fn update_measurement(
  db: &Connection,
  id: &str,
  measured_cell_density: f64,
  volume: f64,
  operator_initials: Option<String>,
  notes: Option<String>,
) -> SqliteResult<()> {
  db.execute(
    "UPDATE flask_measurements
     SET measured_cell_density = ?2,
         volume = ?3,
         operator_initials = ?4,
         notes = ?5
     WHERE id = ?1",
    rusqlite::params![id, measured_cell_density, volume, operator_initials, notes],
  )?;
  Ok(())
}

pub fn delete_measurement(db: &Connection, id: &str) -> SqliteResult<()> {
  db.execute(
    "DELETE FROM flask_measurements WHERE id = ?1",
    rusqlite::params![id],
  )?;
  Ok(())
}

/// Timestamp and density of the most recent record. Timestamps are compared
/// as instants by the caller; SQL text order only narrows the candidates.
pub fn get_latest_measurement(db: &Connection, flask_id: &str) -> SqliteResult<Option<(String, f64)>> {
  let mut stmt = db.prepare(
    "SELECT timestamp, measured_cell_density
     FROM flask_measurements
     WHERE flask_id = ?1",
  )?;
  let rows = stmt.query_map(rusqlite::params![flask_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
  let mut latest: Option<(String, f64)> = None;
  for row in rows {
    let (timestamp, density): (String, f64) = row?;
    let newer = match &latest {
      None => true,
      Some((current, _)) => crate::calculations::is_later(&timestamp, current),
    };
    if newer {
      latest = Some((timestamp, density));
    }
  }
  Ok(latest)
}

// Passage operations
pub fn create_passage(db: &Connection, passage: &FlaskPassageHistory) -> SqliteResult<()> {
  db.execute(
    "INSERT INTO flask_passage_history (
      id, flask_id, passage_number, timestamp,
      dilution_factor, cell_density_at_passage, volume, operator_initials
    )
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
    rusqlite::params![
      &passage.id,
      &passage.flask_id,
      passage.passage_number,
      &passage.timestamp,
      passage.dilution_factor,
      passage.cell_density_at_passage,
      passage.volume,
      &passage.operator_initials
    ],
  )?;
  Ok(())
}

pub fn get_passage_history(
  db: &Connection,
  flask_id: &str,
) -> SqliteResult<Vec<FlaskPassageHistory>> {
  let mut stmt = db.prepare(
    "SELECT id, flask_id, passage_number, timestamp, dilution_factor, cell_density_at_passage, volume, operator_initials
     FROM flask_passage_history
     WHERE flask_id = ?1
     ORDER BY timestamp ASC",
  )?;
  let passages = stmt.query_map(rusqlite::params![flask_id], |row| {
    Ok(FlaskPassageHistory {
      id: row.get(0)?,
      flask_id: row.get(1)?,
      passage_number: row.get(2)?,
      timestamp: row.get(3)?,
      dilution_factor: row.get(4)?,
      cell_density_at_passage: row.get(5)?,
      volume: row.get(6)?,
      operator_initials: row.get(7)?,
    })
  })?;

  let mut result = vec![];
  for passage in passages {
    result.push(passage?);
  }
  Ok(result)
}

pub fn get_all_passages(db: &Connection) -> SqliteResult<Vec<FlaskPassageHistory>> {
  let mut stmt = db.prepare(
    "SELECT id, flask_id, passage_number, timestamp, dilution_factor, cell_density_at_passage, volume, operator_initials
     FROM flask_passage_history
     ORDER BY timestamp ASC",
  )?;
  let passages = stmt.query_map([], |row| {
    Ok(FlaskPassageHistory {
      id: row.get(0)?,
      flask_id: row.get(1)?,
      passage_number: row.get(2)?,
      timestamp: row.get(3)?,
      dilution_factor: row.get(4)?,
      cell_density_at_passage: row.get(5)?,
      volume: row.get(6)?,
      operator_initials: row.get(7)?,
    })
  })?;

  let mut result = vec![];
  for passage in passages {
    result.push(passage?);
  }
  Ok(result)
}

pub fn get_passage_by_id(
  db: &Connection,
  id: &str,
) -> SqliteResult<Option<FlaskPassageHistory>> {
  db.query_row(
    "SELECT id, flask_id, passage_number, timestamp, dilution_factor, cell_density_at_passage, volume, operator_initials
     FROM flask_passage_history
     WHERE id = ?1",
    rusqlite::params![id],
    |row| {
      Ok(FlaskPassageHistory {
        id: row.get(0)?,
        flask_id: row.get(1)?,
        passage_number: row.get(2)?,
        timestamp: row.get(3)?,
        dilution_factor: row.get(4)?,
        cell_density_at_passage: row.get(5)?,
        volume: row.get(6)?,
        operator_initials: row.get(7)?,
      })
    },
  )
  .optional()
}

pub fn update_passage(
  db: &Connection,
  id: &str,
  dilution_factor: f64,
  cell_density_at_passage: f64,
  volume: f64,
  operator_initials: Option<String>,
) -> SqliteResult<()> {
  db.execute(
    "UPDATE flask_passage_history
     SET dilution_factor = ?2,
         cell_density_at_passage = ?3,
         volume = ?4,
         operator_initials = ?5
     WHERE id = ?1",
    rusqlite::params![id, dilution_factor, cell_density_at_passage, volume, operator_initials],
  )?;
  Ok(())
}

pub fn get_latest_passage_for_flask(
  db: &Connection,
  flask_id: &str,
) -> SqliteResult<Option<FlaskPassageHistory>> {
  db.query_row(
    "SELECT id, flask_id, passage_number, timestamp, dilution_factor, cell_density_at_passage, volume, operator_initials
     FROM flask_passage_history
     WHERE flask_id = ?1
     ORDER BY timestamp DESC
     LIMIT 1",
    rusqlite::params![flask_id],
    |row| {
      Ok(FlaskPassageHistory {
        id: row.get(0)?,
        flask_id: row.get(1)?,
        passage_number: row.get(2)?,
        timestamp: row.get(3)?,
        dilution_factor: row.get(4)?,
        cell_density_at_passage: row.get(5)?,
        volume: row.get(6)?,
        operator_initials: row.get(7)?,
      })
    },
  )
  .optional()
}

/// Timestamp and density of the most recent record. Timestamps are compared
/// as instants by the caller; SQL text order only narrows the candidates.
pub fn get_latest_passage(db: &Connection, flask_id: &str) -> SqliteResult<Option<(String, f64)>> {
  let mut stmt = db.prepare(
    "SELECT timestamp, cell_density_at_passage
     FROM flask_passage_history
     WHERE flask_id = ?1",
  )?;
  let rows = stmt.query_map(rusqlite::params![flask_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
  let mut latest: Option<(String, f64)> = None;
  for row in rows {
    let (timestamp, density): (String, f64) = row?;
    let newer = match &latest {
      None => true,
      Some((current, _)) => crate::calculations::is_later(&timestamp, current),
    };
    if newer {
      latest = Some((timestamp, density));
    }
  }
  Ok(latest)
}

// Audit operations
//
// The audit trail is an append-only hash chain. Each event stores the hash of
// the event before it, and its own hash covers that link plus every field of
// the event. Editing, deleting or reordering any stored event breaks the chain
// from that point on, which verify_audit_chain reports.
//
// This makes tampering evident, not impossible: anyone who can write to the
// SQLite file can drop the triggers and rebuild the chain. Recording the chain
// head somewhere else (an exported report, a second system) closes that gap.

pub const AUDIT_GENESIS_HASH: &str =
  "0000000000000000000000000000000000000000000000000000000000000000";

fn audit_event_from_row(row: &rusqlite::Row<'_>) -> SqliteResult<AuditEvent> {
  Ok(AuditEvent {
    id: row.get(0)?,
    timestamp: row.get(1)?,
    action: row.get(2)?,
    entity_type: row.get(3)?,
    entity_id: row.get(4)?,
    operator_initials: row.get(5)?,
    details: row.get(6)?,
  })
}

/// SHA-256 over a JSON array of the link and the event's fields. JSON keeps
/// the encoding unambiguous: no field value can imitate a separator.
pub fn audit_event_hash(prev_hash: &str, seq: i64, event: &AuditEvent) -> String {
  use sha2::{Digest, Sha256};
  let canonical = serde_json::json!([
    prev_hash,
    seq,
    event.id,
    event.timestamp,
    event.action,
    event.entity_type,
    event.entity_id,
    event.operator_initials,
    event.details,
  ])
  .to_string();
  let digest = Sha256::digest(canonical.as_bytes());
  digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn audit_chain_head(db: &Connection) -> SqliteResult<(i64, String)> {
  db.query_row(
    "SELECT seq, hash FROM audit_events WHERE seq IS NOT NULL ORDER BY seq DESC LIMIT 1",
    [],
    |row| Ok((row.get(0)?, row.get(1)?)),
  )
  .optional()
  .map(|head| head.unwrap_or((0, AUDIT_GENESIS_HASH.to_string())))
}

/// Appends an event to the chain. The unique index on seq makes a concurrent
/// writer that read the same head fail instead of forking the chain.
pub fn add_audit_event(db: &Connection, event: &AuditEvent) -> SqliteResult<()> {
  let (head_seq, head_hash) = audit_chain_head(db)?;
  let seq = head_seq + 1;
  let hash = audit_event_hash(&head_hash, seq, event);
  db.execute(
    "INSERT INTO audit_events (
      id, timestamp, action, entity_type, entity_id, operator_initials, details,
      seq, prev_hash, hash
    )
    VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
    rusqlite::params![
      &event.id,
      &event.timestamp,
      &event.action,
      &event.entity_type,
      &event.entity_id,
      &event.operator_initials,
      &event.details,
      seq,
      &head_hash,
      &hash
    ],
  )?;
  Ok(())
}

pub fn audit_event_exists(db: &Connection, id: &str) -> SqliteResult<bool> {
  db.query_row("SELECT 1 FROM audit_events WHERE id = ?1", [id], |_| Ok(()))
    .optional()
    .map(|found| found.is_some())
}

/// Events in the order they were appended to the chain.
pub fn get_audit_events(db: &Connection) -> SqliteResult<Vec<AuditEvent>> {
  let mut stmt = db.prepare(
    "SELECT id, timestamp, action, entity_type, entity_id, operator_initials, details
     FROM audit_events
     ORDER BY seq ASC",
  )?;
  let rows = stmt.query_map([], audit_event_from_row)?;
  rows.collect()
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AuditChainReport {
  pub valid: bool,
  pub event_count: i64,
  pub head_hash: String,
  /// First sequence number whose stored link or hash does not match.
  pub first_invalid_seq: Option<i64>,
  pub problem: Option<String>,
}

/// Recomputes the whole chain from the genesis hash.
// `expected_seq` is the sequence the chain should have, not a loop index: it
// is compared against each row's stored `seq`, so it stays explicit.
#[allow(clippy::explicit_counter_loop)]
pub fn verify_audit_chain(db: &Connection) -> SqliteResult<AuditChainReport> {
  let mut stmt = db.prepare(
    "SELECT id, timestamp, action, entity_type, entity_id, operator_initials, details,
            seq, prev_hash, hash
     FROM audit_events
     ORDER BY seq ASC",
  )?;
  let rows = stmt.query_map([], |row| {
    Ok((
      audit_event_from_row(row)?,
      row.get::<_, Option<i64>>(7)?,
      row.get::<_, Option<String>>(8)?,
      row.get::<_, Option<String>>(9)?,
    ))
  })?;

  let mut expected_prev = AUDIT_GENESIS_HASH.to_string();
  let mut expected_seq = 1_i64;
  let mut count = 0_i64;
  for row in rows {
    let (event, seq, prev_hash, hash) = row?;
    count += 1;
    let fail = |problem: String| AuditChainReport {
      valid: false,
      event_count: count,
      head_hash: expected_prev.clone(),
      first_invalid_seq: seq.or(Some(expected_seq)),
      problem: Some(problem),
    };
    let Some(seq) = seq else {
      return Ok(fail(format!("event {} has no sequence number", event.id)));
    };
    if seq != expected_seq {
      return Ok(fail(format!("expected sequence {expected_seq}, found {seq}")));
    }
    if prev_hash.as_deref() != Some(expected_prev.as_str()) {
      return Ok(fail(format!("event {} does not link to the event before it", event.id)));
    }
    let recomputed = audit_event_hash(&expected_prev, seq, &event);
    if hash.as_deref() != Some(recomputed.as_str()) {
      return Ok(fail(format!("event {} was changed after it was recorded", event.id)));
    }
    expected_prev = recomputed;
    expected_seq += 1;
  }

  Ok(AuditChainReport {
    valid: true,
    event_count: count,
    head_hash: expected_prev,
    first_invalid_seq: None,
    problem: None,
  })
}

/// Clears operational data before a full restore. The audit trail is kept:
/// a restore is itself an audited action, not a way to replace history.
pub fn clear_all_data(db: &Connection) -> SqliteResult<()> {
  db.execute("DELETE FROM plate_wells", [])?;
  db.execute("DELETE FROM plates", [])?;
  db.execute("DELETE FROM flask_measurements", [])?;
  db.execute("DELETE FROM flask_passage_history", [])?;
  db.execute("DELETE FROM flasks", [])?;
  db.execute("DELETE FROM incubators", [])?;
  db.execute("DELETE FROM cell_lines", [])?;
  Ok(())
}

#[cfg(test)]
mod latest_density_tests {
  use super::*;

  #[test]
  fn latest_records_are_chosen_by_instant() {
    let conn = Database::in_memory().unwrap();
    conn.execute_batch(
      "INSERT INTO incubators VALUES ('i', 'Inc', 37.0, NULL, '2026-01-01T00:00:00Z');
       INSERT INTO cell_lines VALUES ('c', 'HEK', 24.0, 1.0e6, 70.0, 90.0, '2026-01-01T00:00:00Z');
       INSERT INTO flasks (id, incubator_id, cell_line_id, passage_number, volume, created_at, updated_at)
         VALUES ('f', 'i', 'c', 1, 10.0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z');
       INSERT INTO flask_measurements (id, flask_id, timestamp, measured_cell_density, volume)
         VALUES ('m1', 'f', '2026-01-02T08:00:00Z', 8.0e5, 10.0);
       INSERT INTO flask_passage_history (id, flask_id, passage_number, timestamp, dilution_factor, cell_density_at_passage, volume)
         VALUES ('p1', 'f', 2, '2026-01-02T09:00:00.000000000+00:00', 10.0, 8.0e4, 10.0),
                ('p2', 'f', 3, '2026-01-02T08:30:00+01:00', 10.0, 1.0e6, 10.0);",
    )
    .unwrap();
    let (_, passage_density) = get_latest_passage(&conn, "f").unwrap().unwrap();
    // p2 is 07:30Z, earlier than p1 at 09:00Z, although its text sorts later.
    assert_eq!(passage_density, 8.0e4);
    let measurement = get_latest_measurement(&conn, "f").unwrap();
    let passage = get_latest_passage(&conn, "f").unwrap();
    let density = crate::calculations::latest_recorded_density(
      measurement.as_ref().map(|(t, d)| (t.as_str(), *d)),
      passage.as_ref().map(|(t, d)| (t.as_str(), *d)),
      0.0,
    );
    assert_eq!(density, 8.0e4);
  }
}

#[cfg(test)]
mod migration_tests {
  use super::{Database, LATEST_SCHEMA_VERSION};
  use rusqlite::Connection;


  fn cols(conn: &Connection, table: &str) -> Vec<String> {
    let mut st = conn.prepare(&format!("PRAGMA table_info({table})")).unwrap();
    st.query_map([], |r| r.get::<_, String>(1)).unwrap().map(|c| c.unwrap()).collect()
  }

  #[test]
  fn fresh_database_reaches_latest_version() {
    let conn = Database::in_memory().unwrap();
    assert_eq!(Database::schema_version(&conn).unwrap(), LATEST_SCHEMA_VERSION);
    assert!(cols(&conn, "flasks").contains(&"initial_cell_count".to_string()));
  }

  #[test]
  fn migrations_are_idempotent() {
    let mut conn = Database::in_memory().unwrap();
    Database::run_migrations(&mut conn).unwrap();
    assert_eq!(Database::schema_version(&conn).unwrap(), LATEST_SCHEMA_VERSION);
  }

  #[test]
  fn unversioned_legacy_file_is_upgraded_and_snapshotted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cell_culture.db");
    {
      let c = Connection::open(&path).unwrap();
      c.execute_batch(
        "CREATE TABLE incubators (id TEXT PRIMARY KEY, name TEXT NOT NULL, temperature REAL NOT NULL, description TEXT, created_at TEXT NOT NULL);
         CREATE TABLE cell_lines (id TEXT PRIMARY KEY, name TEXT NOT NULL, doubling_time REAL NOT NULL, max_density REAL NOT NULL, yellow_alert_threshold REAL NOT NULL, red_alert_threshold REAL NOT NULL, created_at TEXT NOT NULL, UNIQUE(name));
         CREATE TABLE flasks (id TEXT PRIMARY KEY, incubator_id TEXT NOT NULL, cell_line_id TEXT NOT NULL, passage_number INTEGER NOT NULL, volume REAL NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
         INSERT INTO incubators VALUES ('i1','Inc',37.0,NULL,'2026-01-01');",
      ).unwrap();
    }
    Database::new(&path).unwrap();
    let c = Connection::open(&path).unwrap();
    assert_eq!(Database::schema_version(&c).unwrap(), LATEST_SCHEMA_VERSION);
    assert!(cols(&c, "flasks").contains(&"flask_type".to_string()));
    let n: i64 = c.query_row("SELECT COUNT(*) FROM incubators", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    let snaps: Vec<_> = std::fs::read_dir(dir.path()).unwrap()
      .filter_map(|e| e.ok()).map(|e| e.file_name().to_string_lossy().to_string())
      .filter(|n| n.ends_with(".bak")).collect();
    assert_eq!(snaps.len(), 1, "{snaps:?}");
    let snap = Connection::open(dir.path().join(&snaps[0])).unwrap();
    assert_eq!(Database::schema_version(&snap).unwrap(), 0);
  }

  #[test]
  fn new_empty_file_gets_no_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cell_culture.db");
    Database::new(&path).unwrap();
    Database::new(&path).unwrap();
    let count = std::fs::read_dir(dir.path()).unwrap().count();
    assert_eq!(count, 1);
  }

  #[test]
  fn newer_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cell_culture.db");
    Database::new(&path).unwrap();
    Connection::open(&path).unwrap().pragma_update(None, "user_version", LATEST_SCHEMA_VERSION + 1).unwrap();
    let err = Database::new(&path).err().expect("must refuse");
    assert!(err.contains("newer version"), "{err}");
  }
}

#[cfg(test)]
mod audit_chain_tests {
  use super::*;

  fn event(id: &str, ts: &str) -> AuditEvent {
    AuditEvent {
      id: id.to_string(),
      timestamp: ts.to_string(),
      action: "create".to_string(),
      entity_type: "flask".to_string(),
      entity_id: format!("flask-{id}"),
      operator_initials: Some("MB".to_string()),
      details: None,
    }
  }

  fn seeded() -> Connection {
    let conn = Database::in_memory().unwrap();
    for (i, ts) in ["2026-01-01T00:00:00Z", "2026-01-02T00:00:00Z", "2026-01-03T00:00:00Z"].iter().enumerate() {
      add_audit_event(&conn, &event(&format!("e{i}"), ts)).unwrap();
    }
    conn
  }

  #[test]
  fn appended_events_form_a_valid_chain() {
    let conn = seeded();
    let report = verify_audit_chain(&conn).unwrap();
    assert!(report.valid, "{report:?}");
    assert_eq!(report.event_count, 3);
    assert_ne!(report.head_hash, AUDIT_GENESIS_HASH);
  }

  #[test]
  fn empty_chain_is_valid() {
    let conn = Database::in_memory().unwrap();
    let report = verify_audit_chain(&conn).unwrap();
    assert!(report.valid);
    assert_eq!(report.head_hash, AUDIT_GENESIS_HASH);
  }

  #[test]
  fn update_and_delete_are_rejected() {
    let conn = seeded();
    let update = conn.execute("UPDATE audit_events SET action = 'delete' WHERE id = 'e1'", []);
    assert!(update.unwrap_err().to_string().contains("append-only"));
    let delete = conn.execute("DELETE FROM audit_events WHERE id = 'e1'", []);
    assert!(delete.unwrap_err().to_string().contains("append-only"));
    assert!(verify_audit_chain(&conn).unwrap().valid);
  }

  #[test]
  fn edit_with_triggers_dropped_is_detected() {
    let conn = seeded();
    conn.execute_batch("DROP TRIGGER audit_events_no_update;").unwrap();
    conn.execute("UPDATE audit_events SET operator_initials = 'XX' WHERE id = 'e1'", []).unwrap();
    let report = verify_audit_chain(&conn).unwrap();
    assert!(!report.valid);
    assert_eq!(report.first_invalid_seq, Some(2));
  }

  #[test]
  fn deletion_with_triggers_dropped_is_detected() {
    let conn = seeded();
    conn.execute_batch("DROP TRIGGER audit_events_no_delete;").unwrap();
    conn.execute("DELETE FROM audit_events WHERE id = 'e1'", []).unwrap();
    let report = verify_audit_chain(&conn).unwrap();
    assert!(!report.valid);
    assert_eq!(report.first_invalid_seq, Some(3));
  }

  #[test]
  fn clear_all_data_keeps_the_audit_trail() {
    let conn = seeded();
    clear_all_data(&conn).unwrap();
    assert_eq!(get_audit_events(&conn).unwrap().len(), 3);
    assert!(verify_audit_chain(&conn).unwrap().valid);
  }

  #[test]
  fn concurrent_writer_with_stale_head_cannot_fork_the_chain() {
    let conn = seeded();
    let stale = event("fork", "2026-01-04T00:00:00Z");
    let hash = audit_event_hash(AUDIT_GENESIS_HASH, 3, &stale);
    let forked = conn.execute(
      "INSERT INTO audit_events (id, timestamp, action, entity_type, entity_id, seq, prev_hash, hash)
       VALUES ('fork', '2026-01-04', 'create', 'flask', 'f', 3, ?1, ?2)",
      rusqlite::params![AUDIT_GENESIS_HASH, hash],
    );
    assert!(forked.is_err());
  }

  #[test]
  fn legacy_events_are_backfilled_in_timestamp_order() {
    let mut conn = Connection::open_in_memory().unwrap();
    Database::configure_connection(&conn).unwrap();
    conn.execute_batch(
      "CREATE TABLE audit_events (id TEXT PRIMARY KEY, timestamp TEXT NOT NULL, action TEXT NOT NULL,
         entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, operator_initials TEXT, details TEXT);
       INSERT INTO audit_events VALUES ('late', '2026-02-01', 'delete', 'flask', 'f1', NULL, NULL);
       INSERT INTO audit_events VALUES ('early', '2026-01-01', 'create', 'flask', 'f1', 'MB', 'x');",
    )
    .unwrap();
    Database::run_migrations(&mut conn).unwrap();
    let ids: Vec<String> = get_audit_events(&conn).unwrap().into_iter().map(|e| e.id).collect();
    assert_eq!(ids, vec!["early", "late"]);
    assert!(verify_audit_chain(&conn).unwrap().valid);
  }
}
