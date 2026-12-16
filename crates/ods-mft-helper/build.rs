//! Linker settings of `ods-mft-helper.exe` (MSVC only; no extra tools or crates). All of
//! them are applied to this package's binary target only (`rustc-link-arg-bins`), so neither
//! the rest of the workspace nor any test harness is affected.
//!
//! - Embeds a `requireAdministrator` UAC manifest.
//! - Links the C runtime statically (`libcmt` / `libvcruntime` / `libucrt` instead of
//!   `msvcrt` / `vcruntime` / `ucrt`). The helper runs elevated; `VCRUNTIME140.dll` is not a
//!   KnownDLL, so a dynamically linked CRT would be looked up next to the executable first
//!   and a planted copy would run elevated. With a static CRT the binary imports only
//!   system DLLs and API sets.
//! - `/DEPENDENTLOADFLAG:0x800` (`LOAD_LIBRARY_SEARCH_SYSTEM32`): the loader resolves the
//!   helper's static imports from System32 only, never from the application directory.
//! - `/guard:cf`: Control Flow Guard for the image (the static CRT is CFG-instrumented). Rust
//!   code itself is only instrumented when it is compiled with `-C control-flow-guard`,
//!   which a build script cannot set for one package; release builds should pass it in
//!   `RUSTFLAGS`.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let windows = std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    let msvc = std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc");
    if !(windows && msvc) {
        return;
    }
    let args = [
        "/MANIFEST:EMBED",
        "/MANIFESTUAC:level='requireAdministrator' uiAccess='false'",
        // Static CRT: drop the DLL import libraries (release and debug flavours) …
        "/NODEFAULTLIB:msvcrt.lib",
        "/NODEFAULTLIB:msvcrtd.lib",
        "/NODEFAULTLIB:vcruntime.lib",
        "/NODEFAULTLIB:vcruntimed.lib",
        "/NODEFAULTLIB:ucrt.lib",
        "/NODEFAULTLIB:ucrtd.lib",
        // … and link the static libraries instead.
        "/DEFAULTLIB:libcmt.lib",
        "/DEFAULTLIB:libvcruntime.lib",
        "/DEFAULTLIB:libucrt.lib",
        "/DEPENDENTLOADFLAG:0x800",
        "/guard:cf",
    ];
    for arg in args {
        println!("cargo:rustc-link-arg-bins={arg}");
    }
}
