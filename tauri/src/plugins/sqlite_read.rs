//! Read-only SQLite queries shared by plugin extensions.
//!
//! The rules mirror the agent session sandbox: a database is opened with
//! `SQLITE_OPEN_READ_ONLY | SQLITE_OPEN_NO_MUTEX`, `PRAGMA query_only = ON`,
//! a `busy_timeout`, and a `progress_handler` deadline. Only one `SELECT` /
//! `WITH ... SELECT` statement is accepted, so a plugin can never mutate the
//! file it was granted.
//!
//! Every entry point takes a wall-clock timeout and clamps it; row count, cell
//! size and total reply size are capped so a `SELECT *` on a huge table cannot
//! exhaust host memory.

use std::path::Path;
use std::time::{Duration, Instant};

use rusqlite::types::Value as SqlValue;
use rusqlite::{params_from_iter, Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_LIMIT: usize = 1000;
pub const MAX_LIMIT: usize = 5000;
pub const DEFAULT_TIMEOUT_MS: u64 = 5000;
pub const MAX_TIMEOUT_MS: u64 = 15000;
pub const MIN_TIMEOUT_MS: u64 = 1000;
pub const DEFAULT_MAX_CELL_BYTES: usize = 64 * 1024;
pub const DEFAULT_MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;

const BUSY_TIMEOUT: Duration = Duration::from_millis(2000);

/// `SELECT` / `WITH ... SELECT` only, one statement, no write keywords.
const FORBIDDEN_SQL_KEYWORDS: &[&str] = &[
    "ATTACH",
    "DETACH",
    "PRAGMA",
    "INSERT",
    "UPDATE",
    "DELETE",
    "REPLACE",
    "DROP",
    "CREATE",
    "ALTER",
    "VACUUM",
    "REINDEX",
    "LOAD_EXTENSION",
];

/// Limits for one `query` call. `serde` defaults match the documented values;
/// [`SqliteQueryOptions::normalized`] clamps what a caller sends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SqliteQueryOptions {
    pub limit: usize,
    pub timeout_ms: u64,
    pub max_cell_bytes: usize,
    pub max_total_bytes: usize,
}

impl Default for SqliteQueryOptions {
    fn default() -> Self {
        Self {
            limit: DEFAULT_LIMIT,
            timeout_ms: DEFAULT_TIMEOUT_MS,
            max_cell_bytes: DEFAULT_MAX_CELL_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
        }
    }
}

impl SqliteQueryOptions {
    /// Clamp every option into the range this host is willing to spend.
    pub fn normalized(&self) -> Self {
        Self {
            limit: self.limit.clamp(1, MAX_LIMIT),
            timeout_ms: self.timeout_ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS),
            max_cell_bytes: self
                .max_cell_bytes
                .clamp(1, DEFAULT_MAX_CELL_BYTES),
            max_total_bytes: self
                .max_total_bytes
                .clamp(1, DEFAULT_MAX_TOTAL_BYTES),
        }
    }
}

/// One row of `sqlite_master` as the schema viewer needs it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqliteTableInfo {
    pub name: String,
    /// `table` | `view`.
    pub kind: String,
}

/// One column of `pragma_table_info`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqliteColumnInfo {
    pub cid: i64,
    pub name: String,
    pub data_type: String,
    pub not_null: bool,
    pub default_value: Option<String>,
    pub primary_key: bool,
}

/// A bounded query reply. `rows` are arrays in `columns` order so two columns
/// with the same name cannot overwrite each other.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SqliteQueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub truncated: bool,
}

/// Open one database read-only and install the timeout guards.
fn open_read_only(path: &Path, timeout_ms: u64) -> Result<Connection, String> {
    let timeout = Duration::from_millis(timeout_ms.clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS));
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|error| {
        format!(
            "Failed to open '{}' read-only: {error}",
            path.display()
        )
    })?;
    connection
        .busy_timeout(BUSY_TIMEOUT)
        .map_err(|error| format!("Failed to configure the SQLite busy timeout: {error}"))?;
    let started = Instant::now();
    connection
        .progress_handler(10_000, Some(move || started.elapsed() >= timeout))
        .map_err(|error| format!("Failed to install the SQLite query deadline: {error}"))?;
    connection
        .execute_batch("PRAGMA query_only = ON;")
        .map_err(|error| format!("Failed to enforce read-only mode: {error}"))?;
    Ok(connection)
}

fn starts_with_keyword(sql: &str, keyword: &str) -> bool {
    let Some(prefix) = sql.get(..keyword.len()) else {
        return false;
    };
    if !prefix.eq_ignore_ascii_case(keyword) {
        return false;
    }
    match sql[keyword.len()..].chars().next() {
        Some(character) => character.is_whitespace() || character == '(',
        None => false,
    }
}

/// Whether `SELECT` appears at parenthesis depth zero.
///
/// A `WITH` statement's CTE bodies are parenthesized, so `WITH x AS (SELECT 1)`
/// alone is not a query even though it contains the word; the final
/// `SELECT ...` is what makes it one. String literals and quoted identifiers
/// are skipped so a title like `'select'` does not count.
fn has_top_level_select(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let mut depth = 0i32;
    let mut index = 0usize;
    let mut token_start: Option<usize> = None;
    while index < bytes.len() {
        let byte = bytes[index];
        match byte {
            b'\'' => {
                token_start = None;
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == b'\'' {
                        if bytes.get(index + 1) == Some(&b'\'') {
                            index += 2;
                            continue;
                        }
                        break;
                    }
                    index += 1;
                }
            }
            b'"' => {
                token_start = None;
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == b'"' {
                        if bytes.get(index + 1) == Some(&b'"') {
                            index += 2;
                            continue;
                        }
                        break;
                    }
                    index += 1;
                }
            }
            b'[' => {
                token_start = None;
                while index < bytes.len() && bytes[index] != b']' {
                    index += 1;
                }
            }
            b'(' => {
                token_start = None;
                depth += 1;
            }
            b')' => {
                token_start = None;
                depth = (depth - 1).max(0);
            }
            byte if byte.is_ascii_alphanumeric() || byte == b'_' => {
                if token_start.is_none() {
                    token_start = Some(index);
                }
            }
            _ => {
                if let Some(start) = token_start.take() {
                    if depth == 0 && sql[start..index].eq_ignore_ascii_case("select") {
                        return true;
                    }
                }
            }
        }
        index += 1;
    }
    if let Some(start) = token_start {
        if depth == 0 && sql[start..].eq_ignore_ascii_case("select") {
            return true;
        }
    }
    false
}

fn contains_forbidden_sql_keyword(sql: &str) -> Option<&'static str> {
    let tokens = sql.split(|character: char| {
        !(character.is_ascii_alphanumeric() || character == '_')
    });
    for token in tokens {
        if let Some(keyword) = FORBIDDEN_SQL_KEYWORDS
            .iter()
            .find(|keyword| keyword.eq_ignore_ascii_case(token))
        {
            return Some(*keyword);
        }
    }
    None
}

/// Validate a plugin-supplied statement and return it without its optional
/// single trailing semicolon.
///
/// Allowed: `SELECT ...` and `WITH ... SELECT ...`. Refused: a second
/// statement, a write/DDL keyword anywhere, and `ATTACH` / `PRAGMA` /
/// `LOAD_EXTENSION` (which could reach outside the granted file).
pub fn validate_read_only_sql(sql: &str) -> Result<&str, String> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err("The SQL statement is empty".to_string());
    }
    let without_trailing = match trimmed.strip_suffix(';') {
        Some(rest) => {
            if rest.contains(';') {
                return Err("Only one SQL statement is allowed".to_string());
            }
            rest.trim_end()
        }
        None => trimmed,
    };
    if without_trailing.contains(';') {
        return Err("Only one SQL statement is allowed".to_string());
    }
    let is_select = starts_with_keyword(without_trailing, "select");
    let is_with = starts_with_keyword(without_trailing, "with");
    if !is_select && !is_with {
        return Err("Only SELECT or WITH ... SELECT statements are allowed".to_string());
    }
    if is_with && !has_top_level_select(without_trailing) {
        return Err("Only SELECT or WITH ... SELECT statements are allowed".to_string());
    }
    if let Some(keyword) = contains_forbidden_sql_keyword(without_trailing) {
        return Err(format!("The SQL statement must not contain '{keyword}'"));
    }
    Ok(without_trailing)
}

fn json_params_to_sql(params: &[Value]) -> Result<Vec<SqlValue>, String> {
    params
        .iter()
        .map(|item| match item {
            Value::Null => Ok(SqlValue::Null),
            Value::Bool(value) => Ok(SqlValue::Integer(i64::from(*value))),
            Value::String(value) => Ok(SqlValue::Text(value.clone())),
            Value::Number(number) => {
                if let Some(value) = number.as_i64() {
                    Ok(SqlValue::Integer(value))
                } else if let Some(value) = number.as_f64() {
                    serde_json::Number::from_f64(value)
                        .map(|_| SqlValue::Real(value))
                        .ok_or_else(|| "SQL parameters must be finite numbers".to_string())
                } else {
                    Err("SQL parameters must be finite numbers".to_string())
                }
            }
            _ => Err("SQL parameters only accept strings, numbers, booleans and null".to_string()),
        })
        .collect()
}

fn decode_text_cell(bytes: &[u8], max_cell_bytes: usize) -> Value {
    let capped = &bytes[..bytes.len().min(max_cell_bytes)];
    Value::String(String::from_utf8_lossy(capped).into_owned())
}

/// BLOB columns are frequently UTF-8 text in plugin databases. Decode when
/// valid; invalid bytes become `null` instead of leaking a bogus string.
fn decode_blob_cell(bytes: &[u8], max_cell_bytes: usize) -> Value {
    let capped = &bytes[..bytes.len().min(max_cell_bytes)];
    match std::str::from_utf8(capped) {
        Ok(text) => Value::String(text.to_string()),
        Err(error) if bytes.len() > max_cell_bytes && error.error_len().is_none() => {
            Value::String(String::from_utf8_lossy(capped).into_owned())
        }
        Err(_) => Value::Null,
    }
}

fn cell_json_bytes(value: &Value) -> usize {
    match value {
        Value::String(text) => text.len() + 2,
        Value::Number(_) => 24,
        Value::Null | Value::Bool(_) => 4,
        Value::Array(_) | Value::Object(_) => 64,
    }
}

/// List the user tables and views in one database.
pub fn list_tables(path: &Path, timeout_ms: u64) -> Result<Vec<SqliteTableInfo>, String> {
    let connection = open_read_only(path, timeout_ms)?;
    let mut statement = connection
        .prepare(
            "SELECT name, type FROM sqlite_master
             WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%'
             ORDER BY name",
        )
        .map_err(|error| format!("Failed to prepare the table query: {error}"))?;
    let rows = statement
        .query_map([], |row| {
            Ok(SqliteTableInfo {
                name: row.get(0)?,
                kind: row.get(1)?,
            })
        })
        .map_err(|error| format!("Failed to query tables: {error}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("Failed to read tables: {error}"))
}

/// Describe one table using the parameterized `pragma_table_info` table-valued
/// function. The table name is never concatenated into SQL.
pub fn table_schema(
    path: &Path,
    table_name: &str,
    timeout_ms: u64,
) -> Result<Vec<SqliteColumnInfo>, String> {
    let connection = open_read_only(path, timeout_ms)?;
    let mut statement = connection
        .prepare(
            "SELECT cid, name, type, \"notnull\", dflt_value, pk
             FROM pragma_table_info(?1)",
        )
        .map_err(|error| format!("Failed to prepare the schema query: {error}"))?;
    let rows = statement
        .query_map([table_name], |row| {
            Ok(SqliteColumnInfo {
                cid: row.get(0)?,
                name: row.get(1)?,
                data_type: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                not_null: row.get::<_, i64>(3)? != 0,
                default_value: row.get(4)?,
                primary_key: row.get::<_, i64>(5)? != 0,
            })
        })
        .map_err(|error| format!("Failed to query the table schema: {error}"))?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(|error| format!("Failed to read the table schema: {error}"))
}

/// Run one validated read-only query with bounded rows, cells and total size.
pub fn query_rows(
    path: &Path,
    sql: &str,
    params: &[Value],
    options: &SqliteQueryOptions,
) -> Result<SqliteQueryResult, String> {
    let options = options.normalized();
    let sql = validate_read_only_sql(sql)?;
    let params = json_params_to_sql(params)?;
    let connection = open_read_only(path, options.timeout_ms)?;
    let mut statement = connection
        .prepare(sql)
        .map_err(|error| format!("Failed to prepare the SQL query: {error}"))?;
    let columns: Vec<String> = statement
        .column_names()
        .into_iter()
        .map(str::to_string)
        .collect();
    let mut rows = statement
        .query(params_from_iter(params.iter()))
        .map_err(|error| format!("Failed to run the SQL query: {error}"))?;

    let mut output = Vec::new();
    let mut total_bytes = 0usize;
    let mut truncated = false;
    while let Some(row) = rows
        .next()
        .map_err(|error| format!("Failed to read a SQL row: {error}"))?
    {
        if output.len() >= options.limit {
            truncated = true;
            break;
        }
        let mut values = Vec::with_capacity(columns.len());
        let mut row_bytes = 0usize;
        for (index, column) in columns.iter().enumerate() {
            let value = match row
                .get_ref(index)
                .map_err(|error| format!("Failed to read column '{column}': {error}"))?
            {
                rusqlite::types::ValueRef::Null => Value::Null,
                rusqlite::types::ValueRef::Integer(value) => Value::from(value),
                rusqlite::types::ValueRef::Real(value) => {
                    serde_json::Number::from_f64(value).map_or(Value::Null, Value::Number)
                }
                rusqlite::types::ValueRef::Text(bytes) => {
                    decode_text_cell(bytes, options.max_cell_bytes)
                }
                rusqlite::types::ValueRef::Blob(bytes) => {
                    decode_blob_cell(bytes, options.max_cell_bytes)
                }
            };
            row_bytes += column.len() + 8 + cell_json_bytes(&value);
            values.push(value);
        }
        if total_bytes + row_bytes > options.max_total_bytes {
            truncated = true;
            break;
        }
        total_bytes += row_bytes;
        output.push(values);
    }

    Ok(SqliteQueryResult {
        columns,
        rows: output,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("sample.db");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL, body BLOB, score REAL);
                 CREATE TABLE empty (id INTEGER);
                 CREATE VIEW titles AS SELECT title FROM notes;
                 INSERT INTO notes (id, title, body, score) VALUES
                    (1, 'first', X'68656C6C6F', 1.5),
                    (2, 'second', X'FFFE', NULL),
                    (3, 'third', NULL, 3.0);",
            )
            .unwrap();
        drop(connection);
        (root, path)
    }

    #[test]
    fn lists_tables_and_views_without_internal_tables() {
        let (_root, path) = fixture();
        let tables = list_tables(&path, 5000).unwrap();
        assert_eq!(
            tables,
            vec![
                SqliteTableInfo {
                    name: "empty".to_string(),
                    kind: "table".to_string()
                },
                SqliteTableInfo {
                    name: "notes".to_string(),
                    kind: "table".to_string()
                },
                SqliteTableInfo {
                    name: "titles".to_string(),
                    kind: "view".to_string()
                },
            ]
        );
    }

    #[test]
    fn describes_columns_with_parameterized_table_info() {
        let (_root, path) = fixture();
        let columns = table_schema(&path, "notes", 5000).unwrap();
        assert_eq!(columns.len(), 4);
        assert_eq!(columns[0].cid, 0);
        assert_eq!(columns[0].name, "id");
        assert_eq!(columns[0].data_type, "INTEGER");
        assert!(columns[0].primary_key);
        assert_eq!(columns[1].name, "title");
        assert!(columns[1].not_null);
        assert_eq!(columns[2].name, "body");
        assert_eq!(columns[2].data_type, "BLOB");

        // A hostile table name is a plain parameter, never SQL syntax.
        assert!(table_schema(&path, "notes; DROP TABLE notes", 5000)
            .unwrap()
            .is_empty());
        assert!(table_schema(&path, "notes\"); DROP TABLE notes; --", 5000)
            .unwrap()
            .is_empty());
        assert_eq!(list_tables(&path, 5000).unwrap().len(), 3);
    }

    #[test]
    fn queries_rows_with_bound_parameters_and_safe_cell_decoding() {
        let (_root, path) = fixture();
        let result = query_rows(
            &path,
            "SELECT id, title, body, score FROM notes WHERE id >= ?1 ORDER BY id",
            &[json!(2)],
            &SqliteQueryOptions::default(),
        )
        .unwrap();
        assert_eq!(result.columns, vec!["id", "title", "body", "score"]);
        assert_eq!(result.rows.len(), 2);
        assert_eq!(
            result.rows[0],
            vec![json!(2), json!("second"), Value::Null, Value::Null]
        );
        assert_eq!(result.rows[1][1], json!("third"));
        // The valid UTF-8 blob comes back as text.
        let first = query_rows(
            &path,
            "SELECT body FROM notes WHERE id = 1",
            &[],
            &SqliteQueryOptions::default(),
        )
        .unwrap();
        assert_eq!(first.rows[0][0], json!("hello"));
        assert!(!first.truncated);
    }

    #[test]
    fn allows_one_trailing_semicolon_and_cte_selects() {
        assert!(validate_read_only_sql("SELECT 1;").is_ok());
        assert!(validate_read_only_sql("  WITH x AS (SELECT 1) SELECT * FROM x;  ").is_ok());
        assert!(validate_read_only_sql("SELECT 1; SELECT 2").is_err());
        assert!(validate_read_only_sql("SELECT 1;;").is_err());
        assert!(validate_read_only_sql("-- comment\nSELECT 1").is_err());
        assert!(validate_read_only_sql("WITH x AS (SELECT 1)").is_err());
    }

    #[test]
    fn rejects_writes_ddl_and_attachment_keywords() {
        for sql in [
            "DELETE FROM notes",
            "UPDATE notes SET title = 'x'",
            "INSERT INTO notes (title) VALUES ('x')",
            "REPLACE INTO notes (title) VALUES ('x')",
            "DROP TABLE notes",
            "CREATE TABLE evil (id INTEGER)",
            "ALTER TABLE notes ADD COLUMN evil TEXT",
            "VACUUM",
            "REINDEX notes",
            "ATTACH DATABASE 'other.db' AS other",
            "DETACH DATABASE other",
            "PRAGMA table_info(notes)",
            "SELECT load_extension('evil')",
            "WITH gone AS (SELECT 1) DELETE FROM notes",
        ] {
            assert!(validate_read_only_sql(sql).is_err(), "{sql}");
        }
    }

    #[test]
    fn reply_limits_truncate_instead_of_growing_unbounded() {
        let (_root, path) = fixture();
        let result = query_rows(
            &path,
            "SELECT id FROM notes ORDER BY id",
            &[],
            &SqliteQueryOptions {
                limit: 2,
                ..SqliteQueryOptions::default()
            },
        )
        .unwrap();
        assert_eq!(result.rows.len(), 2);
        assert!(result.truncated);

        let capped = query_rows(
            &path,
            "SELECT title FROM notes",
            &[],
            &SqliteQueryOptions {
                max_cell_bytes: 2,
                ..SqliteQueryOptions::default()
            },
        )
        .unwrap();
        assert_eq!(capped.rows[0][0], json!("fi"));

        let tiny = query_rows(
            &path,
            "SELECT title FROM notes",
            &[],
            &SqliteQueryOptions {
                max_total_bytes: 1,
                ..SqliteQueryOptions::default()
            },
        )
        .unwrap();
        assert!(tiny.rows.is_empty());
        assert!(tiny.truncated);
    }

    #[test]
    fn options_and_timeouts_are_clamped() {
        let options = SqliteQueryOptions {
            limit: 99_999,
            timeout_ms: 1,
            max_cell_bytes: usize::MAX,
            max_total_bytes: usize::MAX,
        }
        .normalized();
        assert_eq!(options.limit, MAX_LIMIT);
        assert_eq!(options.timeout_ms, MIN_TIMEOUT_MS);
        assert_eq!(options.max_cell_bytes, DEFAULT_MAX_CELL_BYTES);
        assert_eq!(options.max_total_bytes, DEFAULT_MAX_TOTAL_BYTES);

        let parsed: SqliteQueryOptions = serde_json::from_value(json!({})).unwrap();
        assert_eq!(parsed, SqliteQueryOptions::default());
    }

    #[test]
    fn missing_databases_are_reported_not_created() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing.db");
        assert!(list_tables(&missing, 5000).is_err());
        assert!(!missing.exists());
    }

    #[test]
    fn parameters_accept_only_flat_values() {
        let (_root, path) = fixture();
        let error = query_rows(
            &path,
            "SELECT ?1",
            &[json!({"nested": true})],
            &SqliteQueryOptions::default(),
        )
        .unwrap_err();
        assert!(error.contains("parameters"), "{error}");
        let bool_value = query_rows(
            &path,
            "SELECT ?1",
            &[json!(true)],
            &SqliteQueryOptions::default(),
        )
        .unwrap();
        assert_eq!(bool_value.rows[0][0], json!(1));
    }
}
