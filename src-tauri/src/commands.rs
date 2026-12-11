use crate::{db, models::*, AppState};
use chrono::Utc;
use csv::Writer;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use tauri::{AppHandle, State};
use tauri_plugin_shell::ShellExt;

fn get_db_path(state: &State<'_, AppState>) -> Result<PathBuf, String> {
  state
    .db_path
    .lock()
    .map_err(|_| "Failed to lock app state".to_string())?
    .clone()
    .ok_or_else(|| "Database is not initialized".to_string())
}

fn get_connection(state: &State<'_, AppState>) -> Result<Connection, String> {
  let db_path = get_db_path(state)?;
  db::Database::get_connection(&db_path).map_err(|e| e.to_string())
}

fn normalize_optional_text(value: Option<String>) -> Option<String> {
  value.and_then(|v| {
    let trimmed = v.trim();
    if trimmed.is_empty() {
      None
    } else {
      Some(trimmed.to_string())
    }
  })
}

fn normalize_operator_initials(value: Option<String>) -> Result<Option<String>, String> {
  let normalized = normalize_optional_text(value).map(|raw| raw.to_ascii_uppercase());
  if let Some(initials) = &normalized {
    if initials.len() > 12 {
      return Err("Operator initials must be 12 characters or fewer".to_string());
    }
    if !initials
      .chars()
      .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_')
    {
      return Err("Operator initials can only contain letters, numbers, '-' or '_'".to_string());
    }
  }
  Ok(normalized)
}

fn log_audit_event(
  conn: &Connection,
  action: &str,
  entity_type: &str,
  entity_id: &str,
  operator_initials: Option<String>,
  details: Option<String>,
) -> Result<(), String> {
  let event = AuditEvent::new(
    action.to_string(),
    entity_type.to_string(),
    entity_id.to_string(),
    operator_initials,
    normalize_optional_text(details),
  );
  db::add_audit_event(conn, &event).map_err(|e| e.to_string())
}

fn validate_positive(field: &str, value: f64) -> Result<(), String> {
  if !value.is_finite() || value <= 0.0 {
    return Err(format!("{field} must be greater than 0"));
  }
  Ok(())
}

fn validate_non_negative(field: &str, value: f64) -> Result<(), String> {
  if !value.is_finite() || value < 0.0 {
    return Err(format!("{field} cannot be negative"));
  }
  Ok(())
}

fn validate_non_negative_int(field: &str, value: i32) -> Result<(), String> {
  if value < 0 {
    return Err(format!("{field} cannot be negative"));
  }
  Ok(())
}

fn validate_percentage(field: &str, value: f64) -> Result<(), String> {
  if !value.is_finite() || !(0.0..=200.0).contains(&value) {
    return Err(format!("{field} must be between 0 and 200"));
  }
  Ok(())
}

fn validate_flask_type(flask_type: &str) -> Result<(), String> {
  match flask_type {
    "T25" | "T75" | "T150" => Ok(()),
    _ => Err("Flask type must be one of: T25, T75, T150".to_string()),
  }
}

fn validate_flask_name(flask_name: Option<&str>) -> Result<(), String> {
  if let Some(name) = flask_name {
    if name.len() > 80 {
      return Err("Flask name must be 80 characters or fewer".to_string());
    }
  }
  Ok(())
}

fn validate_medium_name(medium: Option<&str>) -> Result<(), String> {
  if let Some(name) = medium {
    if name.len() > 80 {
      return Err("Medium must be 80 characters or fewer".to_string());
    }
  }
  Ok(())
}

fn validate_plate_name(name: &str) -> Result<(), String> {
  let trimmed = name.trim();
  if trimmed.is_empty() {
    return Err("Plate name is required".to_string());
  }
  if trimmed.len() > 80 {
    return Err("Plate name must be 80 characters or fewer".to_string());
  }
  Ok(())
}

fn validate_plate_format(format: i32) -> Result<(), String> {
  match format {
    6 | 12 | 24 | 36 | 48 | 96 => Ok(()),
    _ => Err("Plate format must be one of: 6, 12, 24, 36, 48, 96".to_string()),
  }
}

fn plate_dimensions(format: i32) -> Result<(usize, usize), String> {
  validate_plate_format(format)?;
  match format {
    6 => Ok((2, 3)),
    12 => Ok((3, 4)),
    24 => Ok((4, 6)),
    36 => Ok((6, 6)),
    48 => Ok((6, 8)),
    96 => Ok((8, 12)),
    _ => Err("Unsupported plate format".to_string()),
  }
}

fn build_plate_well_keys(format: i32) -> Result<Vec<String>, String> {
  let (rows, cols) = plate_dimensions(format)?;
  let mut keys = Vec::with_capacity(rows * cols);
  for row in 0..rows {
    let row_char = ((b'A' + row as u8) as char).to_string();
    for col in 1..=cols {
      keys.push(format!("{row_char}{col}"));
    }
  }
  Ok(keys)
}

fn validate_cell_line_thresholds(
  yellow_alert_threshold: f64,
  red_alert_threshold: f64,
) -> Result<(), String> {
  validate_percentage("Yellow alert threshold", yellow_alert_threshold)?;
  validate_percentage("Red alert threshold", red_alert_threshold)?;
  if yellow_alert_threshold > red_alert_threshold {
    return Err("Yellow alert threshold cannot exceed red alert threshold".to_string());
  }
  Ok(())
}

fn ensure_unique_cell_line_name(
  conn: &Connection,
  candidate_name: &str,
  exclude_id: Option<&str>,
) -> Result<(), String> {
  let normalized = candidate_name.trim();
  let existing = db::get_cell_lines(conn).map_err(|e| e.to_string())?;
  let duplicate_exists = existing.iter().any(|line| {
    line.name.eq_ignore_ascii_case(normalized)
      && exclude_id.map(|id| line.id != id).unwrap_or(true)
  });
  if duplicate_exists {
    return Err("Cell line already exists, please name differently or edit".to_string());
  }
  Ok(())
}

/// Density recorded by the flask's most recent event. A passage newer than the
/// last measurement wins: its density is the post-split density, while the
/// measurement describes the culture before it was split.
fn current_density_for_flask(conn: &Connection, flask: &Flask) -> Result<f64, String> {
  let measurement = db::get_latest_measurement(conn, &flask.id).map_err(|e| e.to_string())?;
  let passage = db::get_latest_passage(conn, &flask.id).map_err(|e| e.to_string())?;
  Ok(crate::calculations::latest_recorded_density(
    measurement.as_ref().map(|(t, d)| (t.as_str(), *d)),
    passage.as_ref().map(|(t, d)| (t.as_str(), *d)),
    flask.initial_cell_density,
  ))
}

fn passage_flask_with_connection(
  conn: &Connection,
  flask_id: &str,
  dilution_factor: f64,
  volume: f64,
  operator_initials: Option<String>,
) -> Result<FlaskPassageHistory, String> {
  validate_positive("Dilution factor", dilution_factor)?;
  validate_positive("Volume", volume)?;

  let flask = db::get_flask_by_id(conn, flask_id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Flask not found".to_string())?;

  let source_density = current_density_for_flask(conn, &flask)?;
  let new_density = source_density / dilution_factor;
  validate_non_negative("Calculated density", new_density)?;

  let next_passage_number = flask.passage_number + 1;
  let passage = FlaskPassageHistory::new(
    flask.id.clone(),
    next_passage_number,
    dilution_factor,
    new_density,
    volume,
    operator_initials.clone(),
  );

  db::create_passage(conn, &passage).map_err(|e| e.to_string())?;

  let updated_at = Utc::now().to_rfc3339();
  db::update_flask_after_passage(
    conn,
    &flask.id,
    next_passage_number,
    volume,
    new_density,
    new_density * volume,
    &updated_at,
  )
  .map_err(|e| e.to_string())?;
  log_audit_event(
    conn,
    "create",
    "passage",
    &passage.id,
    operator_initials,
    Some(format!(
      "flaskId={} passage={} dilutionFactor={} densityAtPassage={} volume={}",
      passage.flask_id,
      passage.passage_number,
      passage.dilution_factor,
      passage.cell_density_at_passage,
      passage.volume
    )),
  )?;

  Ok(passage)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ExportRow {
  record_type: String,
  id: String,
  name: Option<String>,
  flask_type: Option<String>,
  plate_format: Option<i32>,
  well_key: Option<String>,
  incubator_id: Option<String>,
  incubator_name: Option<String>,
  cell_line_id: Option<String>,
  cell_line_name: Option<String>,
  flask_id: Option<String>,
  passage_number: Option<i32>,
  timestamp: Option<String>,
  measured_cell_density: Option<f64>,
  dilution_factor: Option<f64>,
  cell_density_at_passage: Option<f64>,
  volume: Option<f64>,
  temperature: Option<f64>,
  operator_initials: Option<String>,
  notes: Option<String>,
  created_at: Option<String>,
  updated_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BackupPayload {
  pub version: String,
  pub exported_at: String,
  pub incubators: Vec<Incubator>,
  pub cell_lines: Vec<CellLine>,
  pub flasks: Vec<Flask>,
  pub plates: Vec<Plate>,
  pub measurements: Vec<FlaskMeasurement>,
  pub passages: Vec<FlaskPassageHistory>,
  pub plate_wells: Vec<PlateWell>,
  pub audit_events: Vec<AuditEvent>,
}

#[tauri::command]
pub fn create_incubator(
  state: State<'_, AppState>,
  name: String,
  temperature: f64,
  description: Option<String>,
) -> Result<Incubator, String> {
  if name.trim().is_empty() {
    return Err("Incubator name is required".to_string());
  }
  if !temperature.is_finite() || !(0.0..=60.0).contains(&temperature) {
    return Err("Temperature must be between 0 and 60°C".to_string());
  }

  let incubator = Incubator::new(name.trim().to_string(), temperature, normalize_optional_text(description));
  let conn = get_connection(&state)?;
  db::create_incubator(&conn, &incubator).map_err(|e| e.to_string())?;
  log_audit_event(
    &conn,
    "create",
    "incubator",
    &incubator.id,
    None,
    Some(format!(
      "name={} temperature={} descriptionPresent={}",
      incubator.name,
      incubator.temperature,
      incubator.description.is_some()
    )),
  )?;
  Ok(incubator)
}

#[tauri::command]
pub fn get_incubators(state: State<'_, AppState>) -> Result<Vec<Incubator>, String> {
  let conn = get_connection(&state)?;
  db::get_incubators(&conn).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn delete_incubator(state: State<'_, AppState>, id: String) -> Result<(), String> {
  if id.trim().is_empty() {
    return Err("Incubator id is required".to_string());
  }
  let conn = get_connection(&state)?;
  let incubator = db::get_incubator_by_id(&conn, &id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Incubator not found".to_string())?;
  db::delete_incubator(&conn, &id).map_err(|e| e.to_string())
    ?;
  log_audit_event(
    &conn,
    "delete",
    "incubator",
    &id,
    None,
    Some(format!("name={}", incubator.name)),
  )?;
  Ok(())
}

#[tauri::command]
pub fn update_incubator(
  state: State<'_, AppState>,
  id: String,
  name: String,
  temperature: f64,
  description: Option<String>,
) -> Result<Incubator, String> {
  if id.trim().is_empty() {
    return Err("Incubator id is required".to_string());
  }
  if name.trim().is_empty() {
    return Err("Incubator name is required".to_string());
  }
  if !temperature.is_finite() || !(0.0..=60.0).contains(&temperature) {
    return Err("Temperature must be between 0 and 60°C".to_string());
  }

  let conn = get_connection(&state)?;
  db::update_incubator(&conn, &id, name.trim(), temperature, normalize_optional_text(description))
    .map_err(|e| e.to_string())?;

  let updated = db::get_incubator_by_id(&conn, &id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Incubator not found after update".to_string())?;
  log_audit_event(
    &conn,
    "update",
    "incubator",
    &id,
    None,
    Some(format!(
      "name={} temperature={} descriptionPresent={}",
      updated.name,
      updated.temperature,
      updated.description.is_some()
    )),
  )?;
  Ok(updated)
}

#[tauri::command]
// Tauri commands take their arguments flat from the frontend's invoke call.
#[allow(clippy::too_many_arguments)]
pub fn create_flask(
  state: State<'_, AppState>,
  incubator_id: String,
  cell_line_id: String,
  flask_name: Option<String>,
  flask_type: String,
  medium: Option<String>,
  volume: f64,
  passage_number: i32,
  initial_cell_density: f64,
  initial_cell_count: f64,
) -> Result<Flask, String> {
  if incubator_id.trim().is_empty() || cell_line_id.trim().is_empty() {
    return Err("Incubator id and cell line id are required".to_string());
  }
  validate_positive("Volume", volume)?;
  validate_non_negative_int("Passage number", passage_number)?;
  validate_non_negative("Initial cell density", initial_cell_density)?;
  validate_non_negative("Initial cell count", initial_cell_count)?;
  let normalized_flask_name = normalize_optional_text(flask_name);
  let normalized_medium = normalize_optional_text(medium);
  validate_flask_name(normalized_flask_name.as_deref())?;
  validate_medium_name(normalized_medium.as_deref())?;
  validate_flask_type(flask_type.trim())?;

  let conn = get_connection(&state)?;
  if db::get_incubator_by_id(&conn, &incubator_id)
    .map_err(|e| e.to_string())?
    .is_none()
  {
    return Err("Incubator not found".to_string());
  }
  if db::get_cell_line_by_id(&conn, &cell_line_id)
    .map_err(|e| e.to_string())?
    .is_none()
  {
    return Err("Cell line not found".to_string());
  }

  let flask = Flask::new(
    incubator_id,
    cell_line_id,
    normalized_flask_name,
    flask_type.trim().to_string(),
    normalized_medium,
    passage_number,
    volume,
    initial_cell_density,
    initial_cell_count,
  );
  db::create_flask(&conn, &flask).map_err(|e| e.to_string())?;
  log_audit_event(
    &conn,
    "create",
    "flask",
    &flask.id,
    None,
    Some(format!(
      "incubatorId={} cellLineId={} flaskType={} medium={} passage={} volume={} initialDensity={} initialCount={} hasName={}",
      flask.incubator_id,
      flask.cell_line_id,
      flask.flask_type,
      flask.medium.clone().unwrap_or_default(),
      flask.passage_number,
      flask.volume,
      flask.initial_cell_density,
      flask.initial_cell_count,
      flask.flask_name.is_some()
    )),
  )?;
  Ok(flask)
}

#[tauri::command]
pub fn get_flasks(
  state: State<'_, AppState>,
  incubator_id: String,
) -> Result<Vec<Flask>, String> {
  if incubator_id.trim().is_empty() {
    return Err("Incubator id is required".to_string());
  }
  let conn = get_connection(&state)?;
  db::get_flasks(&conn, &incubator_id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn delete_flask(state: State<'_, AppState>, id: String) -> Result<(), String> {
  if id.trim().is_empty() {
    return Err("Flask id is required".to_string());
  }
  let conn = get_connection(&state)?;
  let existing = db::get_flask_by_id(&conn, &id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Flask not found".to_string())?;
  db::delete_flask(&conn, &id).map_err(|e| e.to_string())?;
  log_audit_event(
    &conn,
    "delete",
    "flask",
    &id,
    None,
    Some(format!(
      "incubatorId={} cellLineId={} flaskType={} passage={}",
      existing.incubator_id, existing.cell_line_id, existing.flask_type, existing.passage_number
    )),
  )?;
  Ok(())
}

#[tauri::command]
pub fn update_flask_name(
  state: State<'_, AppState>,
  id: String,
  flask_name: Option<String>,
) -> Result<Flask, String> {
  if id.trim().is_empty() {
    return Err("Flask id is required".to_string());
  }
  let normalized_name = normalize_optional_text(flask_name);
  validate_flask_name(normalized_name.as_deref())?;

  let conn = get_connection(&state)?;
  db::update_flask_name(&conn, &id, normalized_name, &Utc::now().to_rfc3339())
    .map_err(|e| e.to_string())?;

  let updated = db::get_flask_by_id(&conn, &id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Flask not found after update".to_string())?;
  log_audit_event(
    &conn,
    "update",
    "flask",
    &id,
    None,
    Some(format!("flaskName={}", updated.flask_name.clone().unwrap_or_default())),
  )?;
  Ok(updated)
}

#[tauri::command]
pub fn update_flask_medium(
  state: State<'_, AppState>,
  id: String,
  medium: Option<String>,
) -> Result<Flask, String> {
  if id.trim().is_empty() {
    return Err("Flask id is required".to_string());
  }
  let normalized_medium = normalize_optional_text(medium);
  validate_medium_name(normalized_medium.as_deref())?;

  let conn = get_connection(&state)?;
  db::update_flask_medium(&conn, &id, normalized_medium, &Utc::now().to_rfc3339())
    .map_err(|e| e.to_string())?;

  let updated = db::get_flask_by_id(&conn, &id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Flask not found after update".to_string())?;
  log_audit_event(
    &conn,
    "update",
    "flask",
    &id,
    None,
    Some(format!("medium={}", updated.medium.clone().unwrap_or_default())),
  )?;
  Ok(updated)
}

#[tauri::command]
pub fn create_plate(
  state: State<'_, AppState>,
  incubator_id: String,
  name: String,
  format: i32,
  is_mixed: bool,
  primary_cell_line_id: Option<String>,
) -> Result<Plate, String> {
  if incubator_id.trim().is_empty() {
    return Err("Incubator id is required".to_string());
  }
  validate_plate_name(&name)?;
  validate_plate_format(format)?;

  let normalized_primary_cell_line = if is_mixed {
    None
  } else {
    normalize_optional_text(primary_cell_line_id)
  };
  if !is_mixed && normalized_primary_cell_line.is_none() {
    return Err("Primary cell line is required when plate is not mixed".to_string());
  }

  let mut conn = get_connection(&state)?;
  if db::get_incubator_by_id(&conn, &incubator_id)
    .map_err(|e| e.to_string())?
    .is_none()
  {
    return Err("Incubator not found".to_string());
  }
  if let Some(cell_line_id) = &normalized_primary_cell_line {
    if db::get_cell_line_by_id(&conn, cell_line_id)
      .map_err(|e| e.to_string())?
      .is_none()
    {
      return Err("Primary cell line not found".to_string());
    }
  }

  let plate = Plate::new(
    incubator_id,
    name.trim().to_string(),
    format,
    is_mixed,
    normalized_primary_cell_line.clone(),
  );
  let well_keys = build_plate_well_keys(format)?;

  let tx = conn.transaction().map_err(|e| e.to_string())?;
  db::create_plate(&tx, &plate).map_err(|e| e.to_string())?;
  for well_key in &well_keys {
    let well = PlateWell::new(plate.id.clone(), well_key.clone(), None, None, None);
    db::create_plate_well(&tx, &well).map_err(|e| e.to_string())?;
  }
  log_audit_event(
    &tx,
    "create",
    "plate",
    &plate.id,
    None,
    Some(format!(
      "incubatorId={} name={} format={} mixed={} primaryCellLineId={} wellCount={}",
      plate.incubator_id,
      plate.name,
      plate.format,
      plate.is_mixed,
      plate.primary_cell_line_id.clone().unwrap_or_default(),
      well_keys.len()
    )),
  )?;
  tx.commit().map_err(|e| e.to_string())?;
  Ok(plate)
}

#[tauri::command]
pub fn get_plates(
  state: State<'_, AppState>,
  incubator_id: String,
) -> Result<Vec<Plate>, String> {
  if incubator_id.trim().is_empty() {
    return Err("Incubator id is required".to_string());
  }
  let conn = get_connection(&state)?;
  db::get_plates(&conn, &incubator_id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn delete_plate(state: State<'_, AppState>, id: String) -> Result<(), String> {
  if id.trim().is_empty() {
    return Err("Plate id is required".to_string());
  }
  let conn = get_connection(&state)?;
  let existing = db::get_plate_by_id(&conn, &id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Plate not found".to_string())?;
  db::delete_plate(&conn, &id).map_err(|e| e.to_string())?;
  log_audit_event(
    &conn,
    "delete",
    "plate",
    &id,
    None,
    Some(format!(
      "incubatorId={} name={} format={} mixed={}",
      existing.incubator_id, existing.name, existing.format, existing.is_mixed
    )),
  )?;
  Ok(())
}

#[tauri::command]
pub fn get_plate_wells(
  state: State<'_, AppState>,
  plate_id: String,
) -> Result<Vec<PlateWell>, String> {
  if plate_id.trim().is_empty() {
    return Err("Plate id is required".to_string());
  }
  let conn = get_connection(&state)?;
  db::get_plate_wells(&conn, &plate_id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn set_plate_wells(
  state: State<'_, AppState>,
  plate_id: String,
  well_keys: Vec<String>,
  cell_line_id: Option<String>,
  seeding_density: Option<f64>,
  notes: Option<String>,
) -> Result<Vec<PlateWell>, String> {
  if plate_id.trim().is_empty() {
    return Err("Plate id is required".to_string());
  }
  if well_keys.is_empty() {
    return Err("At least one well key is required".to_string());
  }
  if let Some(density) = seeding_density {
    validate_non_negative("Seeding density", density)?;
  }

  let normalized_notes = normalize_optional_text(notes);
  let normalized_cell_line_id = normalize_optional_text(cell_line_id);
  let mut conn = get_connection(&state)?;
  let plate = db::get_plate_by_id(&conn, &plate_id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Plate not found".to_string())?;

  if let Some(line_id) = &normalized_cell_line_id {
    if db::get_cell_line_by_id(&conn, line_id)
      .map_err(|e| e.to_string())?
      .is_none()
    {
      return Err("Cell line not found".to_string());
    }
  }

  let valid_keys: HashSet<String> = build_plate_well_keys(plate.format)?
    .into_iter()
    .collect();
  let deduped_keys: Vec<String> = well_keys
    .into_iter()
    .map(|key| key.trim().to_ascii_uppercase())
    .filter(|key| !key.is_empty())
    .collect::<HashSet<_>>()
    .into_iter()
    .collect();
  if deduped_keys.is_empty() {
    return Err("At least one valid well key is required".to_string());
  }
  for well_key in &deduped_keys {
    if !valid_keys.contains(well_key) {
      return Err(format!("Invalid well key for this plate format: {well_key}"));
    }
  }

  let updated_at = Utc::now().to_rfc3339();
  let tx = conn.transaction().map_err(|e| e.to_string())?;
  for well_key in &deduped_keys {
    db::upsert_plate_well_assignment(
      &tx,
      &plate_id,
      well_key,
      normalized_cell_line_id.clone(),
      seeding_density,
      normalized_notes.clone(),
      &updated_at,
    )
    .map_err(|e| e.to_string())?;
  }
  db::touch_plate_updated_at(&tx, &plate_id, &updated_at).map_err(|e| e.to_string())?;
  log_audit_event(
    &tx,
    "update",
    "plate_layout",
    &plate_id,
    None,
    Some(format!(
      "wellCount={} cellLineId={} seedingDensity={} notesPresent={}",
      deduped_keys.len(),
      normalized_cell_line_id.clone().unwrap_or_default(),
      seeding_density
        .map(|value| value.to_string())
        .unwrap_or_default(),
      normalized_notes.is_some()
    )),
  )?;
  tx.commit().map_err(|e| e.to_string())?;

  db::get_plate_wells(&conn, &plate_id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn create_cell_line(
  state: State<'_, AppState>,
  name: String,
  doubling_time: f64,
  max_density: f64,
  yellow_alert_threshold: f64,
  red_alert_threshold: f64,
) -> Result<CellLine, String> {
  if name.trim().is_empty() {
    return Err("Cell line name is required".to_string());
  }
  validate_positive("Doubling time", doubling_time)?;
  validate_positive("Max density", max_density)?;
  validate_cell_line_thresholds(yellow_alert_threshold, red_alert_threshold)?;
  let normalized_name = name.trim().to_string();

  let conn = get_connection(&state)?;
  ensure_unique_cell_line_name(&conn, &normalized_name, None)?;
  let cell_line = CellLine::new(
    normalized_name,
    doubling_time,
    max_density,
    yellow_alert_threshold,
    red_alert_threshold,
  );
  db::create_cell_line(&conn, &cell_line).map_err(|e| e.to_string())?;
  log_audit_event(
    &conn,
    "create",
    "cell_line",
    &cell_line.id,
    None,
    Some(format!(
      "name={} doublingTime={} maxDensity={} yellow={} red={}",
      cell_line.name,
      cell_line.doubling_time,
      cell_line.max_density,
      cell_line.yellow_alert_threshold,
      cell_line.red_alert_threshold
    )),
  )?;
  Ok(cell_line)
}

#[tauri::command]
pub fn get_cell_lines(state: State<'_, AppState>) -> Result<Vec<CellLine>, String> {
  let conn = get_connection(&state)?;
  db::get_cell_lines(&conn).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn delete_cell_line(state: State<'_, AppState>, id: String) -> Result<(), String> {
  if id.trim().is_empty() {
    return Err("Cell line id is required".to_string());
  }
  let conn = get_connection(&state)?;
  let existing = db::get_cell_line_by_id(&conn, &id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Cell line not found".to_string())?;
  db::delete_cell_line(&conn, &id).map_err(|e| e.to_string())?;
  log_audit_event(
    &conn,
    "delete",
    "cell_line",
    &id,
    None,
    Some(format!("name={}", existing.name)),
  )?;
  Ok(())
}

#[tauri::command]
pub fn update_cell_line(
  state: State<'_, AppState>,
  id: String,
  name: String,
  doubling_time: f64,
  max_density: f64,
  yellow_alert_threshold: f64,
  red_alert_threshold: f64,
) -> Result<CellLine, String> {
  if id.trim().is_empty() {
    return Err("Cell line id is required".to_string());
  }
  if name.trim().is_empty() {
    return Err("Cell line name is required".to_string());
  }
  validate_positive("Doubling time", doubling_time)?;
  validate_positive("Max density", max_density)?;
  validate_cell_line_thresholds(yellow_alert_threshold, red_alert_threshold)?;
  let normalized_name = name.trim().to_string();

  let conn = get_connection(&state)?;
  ensure_unique_cell_line_name(&conn, &normalized_name, Some(&id))?;
  db::update_cell_line(
    &conn,
    &id,
    &normalized_name,
    doubling_time,
    max_density,
    yellow_alert_threshold,
    red_alert_threshold,
  )
  .map_err(|e| e.to_string())?;

  let updated = db::get_cell_line_by_id(&conn, &id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Cell line not found after update".to_string())?;
  log_audit_event(
    &conn,
    "update",
    "cell_line",
    &id,
    None,
    Some(format!(
      "name={} doublingTime={} maxDensity={} yellow={} red={}",
      updated.name,
      updated.doubling_time,
      updated.max_density,
      updated.yellow_alert_threshold,
      updated.red_alert_threshold
    )),
  )?;
  Ok(updated)
}

#[tauri::command]
pub fn add_measurement(
  state: State<'_, AppState>,
  flask_id: String,
  measured_cell_density: f64,
  volume: f64,
  operator_initials: Option<String>,
  notes: Option<String>,
) -> Result<FlaskMeasurement, String> {
  if flask_id.trim().is_empty() {
    return Err("Flask id is required".to_string());
  }
  validate_non_negative("Measured cell density", measured_cell_density)?;
  validate_positive("Volume", volume)?;

  let conn = get_connection(&state)?;
  if db::get_flask_by_id(&conn, &flask_id)
    .map_err(|e| e.to_string())?
    .is_none()
  {
    return Err("Flask not found".to_string());
  }

  let normalized_operator = normalize_operator_initials(operator_initials)?;
  let measurement = FlaskMeasurement::new(
    flask_id,
    measured_cell_density,
    volume,
    normalized_operator.clone(),
    normalize_optional_text(notes),
  );
  db::add_measurement(&conn, &measurement).map_err(|e| e.to_string())?;
  db::touch_flask_updated_at(&conn, &measurement.flask_id, &Utc::now().to_rfc3339())
    .map_err(|e| e.to_string())?;
  log_audit_event(
    &conn,
    "create",
    "measurement",
    &measurement.id,
    normalized_operator,
    Some(format!(
      "flaskId={} density={} volume={} notesPresent={}",
      measurement.flask_id,
      measurement.measured_cell_density,
      measurement.volume,
      measurement.notes.is_some()
    )),
  )?;
  Ok(measurement)
}

#[tauri::command]
pub fn get_measurements(
  state: State<'_, AppState>,
  flask_id: String,
) -> Result<Vec<FlaskMeasurement>, String> {
  if flask_id.trim().is_empty() {
    return Err("Flask id is required".to_string());
  }
  let conn = get_connection(&state)?;
  db::get_measurements(&conn, &flask_id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn edit_measurement(
  state: State<'_, AppState>,
  id: String,
  measured_cell_density: f64,
  volume: f64,
  operator_initials: Option<String>,
  notes: Option<String>,
) -> Result<FlaskMeasurement, String> {
  if id.trim().is_empty() {
    return Err("Measurement id is required".to_string());
  }
  validate_non_negative("Measured cell density", measured_cell_density)?;
  validate_positive("Volume", volume)?;

  let conn = get_connection(&state)?;
  let existing = db::get_measurement_by_id(&conn, &id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Measurement not found".to_string())?;
  let normalized_operator = normalize_operator_initials(operator_initials)?;
  let normalized_notes = normalize_optional_text(notes);

  db::update_measurement(
    &conn,
    &id,
    measured_cell_density,
    volume,
    normalized_operator.clone(),
    normalized_notes.clone(),
  )
  .map_err(|e| e.to_string())?;
  db::touch_flask_updated_at(&conn, &existing.flask_id, &Utc::now().to_rfc3339())
    .map_err(|e| e.to_string())?;
  log_audit_event(
    &conn,
    "update",
    "measurement",
    &id,
    normalized_operator.clone(),
    Some(format!(
      "flaskId={} density={} volume={} notesPresent={}",
      existing.flask_id,
      measured_cell_density,
      volume,
      normalized_notes.is_some()
    )),
  )?;

  Ok(FlaskMeasurement {
    id: existing.id,
    flask_id: existing.flask_id,
    timestamp: existing.timestamp,
    measured_cell_density,
    volume,
    operator_initials: normalized_operator,
    notes: normalized_notes,
  })
}

#[tauri::command]
pub fn delete_measurement(state: State<'_, AppState>, id: String) -> Result<(), String> {
  if id.trim().is_empty() {
    return Err("Measurement id is required".to_string());
  }
  let conn = get_connection(&state)?;
  let existing = db::get_measurement_by_id(&conn, &id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Measurement not found".to_string())?;
  db::delete_measurement(&conn, &id).map_err(|e| e.to_string())?;
  db::touch_flask_updated_at(&conn, &existing.flask_id, &Utc::now().to_rfc3339())
    .map_err(|e| e.to_string())?;
  log_audit_event(
    &conn,
    "delete",
    "measurement",
    &id,
    existing.operator_initials.clone(),
    Some(format!(
      "flaskId={} density={} volume={} notesPresent={}",
      existing.flask_id,
      existing.measured_cell_density,
      existing.volume,
      existing.notes.is_some()
    )),
  )?;
  Ok(())
}

#[tauri::command]
pub fn passage_flask(
  state: State<'_, AppState>,
  flask_id: String,
  dilution_factor: f64,
  volume: f64,
  operator_initials: Option<String>,
) -> Result<FlaskPassageHistory, String> {
  if flask_id.trim().is_empty() {
    return Err("Flask id is required".to_string());
  }
  let normalized_operator = normalize_operator_initials(operator_initials)?;
  let conn = get_connection(&state)?;
  passage_flask_with_connection(&conn, &flask_id, dilution_factor, volume, normalized_operator)
}

#[tauri::command]
pub fn get_passage_history(
  state: State<'_, AppState>,
  flask_id: String,
) -> Result<Vec<FlaskPassageHistory>, String> {
  if flask_id.trim().is_empty() {
    return Err("Flask id is required".to_string());
  }
  let conn = get_connection(&state)?;
  db::get_passage_history(&conn, &flask_id).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn edit_passage(
  state: State<'_, AppState>,
  id: String,
  dilution_factor: f64,
  volume: f64,
  operator_initials: Option<String>,
) -> Result<FlaskPassageHistory, String> {
  if id.trim().is_empty() {
    return Err("Passage id is required".to_string());
  }
  validate_positive("Dilution factor", dilution_factor)?;
  validate_positive("Volume", volume)?;

  let normalized_operator = normalize_operator_initials(operator_initials)?;
  let conn = get_connection(&state)?;
  let existing = db::get_passage_by_id(&conn, &id)
    .map_err(|e| e.to_string())?
    .ok_or_else(|| "Passage not found".to_string())?;

  let source_density = existing.cell_density_at_passage * existing.dilution_factor;
  let new_density = source_density / dilution_factor;

  db::update_passage(
    &conn,
    &id,
    dilution_factor,
    new_density,
    volume,
    normalized_operator.clone(),
  )
  .map_err(|e| e.to_string())?;

  // Keep flask snapshot aligned when the latest passage is edited.
  if let Some(latest) = db::get_latest_passage_for_flask(&conn, &existing.flask_id).map_err(|e| e.to_string())? {
    if latest.id == id {
      let updated_at = Utc::now().to_rfc3339();
      db::update_flask_after_passage(
        &conn,
        &existing.flask_id,
        existing.passage_number,
        volume,
        new_density,
        new_density * volume,
        &updated_at,
      )
      .map_err(|e| e.to_string())?;
    } else {
      db::touch_flask_updated_at(&conn, &existing.flask_id, &Utc::now().to_rfc3339())
        .map_err(|e| e.to_string())?;
    }
  }
  log_audit_event(
    &conn,
    "update",
    "passage",
    &id,
    normalized_operator.clone(),
    Some(format!(
      "flaskId={} passage={} dilutionFactor={} densityAtPassage={} volume={}",
      existing.flask_id, existing.passage_number, dilution_factor, new_density, volume
    )),
  )?;

  Ok(FlaskPassageHistory {
    id: existing.id,
    flask_id: existing.flask_id,
    passage_number: existing.passage_number,
    timestamp: existing.timestamp,
    dilution_factor,
    cell_density_at_passage: new_density,
    volume,
    operator_initials: normalized_operator,
  })
}

#[tauri::command]
pub fn batch_passage_flasks(
  state: State<'_, AppState>,
  flask_ids: Vec<String>,
  dilution_factor: f64,
  volume: f64,
  operator_initials: Option<String>,
) -> Result<Vec<FlaskPassageHistory>, String> {
  if flask_ids.is_empty() {
    return Err("At least one flask id is required".to_string());
  }

  let normalized_operator = normalize_operator_initials(operator_initials)?;
  let mut conn = get_connection(&state)?;
  let tx = conn.transaction().map_err(|e| e.to_string())?;
  let mut results = Vec::with_capacity(flask_ids.len());

  for raw_flask_id in flask_ids {
    let flask_id = raw_flask_id.trim();
    if flask_id.is_empty() {
      return Err("Flask ids cannot be blank".to_string());
    }
    let passage = passage_flask_with_connection(
      &tx,
      flask_id,
      dilution_factor,
      volume,
      normalized_operator.clone(),
    )?;
    results.push(passage);
  }

  tx.commit().map_err(|e| e.to_string())?;
  Ok(results)
}

fn build_backup_payload(conn: &Connection) -> Result<BackupPayload, String> {
  Ok(BackupPayload {
    version: "1".to_string(),
    exported_at: Utc::now().to_rfc3339(),
    incubators: db::get_incubators(conn).map_err(|e| e.to_string())?,
    cell_lines: db::get_cell_lines(conn).map_err(|e| e.to_string())?,
    flasks: db::get_all_flasks(conn).map_err(|e| e.to_string())?,
    plates: db::get_all_plates(conn).map_err(|e| e.to_string())?,
    measurements: db::get_all_measurements(conn).map_err(|e| e.to_string())?,
    passages: db::get_all_passages(conn).map_err(|e| e.to_string())?,
    plate_wells: db::get_all_plate_wells(conn).map_err(|e| e.to_string())?,
    audit_events: db::get_audit_events(conn).map_err(|e| e.to_string())?,
  })
}

#[tauri::command]
pub fn get_audit_events(state: State<'_, AppState>) -> Result<Vec<AuditEvent>, String> {
  let conn = get_connection(&state)?;
  db::get_audit_events(&conn).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn verify_audit_chain(state: State<'_, AppState>) -> Result<db::AuditChainReport, String> {
  let conn = get_connection(&state)?;
  db::verify_audit_chain(&conn).map_err(|e| e.to_string())
}

#[tauri::command]
#[allow(deprecated)]
pub fn open_external_url(app: AppHandle, url: String) -> Result<(), String> {
  let normalized = url.trim();
  if normalized.is_empty() {
    return Err("URL is required".to_string());
  }
  if !(normalized.starts_with("https://") || normalized.starts_with("http://")) {
    return Err("Only HTTP(S) URLs are allowed".to_string());
  }
  if normalized.len() > 2048 {
    return Err("URL is too long".to_string());
  }
  app
    .shell()
    .open(normalized.to_string(), None)
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn export_backup(state: State<'_, AppState>) -> Result<BackupPayload, String> {
  let conn = get_connection(&state)?;
  build_backup_payload(&conn)
}

#[tauri::command]
pub fn import_backup(
  state: State<'_, AppState>,
  payload: BackupPayload,
  replace_existing: Option<bool>,
) -> Result<(), String> {
  let should_replace = replace_existing.unwrap_or(true);
  if !should_replace {
    return Err("Merge restore is not supported. Use replaceExisting=true.".to_string());
  }

  let db_path = get_db_path(&state)?;
  let mut conn = get_connection(&state)?;
  restore_backup_with_connection(&mut conn, &db_path, &payload)
}

fn restore_backup_with_connection(
  conn: &mut Connection,
  db_path: &std::path::Path,
  payload: &BackupPayload,
) -> Result<(), String> {
  // Reject a bad backup before anything is cleared.
  validate_backup_payload(payload)?;

  // Keep a copy of the current data, so a restore can be undone by hand.
  let snapshot = db::Database::snapshot(conn, db_path, "pre-restore")
    .map_err(|e| format!("Could not back up the current data before restoring: {e}"))?;
  let snapshot_name = snapshot
    .file_name()
    .map(|n| n.to_string_lossy().to_string())
    .unwrap_or_default();

  let tx = conn.transaction().map_err(|e| e.to_string())?;

  let audit_before = db::verify_audit_chain(&tx).map_err(|e| e.to_string())?;

  // Operational data is replaced; the audit trail is kept and extended.
  db::clear_all_data(&tx).map_err(|e| e.to_string())?;

  insert_backup_records(&tx, payload)?;

  log_audit_event(
    &tx,
    "import",
    "backup",
    "system",
    None,
    Some(format!(
      "version={} incubators={} cellLines={} flasks={} plates={} measurements={} passages={} plateWells={} auditEvents={} auditHeadBeforeImport={} auditChainValidBeforeImport={} preRestoreSnapshot={}",
      payload.version,
      payload.incubators.len(),
      payload.cell_lines.len(),
      payload.flasks.len(),
      payload.plates.len(),
      payload.measurements.len(),
      payload.passages.len(),
      payload.plate_wells.len(),
      payload.audit_events.len(),
      audit_before.head_hash,
      audit_before.valid,
      snapshot_name
    )),
  )?;

  tx.commit().map_err(|e| e.to_string())?;
  Ok(())
}


/// Applies the same rules the create commands enforce to every record in a
/// backup, so a restore cannot bring in values the app would never accept
/// (zero doubling time, negative densities, unknown flask types, ...).
/// Errors name the record, for example `cellLines[2] (id abc): Doubling time
/// must be greater than 0`.
fn validate_backup_payload(payload: &BackupPayload) -> Result<(), String> {
  fn at<T>(collection: &str, index: usize, id: &str, result: Result<T, String>) -> Result<T, String> {
    result.map_err(|e| format!("Backup rejected: {collection}[{index}] (id {id}): {e}"))
  }
  fn required(field: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
      return Err(format!("{field} is required"));
    }
    Ok(())
  }

  if payload.version != "1" {
    return Err(format!("Backup rejected: unsupported backup version {:?}", payload.version));
  }

  for (i, r) in payload.incubators.iter().enumerate() {
    at("incubators", i, &r.id, (|| {
      required("Incubator id", &r.id)?;
      required("Incubator name", &r.name)?;
      if !r.temperature.is_finite() || !(0.0..=60.0).contains(&r.temperature) {
        return Err("Temperature must be between 0 and 60°C".to_string());
      }
      Ok(())
    })())?;
  }
  for (i, r) in payload.cell_lines.iter().enumerate() {
    at("cellLines", i, &r.id, (|| {
      required("Cell line id", &r.id)?;
      required("Cell line name", &r.name)?;
      validate_positive("Doubling time", r.doubling_time)?;
      validate_positive("Max density", r.max_density)?;
      validate_cell_line_thresholds(r.yellow_alert_threshold, r.red_alert_threshold)
    })())?;
  }
  for (i, r) in payload.flasks.iter().enumerate() {
    at("flasks", i, &r.id, (|| {
      required("Flask id", &r.id)?;
      validate_flask_type(r.flask_type.trim())?;
      validate_flask_name(r.flask_name.as_deref())?;
      validate_medium_name(r.medium.as_deref())?;
      validate_non_negative_int("Passage number", r.passage_number)?;
      validate_positive("Volume", r.volume)?;
      validate_non_negative("Initial cell density", r.initial_cell_density)?;
      validate_non_negative("Initial cell count", r.initial_cell_count)
    })())?;
  }
  let mut plate_formats = HashMap::new();
  for (i, r) in payload.plates.iter().enumerate() {
    at("plates", i, &r.id, (|| {
      required("Plate id", &r.id)?;
      validate_plate_name(&r.name)?;
      validate_plate_format(r.format)
    })())?;
    plate_formats.insert(r.id.as_str(), r.format);
  }
  for (i, r) in payload.measurements.iter().enumerate() {
    at("measurements", i, &r.id, (|| {
      required("Measurement id", &r.id)?;
      validate_non_negative("Measured cell density", r.measured_cell_density)?;
      validate_positive("Volume", r.volume)
    })())?;
  }
  for (i, r) in payload.passages.iter().enumerate() {
    at("passages", i, &r.id, (|| {
      required("Passage id", &r.id)?;
      validate_non_negative_int("Passage number", r.passage_number)?;
      validate_positive("Dilution factor", r.dilution_factor)?;
      validate_non_negative("Cell density at passage", r.cell_density_at_passage)?;
      validate_positive("Volume", r.volume)
    })())?;
  }
  for (i, r) in payload.plate_wells.iter().enumerate() {
    at("plateWells", i, &r.id, (|| {
      required("Plate well id", &r.id)?;
      if let Some(density) = r.seeding_density {
        validate_non_negative("Seeding density", density)?;
      }
      if let Some(format) = plate_formats.get(r.plate_id.as_str()) {
        if !build_plate_well_keys(*format)?.contains(&r.well_key) {
          return Err(format!("Well {} does not exist on a {format}-well plate", r.well_key));
        }
      }
      Ok(())
    })())?;
  }
  Ok(())
}

fn insert_backup_records(conn: &Connection, payload: &BackupPayload) -> Result<(), String> {
  for incubator in &payload.incubators {
    db::create_incubator(conn, incubator).map_err(|e| e.to_string())?;
  }
  for cell_line in &payload.cell_lines {
    db::create_cell_line(conn, cell_line).map_err(|e| e.to_string())?;
  }
  for flask in &payload.flasks {
    db::create_flask(conn, flask).map_err(|e| e.to_string())?;
  }
  for plate in &payload.plates {
    db::create_plate(conn, plate).map_err(|e| e.to_string())?;
  }
  for measurement in &payload.measurements {
    db::add_measurement(conn, measurement).map_err(|e| e.to_string())?;
  }
  for passage in &payload.passages {
    db::create_passage(conn, passage).map_err(|e| e.to_string())?;
  }
  for well in &payload.plate_wells {
    db::create_plate_well(conn, well).map_err(|e| e.to_string())?;
  }
  append_backup_audit_events(conn, payload)?;

  Ok(())
}

/// Appends a backup's audit events to the live chain, skipping any already
/// recorded. Returns (appended, skipped). Existing history is never replaced.
fn append_backup_audit_events(conn: &Connection, payload: &BackupPayload) -> Result<(usize, usize), String> {
  let mut appended = 0;
  let mut skipped = 0;
  for event in &payload.audit_events {
    if db::audit_event_exists(conn, &event.id).map_err(|e| e.to_string())? {
      skipped += 1;
    } else {
      db::add_audit_event(conn, event).map_err(|e| e.to_string())?;
      appended += 1;
    }
  }
  Ok((appended, skipped))
}

fn migration_content(payload: &BackupPayload) -> Result<serde_json::Value, String> {
  let mut value = serde_json::to_value(payload).map_err(|e| e.to_string())?;
  let object = value.as_object_mut().ok_or("Invalid backup payload")?;
  object.remove("exportedAt");
  for value in object.values_mut() {
    if let Some(records) = value.as_array_mut() {
      records.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    }
  }
  Ok(value)
}

fn migrate_legacy_with_connection(conn: &mut Connection, payload: &BackupPayload) -> Result<(), String> {
  if payload.version != "1" {
    return Err("Unsupported legacy backup version".to_string());
  }
  // Acquire the write lock before checking emptiness. Another window cannot
  // insert records between the check and this migration's writes.
  let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
    .map_err(|e| e.to_string())?;
  let existing = build_backup_payload(&tx)?;
  let existing_content = migration_content(&existing)?;
  let collections = existing_content.as_object().ok_or("Invalid backup payload")?;
  if collections
    .values()
    .any(|value| value.as_array().is_some_and(|records| !records.is_empty())) {
    return Err("Desktop database contains records; migration will not replace or merge them.".to_string());
  }
  insert_backup_records(&tx, payload)?;
  let readback = build_backup_payload(&tx)?;
  if migration_content(payload)? != migration_content(&readback)? {
    return Err("Migration readback differs from the source; all writes were rolled back.".to_string());
  }
  tx.commit().map_err(|e| e.to_string())?;
  Ok(())
}

#[tauri::command]
pub fn migrate_legacy_backup(state: State<'_, AppState>, payload: BackupPayload) -> Result<(), String> {
  let mut conn = get_connection(&state)?;
  migrate_legacy_with_connection(&mut conn, &payload)
}

#[tauri::command]
pub fn export_to_csv(state: State<'_, AppState>) -> Result<String, String> {
  let conn = get_connection(&state)?;

  let incubators = db::get_incubators(&conn).map_err(|e| e.to_string())?;
  let cell_lines = db::get_cell_lines(&conn).map_err(|e| e.to_string())?;
  let flasks = db::get_all_flasks(&conn).map_err(|e| e.to_string())?;
  let plates = db::get_all_plates(&conn).map_err(|e| e.to_string())?;
  let measurements = db::get_all_measurements(&conn).map_err(|e| e.to_string())?;
  let passages = db::get_all_passages(&conn).map_err(|e| e.to_string())?;
  let plate_wells = db::get_all_plate_wells(&conn).map_err(|e| e.to_string())?;

  let incubator_names: HashMap<String, String> = incubators
    .iter()
    .map(|inc| (inc.id.clone(), inc.name.clone()))
    .collect();
  let cell_line_names: HashMap<String, String> = cell_lines
    .iter()
    .map(|line| (line.id.clone(), line.name.clone()))
    .collect();
  let flask_lookup: HashMap<String, Flask> = flasks
    .iter()
    .cloned()
    .map(|flask| (flask.id.clone(), flask))
    .collect();
  let plate_lookup: HashMap<String, Plate> = plates
    .iter()
    .cloned()
    .map(|plate| (plate.id.clone(), plate))
    .collect();

  let mut writer = Writer::from_writer(vec![]);

  for incubator in incubators {
    writer
      .serialize(ExportRow {
        record_type: "incubator".to_string(),
        id: incubator.id,
        name: Some(incubator.name),
        flask_type: None,
        plate_format: None,
        well_key: None,
        incubator_id: None,
        incubator_name: None,
        cell_line_id: None,
        cell_line_name: None,
        flask_id: None,
        passage_number: None,
        timestamp: None,
        measured_cell_density: None,
        dilution_factor: None,
        cell_density_at_passage: None,
        volume: None,
        temperature: Some(incubator.temperature),
        operator_initials: None,
        notes: incubator.description,
        created_at: Some(incubator.created_at),
        updated_at: None,
      })
      .map_err(|e| e.to_string())?;
  }

  for cell_line in cell_lines {
    writer
      .serialize(ExportRow {
        record_type: "cell_line".to_string(),
        id: cell_line.id,
        name: Some(cell_line.name),
        flask_type: None,
        plate_format: None,
        well_key: None,
        incubator_id: None,
        incubator_name: None,
        cell_line_id: None,
        cell_line_name: None,
        flask_id: None,
        passage_number: None,
        timestamp: None,
        measured_cell_density: None,
        dilution_factor: None,
        cell_density_at_passage: None,
        volume: Some(cell_line.max_density),
        temperature: Some(cell_line.doubling_time),
        operator_initials: None,
        notes: Some(format!(
          "yellowAlertThreshold={} redAlertThreshold={}",
          cell_line.yellow_alert_threshold, cell_line.red_alert_threshold
        )),
        created_at: Some(cell_line.created_at),
        updated_at: None,
      })
      .map_err(|e| e.to_string())?;
  }

  for flask in &flasks {
    writer
      .serialize(ExportRow {
        record_type: "flask".to_string(),
        id: flask.id.clone(),
        name: flask.flask_name.clone(),
        flask_type: Some(flask.flask_type.clone()),
        plate_format: None,
        well_key: None,
        incubator_id: Some(flask.incubator_id.clone()),
        incubator_name: incubator_names.get(&flask.incubator_id).cloned(),
        cell_line_id: Some(flask.cell_line_id.clone()),
        cell_line_name: cell_line_names.get(&flask.cell_line_id).cloned(),
        flask_id: Some(flask.id.clone()),
        passage_number: Some(flask.passage_number),
        timestamp: None,
        measured_cell_density: Some(flask.initial_cell_density),
        dilution_factor: None,
        cell_density_at_passage: None,
        volume: Some(flask.volume),
        temperature: None,
        operator_initials: None,
        notes: Some(format!(
          "initialCellCount={} medium={}",
          flask.initial_cell_count,
          flask.medium.clone().unwrap_or_default()
        )),
        created_at: Some(flask.created_at.clone()),
        updated_at: Some(flask.updated_at.clone()),
      })
      .map_err(|e| e.to_string())?;
  }

  for plate in &plates {
    writer
      .serialize(ExportRow {
        record_type: "plate".to_string(),
        id: plate.id.clone(),
        name: Some(plate.name.clone()),
        flask_type: None,
        plate_format: Some(plate.format),
        well_key: None,
        incubator_id: Some(plate.incubator_id.clone()),
        incubator_name: incubator_names.get(&plate.incubator_id).cloned(),
        cell_line_id: plate.primary_cell_line_id.clone(),
        cell_line_name: plate
          .primary_cell_line_id
          .as_ref()
          .and_then(|id| cell_line_names.get(id).cloned()),
        flask_id: None,
        passage_number: None,
        timestamp: None,
        measured_cell_density: None,
        dilution_factor: None,
        cell_density_at_passage: None,
        volume: None,
        temperature: None,
        operator_initials: None,
        notes: Some(format!("mixed={}", plate.is_mixed)),
        created_at: Some(plate.created_at.clone()),
        updated_at: Some(plate.updated_at.clone()),
      })
      .map_err(|e| e.to_string())?;
  }

  for measurement in measurements {
    let flask = flask_lookup.get(&measurement.flask_id);
    writer
      .serialize(ExportRow {
        record_type: "measurement".to_string(),
        id: measurement.id,
        name: None,
        flask_type: flask.map(|f| f.flask_type.clone()),
        plate_format: None,
        well_key: None,
        incubator_id: flask.map(|f| f.incubator_id.clone()),
        incubator_name: flask.and_then(|f| incubator_names.get(&f.incubator_id).cloned()),
        cell_line_id: flask.map(|f| f.cell_line_id.clone()),
        cell_line_name: flask.and_then(|f| cell_line_names.get(&f.cell_line_id).cloned()),
        flask_id: Some(measurement.flask_id),
        passage_number: None,
        timestamp: Some(measurement.timestamp),
        measured_cell_density: Some(measurement.measured_cell_density),
        dilution_factor: None,
        cell_density_at_passage: None,
        volume: Some(measurement.volume),
        temperature: None,
        operator_initials: measurement.operator_initials,
        notes: measurement.notes,
        created_at: None,
        updated_at: None,
      })
      .map_err(|e| e.to_string())?;
  }

  for passage in passages {
    let flask = flask_lookup.get(&passage.flask_id);
    writer
      .serialize(ExportRow {
        record_type: "passage".to_string(),
        id: passage.id,
        name: None,
        flask_type: flask.map(|f| f.flask_type.clone()),
        plate_format: None,
        well_key: None,
        incubator_id: flask.map(|f| f.incubator_id.clone()),
        incubator_name: flask.and_then(|f| incubator_names.get(&f.incubator_id).cloned()),
        cell_line_id: flask.map(|f| f.cell_line_id.clone()),
        cell_line_name: flask.and_then(|f| cell_line_names.get(&f.cell_line_id).cloned()),
        flask_id: Some(passage.flask_id),
        passage_number: Some(passage.passage_number),
        timestamp: Some(passage.timestamp),
        measured_cell_density: None,
        dilution_factor: Some(passage.dilution_factor),
        cell_density_at_passage: Some(passage.cell_density_at_passage),
        volume: Some(passage.volume),
        temperature: None,
        operator_initials: passage.operator_initials,
        notes: None,
        created_at: None,
        updated_at: None,
      })
      .map_err(|e| e.to_string())?;
  }

  for well in plate_wells {
    let plate = plate_lookup.get(&well.plate_id);
    writer
      .serialize(ExportRow {
        record_type: "plate_well".to_string(),
        id: well.id,
        name: None,
        flask_type: None,
        plate_format: plate.map(|entry| entry.format),
        well_key: Some(well.well_key),
        incubator_id: plate.map(|entry| entry.incubator_id.clone()),
        incubator_name: plate.and_then(|entry| incubator_names.get(&entry.incubator_id).cloned()),
        cell_line_id: well.cell_line_id.clone(),
        cell_line_name: well
          .cell_line_id
          .as_ref()
          .and_then(|id| cell_line_names.get(id).cloned()),
        flask_id: None,
        passage_number: None,
        timestamp: Some(well.updated_at),
        measured_cell_density: well.seeding_density,
        dilution_factor: None,
        cell_density_at_passage: None,
        volume: None,
        temperature: None,
        operator_initials: None,
        notes: well.notes,
        created_at: None,
        updated_at: None,
      })
      .map_err(|e| e.to_string())?;
  }

  let bytes = writer
    .into_inner()
    .map_err(|e| e.into_error().to_string())?;
  String::from_utf8(bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn normalize_optional_text_trims_and_handles_empty() {
    assert_eq!(normalize_optional_text(Some("  RPMI  ".to_string())), Some("RPMI".to_string()));
    assert_eq!(normalize_optional_text(Some("   ".to_string())), None);
    assert_eq!(normalize_optional_text(None), None);
  }

  #[test]
  fn validate_medium_name_enforces_length_limit() {
    assert!(validate_medium_name(Some("RPMI + 10% FBS")).is_ok());
    assert!(validate_medium_name(None).is_ok());

    let too_long = "a".repeat(81);
    assert!(validate_medium_name(Some(too_long.as_str())).is_err());
  }

  #[test]
  fn plate_dimensions_and_key_generation_match_expected_layouts() {
    assert_eq!(plate_dimensions(6).unwrap(), (2, 3));
    assert_eq!(plate_dimensions(12).unwrap(), (3, 4));
    assert_eq!(plate_dimensions(24).unwrap(), (4, 6));
    assert_eq!(plate_dimensions(36).unwrap(), (6, 6));
    assert_eq!(plate_dimensions(48).unwrap(), (6, 8));
    assert_eq!(plate_dimensions(96).unwrap(), (8, 12));

    let keys_24 = build_plate_well_keys(24).unwrap();
    assert_eq!(keys_24.len(), 24);
    assert_eq!(keys_24.first().map(String::as_str), Some("A1"));
    assert_eq!(keys_24.last().map(String::as_str), Some("D6"));

    let keys_96 = build_plate_well_keys(96).unwrap();
    assert_eq!(keys_96.len(), 96);
    assert_eq!(keys_96.first().map(String::as_str), Some("A1"));
    assert_eq!(keys_96.last().map(String::as_str), Some("H12"));
  }

  #[test]
  fn flask_type_validation_accepts_expected_types() {
    assert!(validate_flask_type("T25").is_ok());
    assert!(validate_flask_type("T75").is_ok());
    assert!(validate_flask_type("T150").is_ok());
    assert!(validate_flask_type("T175").is_err());
  }
}

#[cfg(test)]
mod migration_tests {
  use super::*;

  fn fixture() -> BackupPayload {
    serde_json::from_value(serde_json::json!({
      "version": "1", "exportedAt": "2026-10-21T00:00:00Z",
      "incubators": [{"id":"inc", "name":"Lab", "temperature":37.0, "createdAt":"2026-10-21"}],
      "cellLines": [{"id":"line", "name":"Cells", "doublingTime":24.0, "maxDensity":1000000.0, "yellowAlertThreshold":80.0, "redAlertThreshold":100.0, "createdAt":"2026-10-21"}],
      "flasks": [{"id":"flask", "incubatorId":"inc", "cellLineId":"line", "flaskType":"T25", "passageNumber":2, "volume":10.0, "initialCellDensity":100.0, "initialCellCount":1000.0, "createdAt":"2026-10-21", "updatedAt":"2026-10-21"}],
      "plates": [{"id":"plate", "incubatorId":"inc", "name":"Plate", "format":6, "isMixed":false, "primaryCellLineId":"line", "createdAt":"2026-10-21", "updatedAt":"2026-10-21"}],
      "measurements": [{"id":"measurement", "flaskId":"flask", "timestamp":"2026-10-21", "measuredCellDensity":120.0, "volume":10.0}],
      "passages": [{"id":"passage", "flaskId":"flask", "passageNumber":2, "timestamp":"2026-10-21", "dilutionFactor":2.0, "cellDensityAtPassage":100.0, "volume":10.0}],
      "plateWells": [{"id":"well", "plateId":"plate", "wellKey":"A1", "cellLineId":"line", "seedingDensity":100.0, "updatedAt":"2026-10-21"}],
      "auditEvents": [{"id":"audit", "timestamp":"2026-10-21", "action":"create", "entityType":"flask", "entityId":"flask"}]
    })).unwrap()
  }

  #[test]
  fn migration_preserves_all_collections_and_values() {
    let mut conn = db::Database::in_memory().unwrap();
    let payload = fixture();
    migrate_legacy_with_connection(&mut conn, &payload).unwrap();
    assert_eq!(migration_content(&payload).unwrap(), migration_content(&build_backup_payload(&conn).unwrap()).unwrap());
  }

  #[test]
  fn migration_never_replaces_populated_storage() {
    let mut conn = db::Database::in_memory().unwrap();
    let payload = fixture();
    db::create_incubator(&conn, &payload.incubators[0]).unwrap();
    let before = migration_content(&build_backup_payload(&conn).unwrap()).unwrap();
    assert!(migrate_legacy_with_connection(&mut conn, &payload).unwrap_err().contains("contains records"));
    assert_eq!(before, migration_content(&build_backup_payload(&conn).unwrap()).unwrap());
  }

  #[test]
  fn late_foreign_key_failure_rolls_back_every_collection() {
    let mut conn = db::Database::in_memory().unwrap();
    let mut payload = fixture();
    payload.plate_wells[0].plate_id = "missing".to_string();
    let before = migration_content(&build_backup_payload(&conn).unwrap()).unwrap();
    assert!(migrate_legacy_with_connection(&mut conn, &payload).is_err());
    assert_eq!(before, migration_content(&build_backup_payload(&conn).unwrap()).unwrap());
  }

  #[test]
  fn unsupported_migration_version_does_not_write() {
    let mut conn = db::Database::in_memory().unwrap();
    let mut payload = fixture();
    payload.version = "99".to_string();
    assert!(migrate_legacy_with_connection(&mut conn, &payload).is_err());
    assert!(db::get_incubators(&conn).unwrap().is_empty());
  }
  #[test]
  fn verification_failure_rolls_back_trigger_modified_records() {
    let mut conn = db::Database::in_memory().unwrap();
    conn.execute_batch("CREATE TRIGGER change_import AFTER INSERT ON incubators BEGIN UPDATE incubators SET name='unexpected' WHERE id=NEW.id; END;").unwrap();
    let before = migration_content(&build_backup_payload(&conn).unwrap()).unwrap();
    assert!(migrate_legacy_with_connection(&mut conn, &fixture()).unwrap_err().contains("readback differs"));
    assert_eq!(before, migration_content(&build_backup_payload(&conn).unwrap()).unwrap());
  }

  #[test]
  fn audit_only_native_storage_is_not_treated_as_empty() {
    let mut conn = db::Database::in_memory().unwrap();
    let payload = fixture();
    db::add_audit_event(&conn, &payload.audit_events[0]).unwrap();
    assert!(migrate_legacy_with_connection(&mut conn, &payload).unwrap_err().contains("contains records"));
    assert_eq!(db::get_audit_events(&conn).unwrap().len(), 1);
    assert!(db::get_incubators(&conn).unwrap().is_empty());
  }

}

/// Contract test: the browser mock (src/lib/validation.ts) and these commands
/// must accept and reject the same inputs with the same messages. The cases
/// live in tests/fixtures/command-validation.json and are run by both sides.
/// Each arm below calls the validators the matching command runs, in the same
/// order, before it opens the database.
#[cfg(test)]
mod validation_contract_tests {
  use super::*;
  use serde_json::Value;

  fn f(args: &Value, key: &str) -> f64 {
    args[key].as_f64().unwrap_or(f64::NAN)
  }
  fn s(args: &Value, key: &str) -> String {
    args[key].as_str().unwrap_or_default().to_string()
  }
  fn opt(args: &Value, key: &str) -> Option<String> {
    args[key].as_str().map(str::to_string)
  }
  fn required(message: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
      return Err(message.to_string());
    }
    Ok(())
  }
  fn temperature(value: f64) -> Result<(), String> {
    if !value.is_finite() || !(0.0..=60.0).contains(&value) {
      return Err("Temperature must be between 0 and 60°C".to_string());
    }
    Ok(())
  }
  fn cell_line(a: &Value) -> Result<(), String> {
    required("Cell line name is required", &s(a, "name"))?;
    validate_positive("Doubling time", f(a, "doublingTime"))?;
    validate_positive("Max density", f(a, "maxDensity"))?;
    validate_cell_line_thresholds(f(a, "yellowAlertThreshold"), f(a, "redAlertThreshold"))
  }

  fn validate(command: &str, a: &Value) -> Result<(), String> {
    match command {
      "create_incubator" => {
        required("Incubator name is required", &s(a, "name"))?;
        temperature(f(a, "temperature"))
      }
      "update_incubator" => {
        required("Incubator id is required", &s(a, "id"))?;
        required("Incubator name is required", &s(a, "name"))?;
        temperature(f(a, "temperature"))
      }
      "create_cell_line" => cell_line(a),
      "update_cell_line" => {
        required("Cell line id is required", &s(a, "id"))?;
        cell_line(a)
      }
      "create_flask" => {
        if s(a, "incubatorId").trim().is_empty() || s(a, "cellLineId").trim().is_empty() {
          return Err("Incubator id and cell line id are required".to_string());
        }
        validate_positive("Volume", f(a, "volume"))?;
        validate_non_negative_int("Passage number", a["passageNumber"].as_i64().unwrap_or(-1) as i32)?;
        validate_non_negative("Initial cell density", f(a, "initialCellDensity"))?;
        validate_non_negative("Initial cell count", f(a, "initialCellCount"))?;
        validate_flask_name(normalize_optional_text(opt(a, "flaskName")).as_deref())?;
        validate_medium_name(normalize_optional_text(opt(a, "medium")).as_deref())?;
        validate_flask_type(s(a, "flaskType").trim())
      }
      "update_flask_name" => {
        required("Flask id is required", &s(a, "id"))?;
        validate_flask_name(normalize_optional_text(opt(a, "flaskName")).as_deref())
      }
      "update_flask_medium" => {
        required("Flask id is required", &s(a, "id"))?;
        validate_medium_name(normalize_optional_text(opt(a, "medium")).as_deref())
      }
      "create_plate" => {
        required("Incubator id is required", &s(a, "incubatorId"))?;
        validate_plate_name(&s(a, "name"))?;
        validate_plate_format(a["format"].as_i64().unwrap_or(0) as i32)?;
        let is_mixed = a["isMixed"].as_bool().unwrap_or(false);
        if !is_mixed && normalize_optional_text(opt(a, "primaryCellLineId")).is_none() {
          return Err("Primary cell line is required when plate is not mixed".to_string());
        }
        Ok(())
      }
      "set_plate_wells" => {
        required("Plate id is required", &s(a, "plateId"))?;
        if a["wellKeys"].as_array().is_none_or(|keys| keys.is_empty()) {
          return Err("At least one well key is required".to_string());
        }
        if let Some(density) = a["seedingDensity"].as_f64() {
          validate_non_negative("Seeding density", density)?;
        }
        Ok(())
      }
      "add_measurement" => {
        required("Flask id is required", &s(a, "flaskId"))?;
        validate_non_negative("Measured cell density", f(a, "measuredCellDensity"))?;
        validate_positive("Volume", f(a, "volume"))?;
        normalize_operator_initials(opt(a, "operatorInitials")).map(|_| ())
      }
      "edit_measurement" => {
        required("Measurement id is required", &s(a, "id"))?;
        validate_non_negative("Measured cell density", f(a, "measuredCellDensity"))?;
        validate_positive("Volume", f(a, "volume"))?;
        normalize_operator_initials(opt(a, "operatorInitials")).map(|_| ())
      }
      "passage_flask" => {
        required("Flask id is required", &s(a, "flaskId"))?;
        normalize_operator_initials(opt(a, "operatorInitials"))?;
        validate_positive("Dilution factor", f(a, "dilutionFactor"))?;
        validate_positive("Volume", f(a, "volume"))
      }
      "batch_passage_flasks" => {
        let ids = a["flaskIds"].as_array().cloned().unwrap_or_default();
        if ids.is_empty() {
          return Err("At least one flask id is required".to_string());
        }
        normalize_operator_initials(opt(a, "operatorInitials"))?;
        if ids.iter().any(|id| id.as_str().unwrap_or_default().trim().is_empty()) {
          return Err("Flask ids cannot be blank".to_string());
        }
        validate_positive("Dilution factor", f(a, "dilutionFactor"))?;
        validate_positive("Volume", f(a, "volume"))
      }
      "edit_passage" => {
        required("Passage id is required", &s(a, "id"))?;
        validate_positive("Dilution factor", f(a, "dilutionFactor"))?;
        validate_positive("Volume", f(a, "volume"))?;
        normalize_operator_initials(opt(a, "operatorInitials")).map(|_| ())
      }
      other => panic!("no contract arm for {other}"),
    }
  }

  #[test]
  fn rust_agrees_with_the_shared_cases() {
    let fixture: Value =
      serde_json::from_str(include_str!("../../tests/fixtures/command-validation.json")).unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() > 50);
    for case in cases {
      let command = case["command"].as_str().unwrap();
      let expected = case["error"].as_str();
      let actual = validate(command, &case["args"]);
      assert_eq!(actual.err().as_deref(), expected, "{command} {}", case["args"]);
    }
  }
}

#[cfg(test)]
mod restore_tests {
  use super::*;

  fn backup() -> BackupPayload {
    serde_json::from_value(serde_json::json!({
      "version": "1", "exportedAt": "2026-10-21T00:00:00Z",
      "incubators": [{"id":"inc", "name":"Lab", "temperature":37.0, "createdAt":"2026-10-21"}],
      "cellLines": [{"id":"line", "name":"Cells", "doublingTime":24.0, "maxDensity":1000000.0, "yellowAlertThreshold":80.0, "redAlertThreshold":100.0, "createdAt":"2026-10-21"}],
      "flasks": [{"id":"flask", "incubatorId":"inc", "cellLineId":"line", "flaskType":"T25", "passageNumber":2, "volume":10.0, "initialCellDensity":100.0, "initialCellCount":1000.0, "createdAt":"2026-10-21", "updatedAt":"2026-10-21"}],
      "plates": [{"id":"plate", "incubatorId":"inc", "name":"Plate", "format":6, "isMixed":false, "primaryCellLineId":"line", "createdAt":"2026-10-21", "updatedAt":"2026-10-21"}],
      "measurements": [{"id":"measurement", "flaskId":"flask", "timestamp":"2026-10-21", "measuredCellDensity":120.0, "volume":10.0}],
      "passages": [{"id":"passage", "flaskId":"flask", "passageNumber":2, "timestamp":"2026-10-21", "dilutionFactor":2.0, "cellDensityAtPassage":100.0, "volume":10.0}],
      "plateWells": [{"id":"well", "plateId":"plate", "wellKey":"A1", "cellLineId":"line", "seedingDensity":100.0, "updatedAt":"2026-10-21"}],
      "auditEvents": []
    })).unwrap()
  }

  fn live_db(dir: &std::path::Path) -> (std::path::PathBuf, Connection) {
    let path = dir.join("cell_culture.db");
    db::Database::new(&path).unwrap();
    let conn = db::Database::get_connection(&path).unwrap();
    conn.execute_batch(
      "INSERT INTO incubators VALUES ('live', 'Current incubator', 37.0, NULL, '2026-01-01T00:00:00Z');",
    )
    .unwrap();
    (path, conn)
  }

  fn incubator_names(conn: &Connection) -> Vec<String> {
    let mut st = conn.prepare("SELECT name FROM incubators ORDER BY name").unwrap();
    st.query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect()
  }

  fn snapshots(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
      .unwrap()
      .map(|e| e.unwrap().path())
      .filter(|p| p.to_string_lossy().contains(".pre-restore-"))
      .collect()
  }

  #[test]
  fn a_valid_backup_passes_validation() {
    validate_backup_payload(&backup()).unwrap();
  }

  #[test]
  fn invalid_records_are_rejected_with_their_location() {
    type Mutation = Box<dyn Fn(&mut BackupPayload)>;
    let cases: Vec<(&str, Mutation)> = vec![
      ("version", Box::new(|p| p.version = "9".into())),
      ("incubators[0]", Box::new(|p| p.incubators[0].temperature = 400.0)),
      ("cellLines[0]", Box::new(|p| p.cell_lines[0].doubling_time = 0.0)),
      ("cellLines[0]", Box::new(|p| p.cell_lines[0].yellow_alert_threshold = 150.0)),
      ("cellLines[0]", Box::new(|p| p.cell_lines[0].max_density = f64::NAN)),
      ("flasks[0]", Box::new(|p| p.flasks[0].flask_type = "T999".into())),
      ("flasks[0]", Box::new(|p| p.flasks[0].volume = -1.0)),
      ("plates[0]", Box::new(|p| p.plates[0].format = 7)),
      ("measurements[0]", Box::new(|p| p.measurements[0].measured_cell_density = -5.0)),
      ("passages[0]", Box::new(|p| p.passages[0].dilution_factor = 0.0)),
      ("plateWells[0]", Box::new(|p| p.plate_wells[0].well_key = "H12".into())),
    ];
    for (location, mutate) in cases {
      let mut payload = backup();
      mutate(&mut payload);
      let err = validate_backup_payload(&payload).unwrap_err();
      assert!(err.contains(location), "expected {location} in {err:?}");
    }
  }

  #[test]
  fn an_invalid_backup_leaves_current_data_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let (path, mut conn) = live_db(dir.path());
    let mut payload = backup();
    payload.cell_lines[0].doubling_time = 0.0;

    assert!(restore_backup_with_connection(&mut conn, &path, &payload).is_err());
    assert_eq!(incubator_names(&conn), vec!["Current incubator"]);
    assert!(snapshots(dir.path()).is_empty(), "nothing to undo, so no snapshot");
  }

  #[test]
  fn a_restore_snapshots_the_current_data_first() {
    let dir = tempfile::tempdir().unwrap();
    let (path, mut conn) = live_db(dir.path());

    restore_backup_with_connection(&mut conn, &path, &backup()).unwrap();
    assert_eq!(incubator_names(&conn), vec!["Lab"]);

    let snaps = snapshots(dir.path());
    assert_eq!(snaps.len(), 1, "{snaps:?}");
    let snapshot = Connection::open(&snaps[0]).unwrap();
    assert_eq!(incubator_names(&snapshot), vec!["Current incubator"]);

    let details: String = conn
      .query_row("SELECT details FROM audit_events WHERE action = 'import'", [], |r| r.get(0))
      .unwrap();
    let name = snaps[0].file_name().unwrap().to_string_lossy().to_string();
    assert!(details.contains(&format!("preRestoreSnapshot={name}")), "{details}");
  }
}
