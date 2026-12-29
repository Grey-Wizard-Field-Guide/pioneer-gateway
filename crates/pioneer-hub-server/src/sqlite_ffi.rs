//! Minimal safe wrapper around bundled SQLite (`libsqlite3-sys`).
//!
//! Used by `projection.rs` to maintain the disposable `<project>/index.sqlite`
//! read cache without depending on a system `libsqlite3` shared library.
//! All `unsafe` FFI calls are isolated to this module.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;
use std::ptr;

use crate::error::ServerError;

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_NULL: c_int = 5;

const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;
const SQLITE_OPEN_FULLMUTEX: c_int = 0x0001_0000;

/// Tells SQLite to make its own private copy of bound text immediately.
#[inline]
fn sqlite_transient() -> Option<unsafe extern "C" fn(*mut c_void)> {
    // SQLITE_TRANSIENT is defined in sqlite3.h as ((sqlite3_destructor_type)-1).
    let raw: isize = -1;
    // SAFETY: Standard SQLite sentinel value for SQLITE_TRANSIENT.
    Some(unsafe { std::mem::transmute::<isize, unsafe extern "C" fn(*mut c_void)>(raw) })
}

#[repr(C)]
struct Sqlite3 {
    _private: [u8; 0],
}

#[repr(C)]
struct Sqlite3Stmt {
    _private: [u8; 0],
}

extern crate libsqlite3_sys as _;

unsafe extern "C" {
    fn sqlite3_open_v2(
        filename: *const c_char,
        pp_db: *mut *mut Sqlite3,
        flags: c_int,
        z_vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close_v2(db: *mut Sqlite3) -> c_int;
    fn sqlite3_busy_timeout(db: *mut Sqlite3, ms: c_int) -> c_int;
    fn sqlite3_errmsg(db: *mut Sqlite3) -> *const c_char;
    fn sqlite3_exec(
        db: *mut Sqlite3,
        sql: *const c_char,
        callback: Option<unsafe extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int>,
        arg: *mut c_void,
        errmsg: *mut *mut c_char,
    ) -> c_int;
    fn sqlite3_free(ptr: *mut c_void);

    fn sqlite3_prepare_v2(
        db: *mut Sqlite3,
        z_sql: *const c_char,
        n_byte: c_int,
        pp_stmt: *mut *mut Sqlite3Stmt,
        pz_tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_finalize(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_step(stmt: *mut Sqlite3Stmt) -> c_int;

    fn sqlite3_bind_null(stmt: *mut Sqlite3Stmt, idx: c_int) -> c_int;
    fn sqlite3_bind_int64(stmt: *mut Sqlite3Stmt, idx: c_int, val: i64) -> c_int;
    fn sqlite3_bind_text(
        stmt: *mut Sqlite3Stmt,
        idx: c_int,
        val: *const c_char,
        n_bytes: c_int,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> c_int;

    fn sqlite3_column_type(stmt: *mut Sqlite3Stmt, col: c_int) -> c_int;
    fn sqlite3_column_int64(stmt: *mut Sqlite3Stmt, col: c_int) -> i64;
    fn sqlite3_column_text(stmt: *mut Sqlite3Stmt, col: c_int) -> *const u8;
    fn sqlite3_column_bytes(stmt: *mut Sqlite3Stmt, col: c_int) -> c_int;
}

/// Bindable parameter value for prepared SQLite statements.
#[derive(Debug, Clone, Copy)]
pub enum SqlParam<'a> {
    Null,
    Int(i64),
    Text(&'a str),
}

impl<'a> SqlParam<'a> {
    pub fn opt_text(value: Option<&'a str>) -> Self {
        match value {
            Some(s) => Self::Text(s),
            None => Self::Null,
        }
    }

    pub fn opt_int(value: Option<i64>) -> Self {
        match value {
            Some(v) => Self::Int(v),
            None => Self::Null,
        }
    }
}

/// Borrowed view over the current result row of a stepped SQLite statement.
pub struct SqlRow<'a> {
    stmt: &'a Statement,
}

impl SqlRow<'_> {
    pub fn get_i64(&self, col: usize) -> Result<i64, ServerError> {
        let idx = c_int::try_from(col).map_err(|_| ServerError::Sqlite("column index overflow".into()))?;
        // SAFETY: `stmt` is positioned on a valid SQLITE_ROW.
        Ok(unsafe { sqlite3_column_int64(self.stmt.raw, idx) })
    }

    pub fn get_opt_string(&self, col: usize) -> Result<Option<String>, ServerError> {
        let idx = c_int::try_from(col).map_err(|_| ServerError::Sqlite("column index overflow".into()))?;
        // SAFETY: `stmt` is positioned on a valid SQLITE_ROW.
        let ty = unsafe { sqlite3_column_type(self.stmt.raw, idx) };
        if ty == SQLITE_NULL {
            return Ok(None);
        }
        // SAFETY: `sqlite3_column_text` returns a valid pointer for non-null columns until next step/finalize.
        let ptr = unsafe { sqlite3_column_text(self.stmt.raw, idx) };
        if ptr.is_null() {
            return Ok(None);
        }
        let len = unsafe { sqlite3_column_bytes(self.stmt.raw, idx) };
        let len_usize = usize::try_from(len).unwrap_or(0);
        let bytes = unsafe { std::slice::from_raw_parts(ptr, len_usize) };
        let s = std::str::from_utf8(bytes)
            .map_err(|e| ServerError::Sqlite(format!("invalid UTF-8 in sqlite column {col}: {e}")))?;
        Ok(Some(s.to_owned()))
    }

    pub fn get_string(&self, col: usize) -> Result<String, ServerError> {
        self.get_opt_string(col)?
            .ok_or_else(|| ServerError::Sqlite(format!("unexpected NULL in column {col}")))
    }
}

struct Statement {
    raw: *mut Sqlite3Stmt,
}

impl Drop for Statement {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: Statement was created by sqlite3_prepare_v2 and is finalized once on drop.
            unsafe {
                sqlite3_finalize(self.raw);
            }
        }
    }
}

/// Owned SQLite database connection opened in serialized (`FULLMUTEX`) mode.
pub struct SqliteConn {
    raw: *mut Sqlite3,
}

// SAFETY: Connection is opened with SQLITE_OPEN_FULLMUTEX and additionally wrapped in a Mutex by callers.
unsafe impl Send for SqliteConn {}

impl Drop for SqliteConn {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: Connection handle is owned exclusively and closed once on drop.
            unsafe {
                sqlite3_close_v2(self.raw);
            }
        }
    }
}

impl SqliteConn {
    /// Open or create a SQLite database file at `path`.
    pub fn open(path: &Path) -> Result<Self, ServerError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let path_str = path
            .to_str()
            .ok_or_else(|| ServerError::Sqlite(format!("non-UTF-8 sqlite path: {}", path.display())))?;
        let c_path = CString::new(path_str)
            .map_err(|_| ServerError::Sqlite("sqlite path contains NUL byte".into()))?;

        let mut raw: *mut Sqlite3 = ptr::null_mut();
        let flags = SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE | SQLITE_OPEN_FULLMUTEX;
        // SAFETY: `c_path` is a valid NUL-terminated C string; `raw` is a valid out-pointer.
        let rc = unsafe { sqlite3_open_v2(c_path.as_ptr(), &mut raw, flags, ptr::null()) };
        if rc != SQLITE_OK {
            let msg = if raw.is_null() {
                format!("sqlite3_open_v2 failed with code {rc}")
            } else {
                let err = last_error_message(raw);
                // SAFETY: `raw` was allocated by sqlite3_open_v2 and must be closed even on error.
                unsafe {
                    sqlite3_close_v2(raw);
                }
                err
            };
            return Err(ServerError::Sqlite(msg));
        }

        // SAFETY: `raw` is a valid open connection.
        unsafe {
            sqlite3_busy_timeout(raw, 5_000);
        }

        let conn = Self { raw };
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")?;
        Ok(conn)
    }

    /// Execute one or more semicolon-separated SQL statements with no bound parameters.
    pub fn execute_batch(&self, sql: &str) -> Result<(), ServerError> {
        let c_sql = CString::new(sql)
            .map_err(|_| ServerError::Sqlite("SQL batch contains NUL byte".into()))?;
        let mut errmsg: *mut c_char = ptr::null_mut();
        // SAFETY: `self.raw` is valid and `c_sql` is NUL-terminated.
        let rc = unsafe {
            sqlite3_exec(self.raw, c_sql.as_ptr(), None, ptr::null_mut(), &mut errmsg)
        };
        if rc != SQLITE_OK {
            let msg = if errmsg.is_null() {
                last_error_message(self.raw)
            } else {
                // SAFETY: `errmsg` was allocated by SQLite and is valid UTF-8/ASCII.
                let s = unsafe { CStr::from_ptr(errmsg).to_string_lossy().into_owned() };
                unsafe {
                    sqlite3_free(errmsg.cast());
                }
                s
            };
            return Err(ServerError::Sqlite(msg));
        }
        Ok(())
    }

    /// Prepare, bind, and execute a non-returning SQL statement (INSERT/UPDATE/DELETE).
    pub fn execute(&self, sql: &str, params: &[SqlParam<'_>]) -> Result<(), ServerError> {
        let stmt = self.prepare_and_bind(sql, params)?;
        // SAFETY: `stmt.raw` is a valid prepared statement.
        let rc = unsafe { sqlite3_step(stmt.raw) };
        if rc != SQLITE_DONE && rc != SQLITE_ROW {
            return Err(ServerError::Sqlite(last_error_message(self.raw)));
        }
        Ok(())
    }

    /// Execute a SELECT query and collect mapped rows.
    pub fn query_map<T, F>(&self, sql: &str, params: &[SqlParam<'_>], mut f: F) -> Result<Vec<T>, ServerError>
    where
        F: FnMut(&SqlRow<'_>) -> Result<T, ServerError>,
    {
        let stmt = self.prepare_and_bind(sql, params)?;
        let mut out = Vec::new();
        loop {
            // SAFETY: `stmt.raw` is a valid prepared statement.
            let rc = unsafe { sqlite3_step(stmt.raw) };
            match rc {
                SQLITE_ROW => {
                    let row = SqlRow { stmt: &stmt };
                    out.push(f(&row)?);
                }
                SQLITE_DONE => break,
                _ => return Err(ServerError::Sqlite(last_error_message(self.raw))),
            }
        }
        Ok(out)
    }

    /// Execute a SELECT query expected to return zero or one row.
    pub fn query_row_opt<T, F>(
        &self,
        sql: &str,
        params: &[SqlParam<'_>],
        mut f: F,
    ) -> Result<Option<T>, ServerError>
    where
        F: FnMut(&SqlRow<'_>) -> Result<T, ServerError>,
    {
        let stmt = self.prepare_and_bind(sql, params)?;
        // SAFETY: `stmt.raw` is a valid prepared statement.
        let rc = unsafe { sqlite3_step(stmt.raw) };
        match rc {
            SQLITE_ROW => {
                let row = SqlRow { stmt: &stmt };
                Ok(Some(f(&row)?))
            }
            SQLITE_DONE => Ok(None),
            _ => Err(ServerError::Sqlite(last_error_message(self.raw))),
        }
    }

    /// Run a closure inside an `IMMEDIATE` SQLite transaction, rolling back on error.
    pub fn with_transaction<T, F>(&self, f: F) -> Result<T, ServerError>
    where
        F: FnOnce(&Self) -> Result<T, ServerError>,
    {
        self.execute_batch("BEGIN IMMEDIATE;")?;
        match f(self) {
            Ok(val) => {
                self.execute_batch("COMMIT;")?;
                Ok(val)
            }
            Err(err) => {
                let _ = self.execute_batch("ROLLBACK;");
                Err(err)
            }
        }
    }

    fn prepare_and_bind(&self, sql: &str, params: &[SqlParam<'_>]) -> Result<Statement, ServerError> {
        let n_byte = c_int::try_from(sql.len())
            .map_err(|_| ServerError::Sqlite("SQL statement too long".into()))?;
        let mut raw_stmt: *mut Sqlite3Stmt = ptr::null_mut();
        // SAFETY: `sql` bytes live for the call and `n_byte` is exact byte length.
        let rc = unsafe {
            sqlite3_prepare_v2(
                self.raw,
                sql.as_ptr().cast(),
                n_byte,
                &mut raw_stmt,
                ptr::null_mut(),
            )
        };
        if rc != SQLITE_OK || raw_stmt.is_null() {
            return Err(ServerError::Sqlite(last_error_message(self.raw)));
        }
        let stmt = Statement { raw: raw_stmt };

        for (i, param) in params.iter().enumerate() {
            let idx = c_int::try_from(i + 1)
                .map_err(|_| ServerError::Sqlite("parameter index overflow".into()))?;
            let bind_rc = match *param {
                SqlParam::Null => unsafe { sqlite3_bind_null(stmt.raw, idx) },
                SqlParam::Int(v) => unsafe { sqlite3_bind_int64(stmt.raw, idx, v) },
                SqlParam::Text(s) => {
                    let len = c_int::try_from(s.len())
                        .map_err(|_| ServerError::Sqlite("text parameter too long".into()))?;
                    unsafe {
                        sqlite3_bind_text(
                            stmt.raw,
                            idx,
                            s.as_ptr().cast(),
                            len,
                            sqlite_transient(),
                        )
                    }
                }
            };
            if bind_rc != SQLITE_OK {
                return Err(ServerError::Sqlite(last_error_message(self.raw)));
            }
        }

        Ok(stmt)
    }
}

fn last_error_message(db: *mut Sqlite3) -> String {
    // SAFETY: `db` is a valid non-null sqlite3 handle.
    let ptr = unsafe { sqlite3_errmsg(db) };
    if ptr.is_null() {
        "unknown sqlite error".into()
    } else {
        // SAFETY: `sqlite3_errmsg` returns a valid NUL-terminated UTF-8 string.
        unsafe { CStr::from_ptr(ptr).to_string_lossy().into_owned() }
    }
}
