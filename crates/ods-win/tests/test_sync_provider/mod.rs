//! A minimal Cloud Files sync provider for integration tests (M4-07, spec §15).
//!
//! [`TestSyncRoot::new`] registers a fresh temp folder as a sync root (`CfRegisterSyncRoot`)
//! under a unique provider name, connects to it (`CfConnectSyncRoot`) with a `FETCH_DATA`
//! callback that serves a deterministic byte pattern from memory, and offers helpers to create
//! placeholders in every state the online-only feature cares about. The test process itself
//! plays the sync engine: [`TestSyncRoot::provider_sweep`] dehydrates unpinned, in-sync files the
//! way a real provider (OneDrive) does after it notices the pin change.
//!
//! Cleanup is a `Drop` guard: the contents are deleted while still connected, then the root is
//! disconnected and unregistered and the folder removed, also when a test panics. Nothing
//! outside the temp folder is touched.
#![allow(dead_code, clippy::print_stdout, clippy::print_stderr)]

use std::ffi::c_void;
use std::mem::{offset_of, size_of};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{HANDLE, NTSTATUS};
use windows::Win32::Storage::CloudFilters::*;
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_BASIC_INFO,
};
use windows::core::{GUID, PCWSTR};

/// Bytes served for offset `i` of any online-only file.
pub fn pattern_byte(i: i64) -> u8 {
    (i.wrapping_mul(31).wrapping_add(7) & 0xFF) as u8
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn wide_str(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn now_filetime() -> i64 {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    116_444_736_000_000_000 + (d.as_nanos() / 100) as i64
}

/// Shared with the `FETCH_DATA` callback through the connection's callback context.
struct ProviderCtx {
    /// Fetches requested by this test process (hydration caused by our own code).
    own_fetches: AtomicU64,
    /// Fetches requested by any process.
    all_fetches: AtomicU64,
}

const STATUS_SUCCESS: NTSTATUS = NTSTATUS(0);
const STATUS_UNSUCCESSFUL: NTSTATUS = NTSTATUS(0xC000_0001_u32 as i32);

unsafe extern "system" fn on_fetch_data(
    info: *const CF_CALLBACK_INFO,
    params: *const CF_CALLBACK_PARAMETERS,
) {
    // SAFETY: cldflt passes valid pointers for the duration of the callback.
    let (info, fetch) = unsafe { (&*info, (*params).Anonymous.FetchData) };
    // SAFETY: the context is the `ProviderCtx` boxed by `TestSyncRoot`, alive while connected.
    let ctx = unsafe { &*(info.CallbackContext as *const ProviderCtx) };
    ctx.all_fetches.fetch_add(1, Ordering::SeqCst);
    // SAFETY: `ProcessInfo` is set because the root is connected with REQUIRE_PROCESS_INFO.
    let pid = (!info.ProcessInfo.is_null()).then(|| unsafe { (*info.ProcessInfo).ProcessId });
    if pid == Some(std::process::id()) {
        ctx.own_fetches.fetch_add(1, Ordering::SeqCst);
    }
    let end = fetch.RequiredFileOffset + fetch.RequiredLength;
    let mut off = fetch.RequiredFileOffset;
    while off < end {
        let len = (end - off).min(1 << 20);
        let buf: Vec<u8> = (off..off + len).map(pattern_byte).collect();
        if transfer(info, off, &buf, STATUS_SUCCESS).is_err() {
            let _ = transfer(info, off, &[], STATUS_UNSUCCESSFUL);
            return;
        }
        off += len;
    }
}

fn transfer(
    info: &CF_CALLBACK_INFO,
    offset: i64,
    data: &[u8],
    status: NTSTATUS,
) -> windows::core::Result<()> {
    let op = CF_OPERATION_INFO {
        StructSize: size_of::<CF_OPERATION_INFO>() as u32,
        Type: CF_OPERATION_TYPE_TRANSFER_DATA,
        ConnectionKey: info.ConnectionKey,
        TransferKey: info.TransferKey,
        CorrelationVector: std::ptr::null(),
        SyncStatus: std::ptr::null(),
        RequestKey: info.RequestKey,
    };
    let mut params = CF_OPERATION_PARAMETERS {
        ParamSize: (offset_of!(CF_OPERATION_PARAMETERS, Anonymous)
            + size_of::<CF_OPERATION_PARAMETERS_0_0>()) as u32,
        Anonymous: CF_OPERATION_PARAMETERS_0 {
            TransferData: CF_OPERATION_PARAMETERS_0_0 {
                Flags: CF_OPERATION_TRANSFER_DATA_FLAG_NONE,
                CompletionStatus: status,
                Buffer: data.as_ptr().cast(),
                Offset: offset,
                Length: data.len() as i64,
            },
        },
    };
    // SAFETY: both structs are fully initialized and `data` outlives the call.
    unsafe { CfExecute(&op, &mut params) }
}

static CALLBACKS: [CF_CALLBACK_REGISTRATION; 2] = [
    CF_CALLBACK_REGISTRATION {
        Type: CF_CALLBACK_TYPE_FETCH_DATA,
        Callback: Some(on_fetch_data),
    },
    CF_CALLBACK_REGISTRATION {
        Type: CF_CALLBACK_TYPE_NONE,
        Callback: None,
    },
];

/// Why the provider could not be set up.
#[derive(Debug)]
pub enum SetupError {
    /// The Cloud Files filter (cldflt) or API is not available: skip the test.
    Unavailable(String),
    /// Anything else: fail the test.
    Failed(String),
}

/// A registered and connected temporary sync root. See the [module docs](self).
pub struct TestSyncRoot {
    /// The sync root folder (a plain drive path, no `\\?\`).
    pub root: PathBuf,
    tmp: Option<tempfile::TempDir>,
    ctx: Box<ProviderCtx>,
    key: Option<CF_CONNECTION_KEY>,
    registered: bool,
}

fn hr(e: &windows::core::Error) -> String {
    format!("0x{:08X} {}", e.code().0 as u32, e.message().trim())
}

impl TestSyncRoot {
    /// Registers and connects a new temp sync root.
    pub fn new() -> Result<Self, SetupError> {
        let tmp = tempfile::Builder::new()
            .prefix("ods-cf-test-")
            .tempdir()
            .map_err(|e| SetupError::Failed(format!("tempdir: {e}")))?;
        let root = tmp.path().to_path_buf();
        let mut s = Self {
            root,
            tmp: Some(tmp),
            ctx: Box::new(ProviderCtx {
                own_fetches: AtomicU64::new(0),
                all_fetches: AtomicU64::new(0),
            }),
            key: None,
            registered: false,
        };

        let mut rnd = [0u8; 16];
        ods_win::rng::fill_random(&mut rnd).map_err(|e| SetupError::Failed(e.to_string()))?;
        let name = wide_str(&format!(
            "OpenDiskSaverTest-{}",
            ods_win::rng::hex(&rnd[..4])
        ));
        let version = wide_str("1.0");
        let identity = b"ods-test-root";
        let reg = CF_SYNC_REGISTRATION {
            StructSize: size_of::<CF_SYNC_REGISTRATION>() as u32,
            ProviderName: PCWSTR(name.as_ptr()),
            ProviderVersion: PCWSTR(version.as_ptr()),
            SyncRootIdentity: identity.as_ptr().cast(),
            SyncRootIdentityLength: identity.len() as u32,
            FileIdentity: std::ptr::null(),
            FileIdentityLength: 0,
            ProviderId: GUID::from_u128(u128::from_le_bytes(rnd)),
        };
        let policies = CF_SYNC_POLICIES {
            StructSize: size_of::<CF_SYNC_POLICIES>() as u32,
            Hydration: CF_HYDRATION_POLICY {
                Primary: CF_HYDRATION_POLICY_FULL,
                Modifier: CF_HYDRATION_POLICY_MODIFIER_NONE,
            },
            Population: CF_POPULATION_POLICY {
                Primary: CF_POPULATION_POLICY_ALWAYS_FULL,
                Modifier: CF_POPULATION_POLICY_MODIFIER_NONE,
            },
            InSync: CF_INSYNC_POLICY_TRACK_ALL,
            HardLink: CF_HARDLINK_POLICY_NONE,
            PlaceholderManagement: CF_PLACEHOLDER_MANAGEMENT_POLICY_DEFAULT,
        };
        let wroot = wide(&s.root);
        let register = || {
            // SAFETY: all pointers are valid NUL-terminated strings / buffers for the call.
            unsafe {
                CfRegisterSyncRoot(
                    PCWSTR(wroot.as_ptr()),
                    &reg,
                    &policies,
                    CF_REGISTER_FLAG_MARK_IN_SYNC_ON_ROOT
                        | CF_REGISTER_FLAG_DISABLE_ON_DEMAND_POPULATION_ON_ROOT,
                )
            }
        };
        // The first use on a machine starts the filter on demand (CI runners); until it is
        // ready, registering fails with ERROR_NOT_FOUND.
        let mut result = register();
        for _ in 0..20 {
            match &result {
                Err(e) if e.code().0 as u32 == 0x8007_0490 => {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    result = register();
                }
                _ => break,
            }
        }
        if let Err(e) = result {
            return Err(classify_setup_error("CfRegisterSyncRoot", &e));
        }
        s.registered = true;

        let ctx_ptr: *const ProviderCtx = &*s.ctx;
        // SAFETY: the callback table is static; the context lives in `s.ctx` (boxed, stable
        // address) until after disconnecting in `Drop`.
        let key = unsafe {
            CfConnectSyncRoot(
                PCWSTR(wroot.as_ptr()),
                CALLBACKS.as_ptr(),
                Some(ctx_ptr.cast::<c_void>()),
                CF_CONNECT_FLAG_REQUIRE_PROCESS_INFO | CF_CONNECT_FLAG_REQUIRE_FULL_FILE_PATH,
            )
        }
        .map_err(|e| classify_setup_error("CfConnectSyncRoot", &e))?;
        s.key = Some(key);
        Ok(s)
    }

    /// Path of `rel` inside the root.
    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// Fetches (hydration requests) caused by this test process so far.
    pub fn own_fetches(&self) -> u64 {
        self.ctx.own_fetches.load(Ordering::SeqCst)
    }

    /// Fetches by any process so far.
    pub fn all_fetches(&self) -> u64 {
        self.ctx.all_fetches.load(Ordering::SeqCst)
    }

    /// Creates online-only (dehydrated, in-sync) placeholders: files of the given sizes and
    /// folders (`None`) under the folder `parent_rel` ("" for the root).
    pub fn create_placeholders(&self, parent_rel: &str, entries: &[(&str, Option<i64>)]) {
        let base = wide(&self.path(parent_rel));
        let names: Vec<Vec<u16>> = entries.iter().map(|(n, _)| wide_str(n)).collect();
        let t = now_filetime();
        let mut infos: Vec<CF_PLACEHOLDER_CREATE_INFO> = entries
            .iter()
            .zip(&names)
            .map(|((n, size), w)| {
                let dir = size.is_none();
                CF_PLACEHOLDER_CREATE_INFO {
                    RelativeFileName: PCWSTR(w.as_ptr()),
                    FsMetadata: CF_FS_METADATA {
                        BasicInfo: FILE_BASIC_INFO {
                            CreationTime: t,
                            LastAccessTime: t,
                            LastWriteTime: t,
                            ChangeTime: t,
                            FileAttributes: if dir {
                                FILE_ATTRIBUTE_DIRECTORY.0
                            } else {
                                FILE_ATTRIBUTE_NORMAL.0
                            },
                        },
                        FileSize: size.unwrap_or(0),
                    },
                    FileIdentity: n.as_ptr().cast(),
                    FileIdentityLength: n.len() as u32,
                    Flags: if dir {
                        CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC
                            | CF_PLACEHOLDER_CREATE_FLAG_DISABLE_ON_DEMAND_POPULATION
                    } else {
                        CF_PLACEHOLDER_CREATE_FLAG_MARK_IN_SYNC
                    },
                    Result: windows::core::HRESULT(0),
                    CreateUsn: 0,
                }
            })
            .collect();
        // SAFETY: `infos` points into `names`/`entries`, which outlive the call.
        unsafe {
            CfCreatePlaceholders(PCWSTR(base.as_ptr()), &mut infos, CF_CREATE_FLAG_NONE, None)
        }
        .unwrap_or_else(|e| panic!("CfCreatePlaceholders: {}", hr(&e)));
        for (i, (n, _)) in infos.iter().zip(entries) {
            assert!(i.Result.is_ok(), "placeholder {n}: {:?}", i.Result);
        }
    }

    /// Writes a plain (non-placeholder) file of `size` bytes.
    pub fn write_plain(&self, rel: &str, size: usize) -> PathBuf {
        let p = self.path(rel);
        let data: Vec<u8> = (0..size as i64).map(pattern_byte).collect();
        std::fs::write(&p, data).expect("write");
        p
    }

    /// Writes a file and converts it to a hydrated placeholder, in sync if `in_sync`.
    pub fn write_local(&self, rel: &str, size: usize, in_sync: bool) -> PathBuf {
        let p = self.write_plain(rel, size);
        self.convert(&p, in_sync);
        p
    }

    /// Creates a plain folder and converts it to an in-sync placeholder folder.
    pub fn mkdir_placeholder(&self, rel: &str) -> PathBuf {
        let p = self.path(rel);
        std::fs::create_dir(&p).expect("mkdir");
        self.convert(&p, true);
        p
    }

    fn convert(&self, p: &Path, in_sync: bool) {
        let f = open_rw(p);
        let id = p.file_name().unwrap().as_encoded_bytes();
        let mut flags = CF_CONVERT_FLAG_NONE;
        if in_sync {
            flags |= CF_CONVERT_FLAG_MARK_IN_SYNC;
        }
        if p.is_dir() {
            flags |= CF_CONVERT_FLAG_ALWAYS_FULL;
        }
        // SAFETY: valid handle; identity buffer outlives the call.
        unsafe {
            CfConvertToPlaceholder(
                HANDLE(f.as_raw_handle()),
                Some(id.as_ptr().cast()),
                id.len() as u32,
                flags,
                None,
                None,
            )
        }
        .unwrap_or_else(|e| panic!("CfConvertToPlaceholder {}: {}", p.display(), hr(&e)));
    }

    /// Sets the pin state directly (as the user would in Explorer).
    pub fn set_pin(&self, p: &Path, state: CF_PIN_STATE, flags: CF_SET_PIN_FLAGS) {
        let f = open_rw(p);
        // SAFETY: valid handle.
        unsafe { CfSetPinState(HANDLE(f.as_raw_handle()), state, flags, None) }
            .unwrap_or_else(|e| panic!("CfSetPinState {}: {}", p.display(), hr(&e)));
    }

    /// Marks a placeholder in sync or not.
    pub fn set_in_sync(&self, p: &Path, in_sync: bool) {
        let f = open_rw(p);
        let state = if in_sync {
            CF_IN_SYNC_STATE_IN_SYNC
        } else {
            CF_IN_SYNC_STATE_NOT_IN_SYNC
        };
        // SAFETY: valid handle.
        unsafe {
            CfSetInSyncState(
                HANDLE(f.as_raw_handle()),
                state,
                CF_SET_IN_SYNC_FLAG_NONE,
                None,
            )
        }
        .unwrap_or_else(|e| panic!("CfSetInSyncState {}: {}", p.display(), hr(&e)));
    }

    /// Plays the sync engine: dehydrates every file below the root whose pin state is
    /// `UNPINNED`, that is in sync and still has data on disk. Returns the files dehydrated and
    /// the ones that failed (e.g. because another handle has them open).
    pub fn provider_sweep(&self) -> (Vec<PathBuf>, Vec<(PathBuf, String)>) {
        let mut done = Vec::new();
        let mut failed = Vec::new();
        let mut stack = vec![self.root.clone()];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(&dir).expect("read_dir").flatten() {
                let p = e.path();
                let ft = e.file_type().expect("file_type");
                if ft.is_dir() {
                    stack.push(p);
                    continue;
                }
                let Some(info) = raw_placeholder_info(&p) else {
                    continue;
                };
                if info.PinState != CF_PIN_STATE_UNPINNED
                    || info.InSyncState != CF_IN_SYNC_STATE_IN_SYNC
                    || info.OnDiskDataSize == 0
                {
                    continue;
                }
                let r = std::fs::OpenOptions::new()
                    .write(true)
                    .share_mode(0x7)
                    .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS
                    .open(&p)
                    .map_err(|e| e.to_string())
                    .and_then(|f| {
                        // SAFETY: valid handle.
                        unsafe {
                            CfDehydratePlaceholder(
                                HANDLE(f.as_raw_handle()),
                                0,
                                -1,
                                CF_DEHYDRATE_FLAG_NONE,
                                None,
                            )
                        }
                        .map_err(|e| hr(&e))
                    });
                match r {
                    Ok(()) => done.push(p),
                    Err(e) => failed.push((p, e)),
                }
            }
        }
        (done, failed)
    }
}

/// `CfGetPlaceholderInfo` through a read-attributes handle; `None` for non-placeholders.
pub fn raw_placeholder_info(p: &Path) -> Option<CF_PLACEHOLDER_STANDARD_INFO> {
    let f = std::fs::OpenOptions::new()
        .access_mode(0x80) // FILE_READ_ATTRIBUTES
        .share_mode(0x7)
        .custom_flags(0x0200_0000 | 0x0020_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
        .open(p)
        .ok()?;
    let mut buf = vec![0u64; 512];
    // SAFETY: valid handle; buffer is writable and large enough for the fixed part.
    let r = unsafe {
        CfGetPlaceholderInfo(
            HANDLE(f.as_raw_handle()),
            CF_PLACEHOLDER_INFO_STANDARD,
            buf.as_mut_ptr().cast(),
            (buf.len() * 8) as u32,
            None,
        )
    };
    if let Err(e) = r
        && e.code().0 as u32 != 0x8007_00EA
    {
        return None;
    }
    // SAFETY: the buffer holds a CF_PLACEHOLDER_STANDARD_INFO (8-byte aligned u64 storage).
    Some(unsafe { *(buf.as_ptr() as *const CF_PLACEHOLDER_STANDARD_INFO) })
}

fn open_rw(p: &Path) -> std::fs::File {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(0x7)
        .custom_flags(0x0200_0000 | 0x0020_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
        .open(p)
        .unwrap_or_else(|e| panic!("open {}: {e}", p.display()))
}

fn classify_setup_error(op: &str, e: &windows::core::Error) -> SetupError {
    let code = (e.code().0 as u32) & 0xFFFF;
    let msg = format!("{op}: {}", hr(e));
    // ERROR_NOT_SUPPORTED, ERROR_CLOUD_FILE_NOT_SUPPORTED, ERROR_CLOUD_FILE_PROVIDER_NOT_RUNNING
    // (filter not attached), ERROR_INVALID_FUNCTION, ERROR_FILE_SYSTEM_LIMITATION (non-NTFS),
    // ERROR_NOT_A_CLOUD_SYNC_ROOT.
    if matches!(code, 1 | 50 | 362 | 379 | 405 | 665) || e.code().0 as u32 == 0x8007_007E {
        SetupError::Unavailable(msg)
    } else {
        SetupError::Failed(msg)
    }
}

impl Drop for TestSyncRoot {
    fn drop(&mut self) {
        // Delete the contents while connected (placeholders of a disconnected root may refuse).
        if let Ok(rd) = std::fs::read_dir(&self.root) {
            for e in rd.flatten() {
                let p = e.path();
                let r = if e.file_type().is_ok_and(|t| t.is_dir()) {
                    std::fs::remove_dir_all(&p)
                } else {
                    std::fs::remove_file(&p)
                };
                if let Err(err) = r {
                    eprintln!("cleanup: could not remove {}: {err}", p.display());
                }
            }
        }
        if let Some(key) = self.key.take() {
            // SAFETY: a key from CfConnectSyncRoot, disconnected once.
            if let Err(e) = unsafe { CfDisconnectSyncRoot(key) } {
                eprintln!("cleanup: CfDisconnectSyncRoot: {}", hr(&e));
            }
        }
        if self.registered {
            let w = wide(&self.root);
            // SAFETY: NUL-terminated path.
            if let Err(e) = unsafe { CfUnregisterSyncRoot(PCWSTR(w.as_ptr())) } {
                eprintln!("cleanup: CfUnregisterSyncRoot: {}", hr(&e));
            }
        }
        if let Some(t) = self.tmp.take()
            && let Err(e) = t.close()
        {
            eprintln!("cleanup: removing the temp root: {e}");
        }
    }
}

/// Sets up a provider or returns `None` (printing why) when Cloud Files is unavailable.
pub fn provider_or_skip() -> Option<TestSyncRoot> {
    match TestSyncRoot::new() {
        Ok(r) => Some(r),
        Err(SetupError::Unavailable(m)) => {
            eprintln!("SKIPPED: Cloud Files (cldflt) is not available here: {m}");
            None
        }
        Err(SetupError::Failed(m)) => panic!("test sync provider setup failed: {m}"),
    }
}
