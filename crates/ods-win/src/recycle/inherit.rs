//! Permissions of restored items.
//!
//! When the shell recycles an item it replaces the ACEs the item inherited from its folder by
//! those of `$Recycle.Bin\<SID>` (SYSTEM, Administrators and the user), throughout a folder's
//! contents. Explicit ACEs and protected DACLs (inheritance switched off) are left alone.
//! Renaming the item back keeps that state, so other users and services would lose access.
//! [`reinherit`] does what Explorer's "Restore" does: the inherited ACEs are computed again
//! from the folder the item is in now; explicit ACEs stay.
//!
//! Each object is written through its own handle (no propagation by the OS), top-down, and
//! links are never followed: a junction gets its own DACL back, its target is not touched.
//! A protected DACL ends the descent, because the shell did not change anything below it.

use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::HANDLE;
use windows::Win32::Security::{
    CreatePrivateObjectSecurityEx, DACL_SECURITY_INFORMATION, DestroyPrivateObjectSecurity,
    GENERIC_MAPPING, GROUP_SECURITY_INFORMATION, GetKernelObjectSecurity,
    GetSecurityDescriptorControl, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    SE_DACL_AUTO_INHERIT_REQ, SE_DACL_PROTECTED, SEF_AVOID_OWNER_CHECK, SEF_AVOID_PRIVILEGE_CHECK,
    SEF_DACL_AUTO_INHERIT, SetKernelObjectSecurity, SetSecurityDescriptorControl,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ALL_ACCESS, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE,
    FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, READ_CONTROL, WRITE_DAC,
};

/// Result of [`reinherit`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Reinherited {
    /// Objects whose inherited permissions were computed again.
    pub updated: u64,
    /// Objects (or folder listings) that could not be processed.
    pub failed: u64,
}

/// A self-relative security descriptor (owner, group, DACL), aligned for the API.
struct Descriptor(Vec<u64>);

impl Descriptor {
    fn as_psd(&self) -> PSECURITY_DESCRIPTOR {
        PSECURITY_DESCRIPTOR(self.0.as_ptr().cast::<c_void>().cast_mut())
    }

    fn read(f: &File) -> io::Result<Self> {
        let what =
            (OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION).0;
        let mut buf = vec![0u64; 64];
        loop {
            let bytes = (buf.len() * 8) as u32;
            let mut needed = 0u32;
            // SAFETY: valid handle with READ_CONTROL; the buffer has `bytes` writable bytes.
            let r = unsafe {
                GetKernelObjectSecurity(
                    raw(f),
                    what,
                    Some(PSECURITY_DESCRIPTOR(buf.as_mut_ptr().cast())),
                    bytes,
                    &mut needed,
                )
            };
            match r {
                Ok(()) => return Ok(Self(buf)),
                Err(_) if needed > bytes => buf.resize((needed as usize).div_ceil(8), 0),
                Err(e) => return Err(e.into()),
            }
        }
    }

    fn is_protected(&self) -> io::Result<bool> {
        let (mut control, mut revision) = (0u16, 0u32);
        // SAFETY: valid descriptor; out pointers are writable.
        unsafe { GetSecurityDescriptorControl(self.as_psd(), &mut control, &mut revision) }?;
        Ok(control & SE_DACL_PROTECTED.0 != 0)
    }
}

fn raw(f: &File) -> HANDLE {
    HANDLE(f.as_raw_handle())
}

/// Opens the object itself (a link, not its target) for metadata access only.
fn open(path: &Path, access: u32) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access | READ_CONTROL.0 | FILE_READ_ATTRIBUTES.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)
}

/// Computes the DACL of the object at `path` again: its explicit ACEs plus what it inherits
/// from `parent`. Returns whether it is a real folder whose contents must follow, `None` if
/// its DACL is protected (nothing done).
fn reinherit_one(path: &Path, parent: &Descriptor) -> io::Result<Option<bool>> {
    let f = open(path, WRITE_DAC.0)?;
    let own = Descriptor::read(&f)?;
    if own.is_protected()? {
        return Ok(None);
    }
    // From the attributes: `is_dir()` is false for a junction, which inherits like a folder.
    let attrs = f.metadata()?.file_attributes();
    let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
    let is_link = attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
    let mapping = GENERIC_MAPPING {
        GenericRead: FILE_GENERIC_READ.0,
        GenericWrite: FILE_GENERIC_WRITE.0,
        GenericExecute: FILE_GENERIC_EXECUTE.0,
        GenericAll: FILE_ALL_ACCESS.0,
    };
    let mut new = PSECURITY_DESCRIPTOR::default();
    // SAFETY: both descriptors are valid for the call; `new` is writable and freed below. The
    // inherited ACEs of the creator descriptor are dropped by SEF_DACL_AUTO_INHERIT.
    unsafe {
        CreatePrivateObjectSecurityEx(
            Some(parent.as_psd()),
            Some(own.as_psd()),
            &mut new,
            None,
            is_dir,
            SEF_DACL_AUTO_INHERIT | SEF_AVOID_PRIVILEGE_CHECK | SEF_AVOID_OWNER_CHECK,
            None,
            &mapping,
        )
    }?;
    // SAFETY: `new` was just created; valid handle with WRITE_DAC; freed exactly once.
    let r = unsafe {
        // Without the request bit the file system drops the "auto-inherited" mark.
        let _ =
            SetSecurityDescriptorControl(new, SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERIT_REQ);
        let r = SetKernelObjectSecurity(raw(&f), DACL_SECURITY_INFORMATION, new);
        let _ = DestroyPrivateObjectSecurity(&new);
        r
    };
    r?;
    Ok(Some(is_dir && !is_link))
}

/// Gives the item at `path` (verbatim form) and everything in it the permissions inherited
/// from its folder. Best effort: an object that cannot be changed is counted and skipped.
pub(crate) fn reinherit(path: &Path) -> Reinherited {
    let mut out = Reinherited::default();
    let Some(parent) = path.parent() else {
        return out;
    };
    let mut folders: Vec<PathBuf> = Vec::new();
    let mut one = |p: PathBuf, parent: &Descriptor, folders: &mut Vec<PathBuf>| match reinherit_one(
        &p, parent,
    ) {
        Ok(None) => {}
        Ok(Some(descend)) => {
            out.updated += 1;
            if descend {
                folders.push(p);
            }
        }
        Err(_) => out.failed += 1,
    };
    match open(parent, 0).and_then(|f| Descriptor::read(&f)) {
        Ok(sd) => one(path.to_path_buf(), &sd, &mut folders),
        Err(_) => {
            return Reinherited {
                updated: 0,
                failed: 1,
            };
        }
    }
    let mut unlisted = 0;
    while let Some(dir) = folders.pop() {
        let listing = open(&dir, 0)
            .and_then(|f| Descriptor::read(&f))
            .and_then(|sd| Ok((sd, std::fs::read_dir(&dir)?)));
        let Ok((sd, entries)) = listing else {
            unlisted += 1;
            continue;
        };
        for e in entries {
            match e {
                Ok(e) => one(e.path(), &sd, &mut folders),
                Err(_) => unlisted += 1,
            }
        }
    }
    out.failed += unlisted;
    out
}
