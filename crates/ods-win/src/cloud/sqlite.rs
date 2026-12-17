//! Minimal read-only access to SQLite databases through the SQLite that ships with Windows
//! (`winsqlite3.dll` in System32, Windows 10 and later), loaded on demand. Used only to read
//! Google Drive's settings database (M4-05) without adding a dependency.
//!
//! Databases are opened with `SQLITE_OPEN_READONLY` and the URI parameter `immutable=1`: SQLite
//! then takes no locks and writes nothing at all (not even the `-shm` file of a WAL database).
//! The price is that changes still only in the write-ahead log are not seen, and a database
//! being written at that moment may read as corrupt; callers treat failures as "unknown".

use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::Path;

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{PCSTR, w};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
const SQLITE_TEXT: c_int = 3;
const SQLITE_OPEN_READONLY: c_int = 0x0000_0001;
const SQLITE_OPEN_URI: c_int = 0x0000_0040;

type Db = c_void;
type Stmt = c_void;

// `winsqlite3.dll` exports its functions with `__stdcall` on x86 (the `system` ABI); on the
// other architectures there is a single calling convention.
type OpenV2 = unsafe extern "system" fn(*const c_char, *mut *mut Db, c_int, *const c_char) -> c_int;
type CloseV2 = unsafe extern "system" fn(*mut Db) -> c_int;
type PrepareV2 = unsafe extern "system" fn(
    *mut Db,
    *const c_char,
    c_int,
    *mut *mut Stmt,
    *mut *const c_char,
) -> c_int;
type Step = unsafe extern "system" fn(*mut Stmt) -> c_int;
type Finalize = unsafe extern "system" fn(*mut Stmt) -> c_int;
type ColumnCount = unsafe extern "system" fn(*mut Stmt) -> c_int;
type ColumnName = unsafe extern "system" fn(*mut Stmt, c_int) -> *const c_char;
type ColumnType = unsafe extern "system" fn(*mut Stmt, c_int) -> c_int;
type ColumnText = unsafe extern "system" fn(*mut Stmt, c_int) -> *const u8;
type ColumnBytes = unsafe extern "system" fn(*mut Stmt, c_int) -> c_int;

/// The loaded library and its functions.
struct Api {
    module: HMODULE,
    open: OpenV2,
    close: CloseV2,
    prepare: PrepareV2,
    step: Step,
    finalize: Finalize,
    column_count: ColumnCount,
    column_name: ColumnName,
    column_type: ColumnType,
    column_text: ColumnText,
    column_bytes: ColumnBytes,
}

impl Drop for Api {
    fn drop(&mut self) {
        // SAFETY: the module was loaded by `Api::load` and is freed once; no function pointer
        // outlives `self`.
        let _ = unsafe { FreeLibrary(self.module) };
    }
}

impl Api {
    fn load() -> Result<Self, String> {
        // SAFETY: static NUL-terminated name; System32 only (no DLL planting).
        let module =
            unsafe { LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
                .map_err(|e| format!("winsqlite3.dll not available: {e}"))?;
        let get = |name: &CStr| -> Result<unsafe extern "system" fn() -> isize, String> {
            // SAFETY: valid module handle; `name` is NUL-terminated.
            unsafe { GetProcAddress(module, PCSTR(name.as_ptr().cast())) }
                .ok_or_else(|| format!("winsqlite3.dll lacks {}", name.to_string_lossy()))
        };
        // Free the module if a symbol is missing.
        let guard = ModuleGuard(Some(module));
        macro_rules! sym {
            ($name:literal, $t:ty) => {{
                let f = get($name)?;
                // SAFETY: the export has the documented SQLite signature `$t` (C API, `system`
                // ABI as noted above); fn pointer transmutes between ABIs of equal size.
                unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $t>(f) }
            }};
        }
        let api = Self {
            module,
            open: sym!(c"sqlite3_open_v2", OpenV2),
            close: sym!(c"sqlite3_close_v2", CloseV2),
            prepare: sym!(c"sqlite3_prepare_v2", PrepareV2),
            step: sym!(c"sqlite3_step", Step),
            finalize: sym!(c"sqlite3_finalize", Finalize),
            column_count: sym!(c"sqlite3_column_count", ColumnCount),
            column_name: sym!(c"sqlite3_column_name", ColumnName),
            column_type: sym!(c"sqlite3_column_type", ColumnType),
            column_text: sym!(c"sqlite3_column_text", ColumnText),
            column_bytes: sym!(c"sqlite3_column_bytes", ColumnBytes),
        };
        std::mem::forget(guard);
        Ok(api)
    }
}

struct ModuleGuard(Option<HMODULE>);

impl Drop for ModuleGuard {
    fn drop(&mut self) {
        if let Some(m) = self.0.take() {
            // SAFETY: a module loaded above and not handed out.
            let _ = unsafe { FreeLibrary(m) };
        }
    }
}

/// `file:` URI of `path` with `immutable=1` (`%`, `?`, `#` and spaces escaped).
fn uri(path: &Path) -> Result<std::ffi::CString, String> {
    let p = path
        .to_str()
        .ok_or_else(|| "database path is not valid Unicode".to_owned())?
        .replace('\\', "/");
    let mut out = String::from("file:");
    if p.as_bytes().get(1) == Some(&b':') {
        out.push('/');
    }
    for c in p.chars() {
        match c {
            '%' => out.push_str("%25"),
            '?' => out.push_str("%3f"),
            '#' => out.push_str("%23"),
            ' ' => out.push_str("%20"),
            c => out.push(c),
        }
    }
    out.push_str("?immutable=1");
    std::ffi::CString::new(out).map_err(|_| "database path contains NUL".to_owned())
}

/// A text cell of a row: `(column name, value)`.
pub(crate) type TextCell = (String, String);

/// Reads the text cells of every row of every table (at most `max_rows` rows per table) of
/// the database at `path`, read-only and without locking (see the module docs).
pub(crate) fn read_text_cells(path: &Path, max_rows: usize) -> Result<Vec<TextCell>, String> {
    let api = Api::load()?;
    let uri = uri(path)?;
    let mut db: *mut Db = std::ptr::null_mut();
    // SAFETY: `uri` is NUL-terminated; `db` is a valid out pointer; no VFS name.
    let rc = unsafe {
        (api.open)(
            uri.as_ptr(),
            &mut db,
            SQLITE_OPEN_READONLY | SQLITE_OPEN_URI,
            std::ptr::null(),
        )
    };
    let conn = Conn { api: &api, db };
    if rc != SQLITE_OK {
        return Err(format!("cannot open the database (SQLite error {rc})"));
    }
    let tables = conn.query(
        "SELECT name FROM sqlite_master WHERE type = 'table'",
        10_000,
    )?;
    let mut out = Vec::new();
    for (_, table) in tables {
        let sql = format!("SELECT * FROM \"{}\"", table.replace('"', "\"\""));
        out.extend(conn.query(&sql, max_rows)?);
    }
    Ok(out)
}

/// An open connection, closed on drop.
struct Conn<'a> {
    api: &'a Api,
    db: *mut Db,
}

impl Drop for Conn<'_> {
    fn drop(&mut self) {
        // SAFETY: `db` came from `sqlite3_open_v2` (null is allowed) and every statement is
        // finalized before; closed once.
        let _ = unsafe { (self.api.close)(self.db) };
    }
}

impl Conn<'_> {
    /// Text cells of the first `max_rows` rows of `sql`.
    fn query(&self, sql: &str, max_rows: usize) -> Result<Vec<TextCell>, String> {
        let a = self.api;
        let sql_c = std::ffi::CString::new(sql).map_err(|_| "SQL contains NUL".to_owned())?;
        let mut stmt: *mut Stmt = std::ptr::null_mut();
        // SAFETY: open connection; NUL-terminated SQL (-1 = up to the NUL); valid out pointer.
        let rc =
            unsafe { (a.prepare)(self.db, sql_c.as_ptr(), -1, &mut stmt, std::ptr::null_mut()) };
        if rc != SQLITE_OK {
            return Err(format!("cannot prepare a query (SQLite error {rc})"));
        }
        let _fin = Finalizer { api: a, stmt };
        // SAFETY: `stmt` is a prepared statement until `_fin` finalizes it.
        let ncol = unsafe { (a.column_count)(stmt) };
        let names: Vec<String> = (0..ncol)
            .map(|i| {
                // SAFETY: valid statement and column index; the result is NUL-terminated
                // UTF-8 owned by SQLite (copied at once) or null.
                let p = unsafe { (a.column_name)(stmt, i) };
                if p.is_null() {
                    String::new()
                } else {
                    // SAFETY: non-null NUL-terminated string valid until the next call.
                    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
                }
            })
            .collect();
        let mut out = Vec::new();
        for _ in 0..max_rows {
            // SAFETY: valid statement.
            match unsafe { (a.step)(stmt) } {
                SQLITE_ROW => {}
                SQLITE_DONE => break,
                rc => return Err(format!("cannot read the database (SQLite error {rc})")),
            }
            for (i, name) in names.iter().enumerate() {
                let i = i as c_int;
                // SAFETY: valid statement positioned on a row; valid column index.
                if unsafe { (a.column_type)(stmt, i) } != SQLITE_TEXT {
                    continue;
                }
                // SAFETY: as above; `column_text` before `column_bytes` (SQLite's rule); the
                // buffer holds `len` bytes until the next step.
                let p = unsafe { (a.column_text)(stmt, i) };
                // SAFETY: as above.
                let len = unsafe { (a.column_bytes)(stmt, i) };
                if p.is_null() || len <= 0 {
                    continue;
                }
                // SAFETY: `p` points to `len` readable bytes (see above).
                let bytes = unsafe { std::slice::from_raw_parts(p, len as usize) };
                out.push((name.clone(), String::from_utf8_lossy(bytes).into_owned()));
            }
        }
        Ok(out)
    }
}

struct Finalizer<'a> {
    api: &'a Api,
    stmt: *mut Stmt,
}

impl Drop for Finalizer<'_> {
    fn drop(&mut self) {
        // SAFETY: a statement prepared on a still-open connection, finalized once.
        let _ = unsafe { (self.api.finalize)(self.stmt) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uris() {
        let u = uri(Path::new(r"C:\Users\A B\x#1%?.db")).unwrap();
        assert_eq!(
            u.to_str().unwrap(),
            "file:/C:/Users/A%20B/x%231%25%3f.db?immutable=1"
        );
    }

    #[test]
    fn missing_database_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        // Read-only open never creates a file.
        let p = dir.path().join("none.db");
        assert!(read_text_cells(&p, 10).is_err());
        assert!(!p.exists());
    }

    #[test]
    fn reads_a_database_written_by_hand() {
        // A minimal valid SQLite file: one table `roots(id INTEGER, root_path TEXT)` with one
        // row, built byte by byte (page size 512, no WAL).
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t.db");
        std::fs::write(&p, tiny_db("roots", "C:\\Sync\\Mirror")).unwrap();
        let cells = read_text_cells(&p, 10).unwrap();
        assert!(
            cells.contains(&("root_path".to_owned(), "C:\\Sync\\Mirror".to_owned())),
            "{cells:?}"
        );
    }

    /// Builds a two-page SQLite database with `CREATE TABLE <table>(id INTEGER, root_path
    /// TEXT)` and one row `(1, value)`.
    fn tiny_db(table: &str, value: &str) -> Vec<u8> {
        const PAGE: usize = 512;
        let sql = format!("CREATE TABLE {table}(id INTEGER, root_path TEXT)");
        // sqlite_master row: type, name, tbl_name, rootpage, sql.
        let cols: [(&[u8], bool); 5] = [
            (b"table", true),
            (table.as_bytes(), true),
            (table.as_bytes(), true),
            (&[2], false),
            (sql.as_bytes(), true),
        ];
        let master = record(&cols);
        let row = record(&[(&[1], false), (value.as_bytes(), true)]);
        let mut db = vec![0u8; PAGE * 2];
        let h = &mut db[..100];
        h[..16].copy_from_slice(b"SQLite format 3\0");
        h[16..18].copy_from_slice(&(PAGE as u16).to_be_bytes());
        h[18] = 1;
        h[19] = 1;
        h[21] = 64;
        h[22] = 32;
        h[23] = 32;
        h[24..28].copy_from_slice(&1u32.to_be_bytes()); // change counter
        h[28..32].copy_from_slice(&2u32.to_be_bytes()); // page count
        h[40..44].copy_from_slice(&1u32.to_be_bytes()); // schema cookie
        h[44..48].copy_from_slice(&4u32.to_be_bytes()); // schema format
        h[56..60].copy_from_slice(&1u32.to_be_bytes()); // UTF-8
        h[92..96].copy_from_slice(&1u32.to_be_bytes()); // version-valid-for
        h[96..100].copy_from_slice(&3_045_000u32.to_be_bytes());
        leaf(&mut db[..PAGE], 100, &master);
        leaf(&mut db[PAGE..], 0, &row);
        db
    }

    /// Writes a table leaf page with one cell (rowid 1) at the end of the page.
    fn leaf(page: &mut [u8], off: usize, rec: &[u8]) {
        let mut cell = vec![rec.len() as u8, 1];
        assert!(rec.len() < 128);
        cell.extend_from_slice(rec);
        let start = page.len() - cell.len();
        page[start..].copy_from_slice(&cell);
        page[off] = 13; // table leaf
        page[off + 3..off + 5].copy_from_slice(&1u16.to_be_bytes());
        page[off + 5..off + 7].copy_from_slice(&(start as u16).to_be_bytes());
        page[off + 8..off + 10].copy_from_slice(&(start as u16).to_be_bytes());
    }

    /// A record of small integers (1 byte) and short texts.
    fn record(cols: &[(&[u8], bool)]) -> Vec<u8> {
        let types: Vec<u8> = cols
            .iter()
            .map(|(v, text)| {
                if *text {
                    let t = v.len() * 2 + 13;
                    assert!(t < 128);
                    t as u8
                } else {
                    1
                }
            })
            .collect();
        let mut out = vec![(types.len() + 1) as u8];
        out.extend_from_slice(&types);
        for (v, _) in cols {
            out.extend_from_slice(v);
        }
        out
    }
}
