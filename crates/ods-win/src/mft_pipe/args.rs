//! Command line of `ods-mft-helper.exe` and its strict validation.
//!
//! The helper runs elevated with arguments chosen by a non-elevated process, so every
//! argument is checked against a narrow grammar and anything unexpected is rejected:
//!
//! ```text
//! ods-mft-helper.exe --pipe \\.\pipe\OpenDiskSaver.mft.<32 hex> --client-pid <decimal>
//!                    --client-created <decimal> --user-sid S-1-<digits>-… --nonce <64 hex>
//! ```
//!
//! Exactly these five options, in this order, each exactly once. Decimals have no sign and
//! no leading zeros; hex is lower case. None of the values can contain spaces or quotes, so
//! the command line needs no quoting.

use std::ffi::OsString;
use std::fmt;
use std::io;

use ods_ipc::{NONCE_LEN, Nonce};
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows::Win32::Security::PSID;
use windows::core::{HSTRING, PWSTR};

use crate::pipe::is_canonical_sid_syntax;
use crate::rng::{fill_random, hex, unhex};

/// Prefix of every helper pipe name; followed by [`PIPE_ID_LEN`] random bytes in hex.
pub const PIPE_PREFIX: &str = r"\\.\pipe\OpenDiskSaver.mft.";

/// Random bytes in a pipe name.
pub const PIPE_ID_LEN: usize = 16;

/// Why the helper's arguments were rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgsError(&'static str);

impl fmt::Display for ArgsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid helper arguments: {}", self.0)
    }
}

impl std::error::Error for ArgsError {}

/// Everything the helper needs to know, passed on its command line.
#[derive(Clone, PartialEq, Eq)]
pub struct HelperArgs {
    /// Full pipe path, [`PIPE_PREFIX`] + 32 lower-case hex digits.
    pub pipe_name: String,
    /// Process id of the UI that launched the helper; the only accepted pipe client.
    pub client_pid: u32,
    /// Creation time (raw `FILETIME`) of that process, so the helper can tell it apart from
    /// a later process that reuses the PID.
    pub client_created: u64,
    /// String SID of the UI's user; the only SID granted access to the pipe.
    pub user_sid: String,
    /// Handshake nonce (see `ods_ipc`).
    pub nonce: Nonce,
}

impl fmt::Debug for HelperArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HelperArgs")
            .field("pipe_name", &self.pipe_name)
            .field("client_pid", &self.client_pid)
            .field("client_created", &self.client_created)
            .field("user_sid", &self.user_sid)
            .finish_non_exhaustive()
    }
}

impl HelperArgs {
    /// Fresh arguments for a helper serving `client_pid`: a random pipe name and nonce from
    /// the OS RNG, the creation time of process `client_pid` and the current user's SID.
    pub fn generate(client_pid: u32) -> io::Result<Self> {
        let mut id = [0u8; PIPE_ID_LEN];
        fill_random(&mut id)?;
        let mut nonce = [0u8; NONCE_LEN];
        fill_random(&mut nonce)?;
        let user_sid = crate::single_instance::current_user_sid().map_err(io::Error::from)?;
        let client_created = super::process::creation_time_of(client_pid)?;
        let args = Self {
            pipe_name: format!("{PIPE_PREFIX}{}", hex(&id)),
            client_pid,
            client_created,
            user_sid,
            nonce,
        };
        args.validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(args)
    }

    /// The argument vector (without the program name).
    pub fn to_args(&self) -> Vec<String> {
        vec![
            "--pipe".into(),
            self.pipe_name.clone(),
            "--client-pid".into(),
            self.client_pid.to_string(),
            "--client-created".into(),
            self.client_created.to_string(),
            "--user-sid".into(),
            self.user_sid.clone(),
            "--nonce".into(),
            hex(&self.nonce),
        ]
    }

    /// The arguments joined into one command-line string (for `ShellExecuteExW`). Safe
    /// without quoting because validated values contain no spaces or quotes.
    pub fn to_command_line(&self) -> Result<String, ArgsError> {
        self.validate()?;
        Ok(self.to_args().join(" "))
    }

    /// Parses the helper's arguments (without the program name).
    pub fn parse(args: &[OsString]) -> Result<Self, ArgsError> {
        let strs: Vec<&str> = args
            .iter()
            .map(|a| a.to_str().ok_or(ArgsError("non-Unicode argument")))
            .collect::<Result<_, _>>()?;
        let [o1, pipe, o2, pid, o3, created, o4, sid, o5, nonce] = strs.as_slice() else {
            return Err(ArgsError("expected exactly five options"));
        };
        if [*o1, *o2, *o3, *o4, *o5]
            != [
                "--pipe",
                "--client-pid",
                "--client-created",
                "--user-sid",
                "--nonce",
            ]
        {
            return Err(ArgsError("unexpected option"));
        }
        let client_pid = u32::try_from(parse_decimal(pid, "malformed client pid")?)
            .map_err(|_| ArgsError("malformed client pid"))?;
        let client_created = parse_decimal(created, "malformed client creation time")?;
        let nonce = unhex::<NONCE_LEN>(nonce).ok_or(ArgsError("malformed nonce"))?;
        let parsed = Self {
            pipe_name: (*pipe).to_owned(),
            client_pid,
            client_created,
            user_sid: (*sid).to_owned(),
            nonce,
        };
        parsed.validate()?;
        Ok(parsed)
    }

    /// Checks the pipe name, PID and SID.
    pub fn validate(&self) -> Result<(), ArgsError> {
        let id = self
            .pipe_name
            .strip_prefix(PIPE_PREFIX)
            .ok_or(ArgsError("pipe name has the wrong prefix"))?;
        unhex::<PIPE_ID_LEN>(id).ok_or(ArgsError("malformed pipe id"))?;
        if self.client_pid == 0 {
            return Err(ArgsError("client pid is zero"));
        }
        if self.client_created == 0 {
            return Err(ArgsError("client creation time is zero"));
        }
        if !is_canonical_sid(&self.user_sid) {
            return Err(ArgsError("malformed user SID"));
        }
        Ok(())
    }
}

/// A canonical unsigned decimal (`0` or no leading zeros, ASCII digits only, fits a u64).
fn parse_decimal(s: &str, what: &'static str) -> Result<u64, ArgsError> {
    let bad = ArgsError(what);
    if s.is_empty() || s.len() > 20 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad);
    }
    if s.len() > 1 && s.starts_with('0') {
        return Err(bad);
    }
    s.parse::<u64>().map_err(|_| bad)
}

/// `true` if `sid` is a syntactically canonical string SID that Windows accepts and formats
/// back to exactly the same string.
pub fn is_canonical_sid(sid: &str) -> bool {
    if !is_canonical_sid_syntax(sid) {
        return false;
    }
    let wide = HSTRING::from(sid);
    let mut psid = PSID::default();
    // SAFETY: `wide` is a valid NUL-terminated wide string; `psid` is a valid out pointer.
    if unsafe { ConvertStringSidToSidW(&wide, &mut psid) }.is_err() {
        return false;
    }
    let mut back = PWSTR::null();
    // SAFETY: `psid` is the valid SID allocated just above.
    let ok = unsafe { ConvertSidToStringSidW(psid, &mut back) }.is_ok();
    let same = ok && {
        // SAFETY: on success `back` is a NUL-terminated wide string.
        unsafe { back.to_string() }.is_ok_and(|s| s == sid)
    };
    if ok {
        // SAFETY: allocated with LocalAlloc by ConvertSidToStringSidW; freed once.
        let _ = unsafe { LocalFree(Some(HLOCAL(back.0.cast()))) };
    }
    // SAFETY: allocated with LocalAlloc by ConvertStringSidToSidW; freed once.
    let _ = unsafe { LocalFree(Some(HLOCAL(psid.0))) };
    same
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(v: &[String]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn generate_parse_roundtrip() {
        let me = std::process::id();
        let a = HelperArgs::generate(me).unwrap();
        assert!(a.pipe_name.starts_with(PIPE_PREFIX));
        assert_eq!(a.pipe_name.len(), PIPE_PREFIX.len() + 32);
        let b = HelperArgs::parse(&os(&a.to_args())).unwrap();
        assert_eq!(a, b);
        let line = a.to_command_line().unwrap();
        assert!(!line.contains('"'));
        assert_eq!(line.split(' ').count(), 10);
        assert_eq!(
            a.client_created,
            super::super::process::creation_time_of(me).unwrap()
        );
    }

    #[test]
    fn generate_is_random() {
        let a = HelperArgs::generate(std::process::id()).unwrap();
        let b = HelperArgs::generate(std::process::id()).unwrap();
        assert_ne!(a.pipe_name, b.pipe_name);
        assert_ne!(a.nonce, b.nonce);
    }

    #[test]
    fn rejects_anything_unexpected() {
        let good = HelperArgs::generate(std::process::id()).unwrap().to_args();
        assert!(HelperArgs::parse(&os(&good)).is_ok());
        let mutate = |i: usize, v: &str| {
            let mut a = good.clone();
            a[i] = v.to_owned();
            HelperArgs::parse(&os(&a))
        };
        let id = &good[1][PIPE_PREFIX.len()..];
        for (i, v) in [
            (0, "--pipe2"),
            (0, "--PIPE"),
            (1, r"\\.\pipe\other"),
            (
                1,
                &format!(r"\\.\pipe\OpenDiskSaver.mft.{}", id.to_uppercase()),
            ),
            (1, &format!(r"\\.\pipe\OpenDiskSaver.mft.{id}0")),
            (1, &format!(r"\\server\pipe\OpenDiskSaver.mft.{id}")),
            (1, r"\\.\C:"),
            (3, "0"),
            (3, "-1"),
            (3, "+5"),
            (3, "012"),
            (3, "4294967296"),
            (3, "12a"),
            (4, "--client-pid"),
            (5, "0"),
            (5, "-1"),
            (5, "0123"),
            (5, "18446744073709551616"),
            (5, "1e9"),
            (5, ""),
            (7, "S-1-5-21-1)(A;;GA;;;WD)"),
            (7, "WD"),
            (7, "S-1-5-21-01"),
            (7, ""),
            (9, &"A".repeat(64)),
            (9, &"0".repeat(63)),
            (9, &"0".repeat(66)),
        ] {
            assert!(mutate(i, v).is_err(), "accepted {i}={v:?}");
        }
        // Wrong order, missing or extra arguments.
        let mut swapped = good.clone();
        swapped.swap(0, 2);
        swapped.swap(1, 3);
        assert!(HelperArgs::parse(&os(&swapped)).is_err());
        assert!(HelperArgs::parse(&os(&good[..8])).is_err());
        let mut extra = good.clone();
        extra.push("--verbose".into());
        assert!(HelperArgs::parse(&os(&extra)).is_err());
        assert!(HelperArgs::parse(&[]).is_err());
    }

    #[test]
    fn sid_canonical_check() {
        let me = crate::single_instance::current_user_sid().unwrap();
        assert!(is_canonical_sid(&me));
        assert!(is_canonical_sid("S-1-5-18"));
        assert!(!is_canonical_sid("S-1-5-018"));
        assert!(!is_canonical_sid("S-1-99999999999-1"));
    }
}
