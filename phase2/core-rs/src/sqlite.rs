//! Minimal safe wrapper around system `libsqlite3` FFI.
//!
//! This is the only module (besides the documented `libc::kill` in
//! `receipts.rs`) containing `unsafe`. All raw SQLite calls are confined to
//! safe wrapper methods here; SQL is static plus bound parameters.

use std::ffi::{c_char, c_int, c_uchar, c_void, CStr, CString};
use std::path::Path;
use std::ptr;

#[repr(C)]
struct Sqlite3 {
    _private: [u8; 0],
}

#[repr(C)]
struct Sqlite3Stmt {
    _private: [u8; 0],
}

type Destructor = Option<unsafe extern "C" fn(*mut c_void)>;

#[link(name = "sqlite3")]
extern "C" {
    fn sqlite3_open_v2(
        filename: *const c_char,
        pp_db: *mut *mut Sqlite3,
        flags: c_int,
        z_vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close_v2(db: *mut Sqlite3) -> c_int;
    fn sqlite3_errmsg(db: *mut Sqlite3) -> *const c_char;
    fn sqlite3_exec(
        db: *mut Sqlite3,
        sql: *const c_char,
        callback: Option<
            unsafe extern "C" fn(*mut c_void, c_int, *mut *mut c_char, *mut *mut c_char) -> c_int,
        >,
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
    fn sqlite3_bind_text(
        stmt: *mut Sqlite3Stmt,
        idx: c_int,
        text: *const c_char,
        n: c_int,
        destructor: Destructor,
    ) -> c_int;
    fn sqlite3_bind_null(stmt: *mut Sqlite3Stmt, idx: c_int) -> c_int;
    fn sqlite3_step(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_column_text(stmt: *mut Sqlite3Stmt, col: c_int) -> *const c_uchar;
    fn sqlite3_column_bytes(stmt: *mut Sqlite3Stmt, col: c_int) -> c_int;
    fn sqlite3_column_int64(stmt: *mut Sqlite3Stmt, col: c_int) -> i64;
    fn sqlite3_column_count(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_finalize(stmt: *mut Sqlite3Stmt) -> c_int;
    fn sqlite3_libversion() -> *const c_char;
    fn sqlite3_changes(db: *mut Sqlite3) -> c_int;
}

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;

const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
const SQLITE_OPEN_READWRITE: c_int = 0x0000_0002;
const SQLITE_OPEN_CREATE: c_int = 0x0000_0004;

const SQLITE_TRANSIENT_VALUE: isize = -1;

fn transient_destructor() -> Destructor {
    // SAFETY: SQLite defines SQLITE_TRANSIENT as the sentinel function pointer
    // `(sqlite3_destructor_type)-1`; the function pointer is never called,
    // SQLite only compares it to take a private copy of bound bytes.
    unsafe { std::mem::transmute::<isize, Destructor>(SQLITE_TRANSIENT_VALUE) }
}

/// Error returned by SQLite FFI operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SqliteError {
    pub code: i32,
    pub message: String,
}

impl std::fmt::Display for SqliteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "sqlite error ({}): {}", self.code, self.message)
    }
}

impl std::error::Error for SqliteError {}

/// Result of one `Statement::step` call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Row,
    Done,
}

/// A SQLite database connection. Single-threaded use within a session.
pub struct Connection {
    raw: *mut Sqlite3,
}

impl Connection {
    /// Open with `SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE`.
    pub fn open(path: &Path) -> Result<Self, SqliteError> {
        Self::open_with_flags(path, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE)
    }

    /// Open read-only.
    pub fn open_read_only(path: &Path) -> Result<Self, SqliteError> {
        Self::open_with_flags(path, SQLITE_OPEN_READONLY)
    }

    fn open_with_flags(path: &Path, flags: c_int) -> Result<Self, SqliteError> {
        let path_bytes = path.as_os_str().as_encoded_bytes();
        let c_path = CString::new(path_bytes).map_err(|_| SqliteError {
            code: -1,
            message: "path contains interior NUL byte".to_string(),
        })?;
        let mut raw: *mut Sqlite3 = ptr::null_mut();
        // SAFETY: c_path is a valid NUL-terminated string for the duration of
        // the call; raw is a valid out-pointer; z_vfs is NULL (default VFS).
        let rc =
            unsafe { sqlite3_open_v2(c_path.as_ptr(), &mut raw, flags, ptr::null::<c_char>()) };
        if rc != SQLITE_OK {
            let message = if raw.is_null() {
                format!("sqlite3_open_v2 failed with code {rc}")
            } else {
                // SAFETY: raw is a live sqlite3 handle returned by open.
                let msg = unsafe { errmsg_string(raw) };
                // SAFETY: raw is a live connection handle not yet closed.
                unsafe {
                    sqlite3_close_v2(raw);
                }
                msg
            };
            return Err(SqliteError { code: rc, message });
        }
        if raw.is_null() {
            return Err(SqliteError {
                code: rc,
                message: "sqlite3_open_v2 returned NULL handle".to_string(),
            });
        }
        Ok(Self { raw })
    }

    /// Execute one or more static SQL statements (no result rows).
    pub fn exec_batch(&self, sql: &str) -> Result<(), SqliteError> {
        let c_sql = CString::new(sql).map_err(|_| SqliteError {
            code: -1,
            message: "SQL contains interior NUL byte".to_string(),
        })?;
        let mut errmsg: *mut c_char = ptr::null_mut();
        // SAFETY: self.raw is a live connection; c_sql is NUL-terminated; no
        // callback/arg is supplied; errmsg is a valid out-pointer.
        let rc =
            unsafe { sqlite3_exec(self.raw, c_sql.as_ptr(), None, ptr::null_mut(), &mut errmsg) };
        if rc != SQLITE_OK {
            let message = if errmsg.is_null() {
                self.last_error()
            } else {
                // SAFETY: errmsg is a NUL-terminated string owned by SQLite.
                let msg = unsafe { CStr::from_ptr(errmsg).to_string_lossy().into_owned() };
                // SAFETY: errmsg was allocated by sqlite3_exec and is freed
                // exactly once with sqlite3_free.
                unsafe { sqlite3_free(errmsg.cast::<c_void>()) };
                msg
            };
            return Err(SqliteError { code: rc, message });
        }
        Ok(())
    }

    /// Prepare a single SQL statement.
    pub fn prepare(&self, sql: &str) -> Result<Statement<'_>, SqliteError> {
        let c_sql = CString::new(sql).map_err(|_| SqliteError {
            code: -1,
            message: "SQL contains interior NUL byte".to_string(),
        })?;
        let mut stmt: *mut Sqlite3Stmt = ptr::null_mut();
        // SAFETY: self.raw is live; c_sql is NUL-terminated; stmt is a valid
        // out-pointer; tail pointer is NULL.
        let rc =
            unsafe { sqlite3_prepare_v2(self.raw, c_sql.as_ptr(), -1, &mut stmt, ptr::null_mut()) };
        if rc != SQLITE_OK || stmt.is_null() {
            return Err(SqliteError {
                code: rc,
                message: self.last_error(),
            });
        }
        Ok(Statement { conn: self, stmt })
    }

    /// Last SQLite error message for this connection.
    pub fn last_error(&self) -> String {
        // SAFETY: self.raw is a live connection handle.
        unsafe { errmsg_string(self.raw) }
    }

    /// Number of rows changed by the most recent statement.
    pub fn changes(&self) -> i32 {
        // SAFETY: self.raw is a live connection handle.
        unsafe { sqlite3_changes(self.raw) }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: self.raw was returned by sqlite3_open_v2 and is closed
            // exactly once here.
            unsafe {
                sqlite3_close_v2(self.raw);
            }
            self.raw = ptr::null_mut();
        }
    }
}

/// Read the connection's current error message.
///
/// SAFETY: `raw` must be a live sqlite3 handle.
unsafe fn errmsg_string(raw: *mut Sqlite3) -> String {
    // SAFETY: caller guarantees raw is a live handle; sqlite3_errmsg returns a
    // valid NUL-terminated string owned by the connection.
    unsafe {
        let ptr = sqlite3_errmsg(raw);
        if ptr.is_null() {
            String::new()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}

/// A prepared SQLite statement borrowing its connection.
pub struct Statement<'a> {
    conn: &'a Connection,
    stmt: *mut Sqlite3Stmt,
}

impl Statement<'_> {
    /// Bind a non-NULL UTF-8 text value (1-based parameter index).
    pub fn bind_text(&mut self, idx: i32, value: &str) -> Result<(), SqliteError> {
        let len = i32::try_from(value.len()).map_err(|_| SqliteError {
            code: -1,
            message: "text value too long for sqlite3_bind_text".to_string(),
        })?;
        // SAFETY: self.stmt is a live prepared statement; value.as_ptr() with
        // len bytes is valid for the call; SQLITE_TRANSIENT makes SQLite copy
        // the bytes, so the borrow need not outlive the call.
        let rc = unsafe {
            sqlite3_bind_text(
                self.stmt,
                idx,
                value.as_ptr().cast::<c_char>(),
                len,
                transient_destructor(),
            )
        };
        if rc != SQLITE_OK {
            return Err(SqliteError {
                code: rc,
                message: self.conn.last_error(),
            });
        }
        Ok(())
    }

    /// Bind `Some(text)` as TEXT or `None` as SQL NULL.
    pub fn bind_opt_text(&mut self, idx: i32, value: Option<&str>) -> Result<(), SqliteError> {
        match value {
            Some(text) => self.bind_text(idx, text),
            None => self.bind_null(idx),
        }
    }

    /// Bind SQL NULL.
    pub fn bind_null(&mut self, idx: i32) -> Result<(), SqliteError> {
        // SAFETY: self.stmt is a live prepared statement.
        let rc = unsafe { sqlite3_bind_null(self.stmt, idx) };
        if rc != SQLITE_OK {
            return Err(SqliteError {
                code: rc,
                message: self.conn.last_error(),
            });
        }
        Ok(())
    }

    /// Advance the statement to the next row or completion.
    pub fn step(&mut self) -> Result<Step, SqliteError> {
        // SAFETY: self.stmt is a live prepared statement.
        let rc = unsafe { sqlite3_step(self.stmt) };
        match rc {
            SQLITE_ROW => Ok(Step::Row),
            SQLITE_DONE => Ok(Step::Done),
            other => Err(SqliteError {
                code: other,
                message: self.conn.last_error(),
            }),
        }
    }

    /// Read a column as UTF-8 (lossy) text; NULL returns None.
    pub fn column_text(&self, idx: i32) -> Option<String> {
        // SAFETY: self.stmt is a live stepped statement; column accessors are
        // read-only and valid for the current row.
        unsafe {
            let ptr = sqlite3_column_text(self.stmt, idx);
            if ptr.is_null() {
                return None;
            }
            let len = sqlite3_column_bytes(self.stmt, idx);
            if len <= 0 {
                return Some(String::new());
            }
            let slice = std::slice::from_raw_parts(ptr, len as usize);
            Some(String::from_utf8_lossy(slice).into_owned())
        }
    }

    /// Read a column as a 64-bit integer.
    pub fn column_i64(&self, idx: i32) -> i64 {
        // SAFETY: self.stmt is a live stepped statement.
        unsafe { sqlite3_column_int64(self.stmt, idx) }
    }

    /// Number of result columns.
    pub fn column_count(&self) -> i32 {
        // SAFETY: self.stmt is a live prepared statement.
        unsafe { sqlite3_column_count(self.stmt) }
    }

    /// Finalize the statement explicitly, returning any SQLite error.
    pub fn finalize(mut self) -> Result<(), SqliteError> {
        let stmt = std::mem::replace(&mut self.stmt, ptr::null_mut());
        if stmt.is_null() {
            return Ok(());
        }
        // SAFETY: stmt is a live prepared statement owned by this wrapper and
        // is finalized exactly once here (Drop sees NULL).
        let rc = unsafe { sqlite3_finalize(stmt) };
        if rc != SQLITE_OK {
            return Err(SqliteError {
                code: rc,
                message: self.conn.last_error(),
            });
        }
        Ok(())
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        if !self.stmt.is_null() {
            // SAFETY: self.stmt is a live prepared statement finalized once.
            unsafe {
                sqlite3_finalize(self.stmt);
            }
            self.stmt = ptr::null_mut();
        }
    }
}

/// System SQLite library version string (used by link/version tests).
pub fn libversion() -> String {
    // SAFETY: sqlite3_libversion returns a static NUL-terminated string.
    unsafe {
        let ptr = sqlite3_libversion();
        if ptr.is_null() {
            String::new()
        } else {
            CStr::from_ptr(ptr).to_string_lossy().into_owned()
        }
    }
}
