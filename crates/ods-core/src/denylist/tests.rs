use proptest::prelude::*;

use super::*;

const C: &str = "{c0000000-0000-0000-0000-00000000000c}";
const D: &str = "{d0000000-0000-0000-0000-00000000000d}";

fn c(rel: &str) -> CanonicalPath {
    CanonicalPath::new(C, rel)
}
fn d(rel: &str) -> CanonicalPath {
    CanonicalPath::new(D, rel)
}

fn locations() -> SystemLocations {
    SystemLocations {
        windows: Some(c("Windows")),
        program_files: Some(c("Program Files")),
        program_files_x86: Some(c("Program Files (x86)")),
        additional_program_files: vec![],
        program_data: Some(c("ProgramData")),
        user_profiles_root: Some(c("Users")),
        current_profile: Some(c("Users/Me")),
        other_profiles: Some(vec![
            c("Users/Other"),
            c("Windows/system32/config/systemprofile"),
            d("Profiles/Third"),
        ]),
        local_app_data: Some(c("Users/Me/AppData/Local")),
        roaming_app_data: Some(c("Users/Me/AppData/Roaming")),
        user_temp: Some(c("Users/Me/AppData/Local/Temp")),
    }
}

fn dl() -> Denylist {
    Denylist::new(&locations())
}

fn denied(p: &CanonicalPath) -> DenyReason {
    match dl().decide(p) {
        DenyDecision::Denied(r) => r,
        other => panic!("{p:?}: expected denied, got {other:?}"),
    }
}

fn allowed(p: &CanonicalPath) {
    assert_eq!(dl().decide(p), DenyDecision::Allowed, "{p:?}");
}

#[test]
fn system_locations_are_denied() {
    use DenyReason as R;
    assert_eq!(denied(&c("Windows/System32/kernel32.dll")), R::SystemRoot);
    assert_eq!(denied(&c("Windows")), R::SystemRoot);
    assert_eq!(denied(&c("Program Files/App/app.exe")), R::ProgramFiles);
    assert_eq!(denied(&c("Program Files (x86)/App")), R::ProgramFiles);
    assert_eq!(denied(&c("ProgramData/Vendor/cache.bin")), R::ProgramData);
}

#[test]
fn matching_is_case_insensitive() {
    use DenyReason as R;
    assert_eq!(denied(&c("WINDOWS/system32/X.DLL")), R::SystemRoot);
    assert_eq!(denied(&c("windows")), R::SystemRoot);
    assert_eq!(denied(&c("pRoGrAm FiLeS/a")), R::ProgramFiles);
    assert_eq!(
        denied(&c("USERS/OTHER/Documents/a.txt")),
        R::OtherUserProfile
    );
    assert_eq!(
        denied(&CanonicalPath::new(C.to_uppercase(), "Windows/x")),
        R::SystemRoot
    );
}

#[test]
fn prefix_boundaries_are_component_wise() {
    allowed(&c("WindowsApps2/x"));
    allowed(&c("Users/Me/Windows/x"));
    allowed(&c("Users/Me/Program Files/x"));
    allowed(&c("Users/Me/ProgramData/x"));
    allowed(&c("Data/Windows/System32/x"));
    allowed(&c("Users/Me/AppData/Local/Temp/x.tmp"));
    allowed(&d("Windows/System32/x"));
    allowed(&d("Profiles/Thirdparty/x"));
    // `WindowsApps` (root entry) itself is a boot-root entry, its contents are allowed.
    assert_eq!(denied(&c("WindowsApps")), DenyReason::BootVolumeRootEntry);
    allowed(&c("WindowsApps/x"));
    assert_eq!(
        denied(&c("Program Files Extra")),
        DenyReason::BootVolumeRootEntry
    );
    allowed(&c("Program Files Extra/x"));
}

#[test]
fn per_volume_names() {
    use DenyReason as R;
    for v in [C, D] {
        let p = |rel: &str| CanonicalPath::new(v, rel);
        assert_eq!(denied(&p("")), R::VolumeRoot);
        assert_eq!(denied(&p("$Recycle.Bin")), R::RecycleBin);
        assert_eq!(
            denied(&p("$RECYCLE.BIN/S-1-5-21-1/$RABC.txt")),
            R::RecycleBin
        );
        assert_eq!(denied(&p("RECYCLER/x")), R::RecycleBin);
        assert_eq!(
            denied(&p("System Volume Information/x")),
            R::SystemVolumeInformation
        );
        assert_eq!(denied(&p("pagefile.sys")), R::PagingFile);
        assert_eq!(denied(&p("HIBERFIL.SYS")), R::PagingFile);
        assert_eq!(denied(&p("swapfile.sys")), R::PagingFile);
        assert_eq!(denied(&p("$MFT")), R::NtfsMetafile);
        assert_eq!(denied(&p("$Extend/$UsnJrnl")), R::NtfsMetafile);
        assert_eq!(denied(&p("$Windows.~BT/Sources/x")), R::NtfsMetafile);
        assert_eq!(denied(&p("$WinREAgent")), R::NtfsMetafile);
        assert_eq!(denied(&p("Config.Msi/abc.rbf")), R::SystemFolder);
    }
    // Wider: these names are denied at any depth.
    assert_eq!(denied(&d("a/b/$Recycle.Bin/x")), DenyReason::RecycleBin);
    assert_eq!(
        denied(&d("a/System Volume Information")),
        DenyReason::SystemVolumeInformation
    );
    // But paging-file names and `$` names only at the root.
    allowed(&d("backup/pagefile.sys"));
    allowed(&d("src/$tmp"));
    // Non-boot volume: root entries other than the above are fine.
    allowed(&d("Projects"));
    allowed(&d("Boot"));
}

#[test]
fn boot_volume_root_and_boot_folders() {
    use DenyReason as R;
    assert_eq!(denied(&c("bootmgr")), R::BootVolumeRootEntry);
    assert_eq!(denied(&c("setup.log")), R::BootVolumeRootEntry);
    assert_eq!(denied(&c("dev")), R::BootVolumeRootEntry);
    allowed(&c("dev/project/node_modules/x.js"));
    for n in [
        "Boot",
        "Recovery",
        "EFI",
        "Windows.old",
        "PerfLogs",
        "MSOCache",
    ] {
        assert_eq!(denied(&c(n)), R::BootFolder, "{n}");
        assert_eq!(denied(&c(&format!("{n}/sub/file"))), R::BootFolder, "{n}");
    }
    assert_eq!(denied(&c("Documents and Settings/Other/x")), R::BootFolder);
}

#[test]
fn profiles() {
    use DenyReason as R;
    allowed(&c("Users/Me/Downloads/big.iso"));
    allowed(&c(
        "users/me/AppData/Local/Google/Chrome/User Data/Default/Cache/f_1",
    ));
    assert_eq!(denied(&c("Users/Me")), R::ProfileFolder);
    assert_eq!(denied(&c("users/me/appdata/local")), R::ProfileFolder);
    assert_eq!(denied(&c("Users/Me/AppData/Local/Temp")), R::ProfileFolder);
    allowed(&c("Users/Me/AppData"));
    assert_eq!(denied(&c("Users/Other/Desktop/a")), R::OtherUserProfile);
    assert_eq!(denied(&c("Users/Public/Documents/a")), R::OtherUserProfile);
    assert_eq!(denied(&c("Users/Default/NTUSER.DAT")), R::OtherUserProfile);
    assert_eq!(denied(&c("Users/deleted.user/x")), R::OtherUserProfile);
    assert_eq!(denied(&c("Users/desktop.ini")), R::OtherUserProfile);
    assert_eq!(denied(&c("Users")), R::ContainsProtected);
    assert_eq!(denied(&d("Profiles/Third/x")), R::OtherUserProfile);
    assert_eq!(denied(&d("Profiles")), R::ContainsProtected);
    assert_eq!(
        denied(&c("Windows/System32/config/systemprofile/AppData/x")),
        R::OtherUserProfile
    );
}

#[test]
fn short_name_aliases_are_denied() {
    use DenyReason as R;
    // `C:\PROGRA~1` would alias `Program Files` if the platform failed to resolve it.
    assert_eq!(denied(&c("PROGRA~1/App/x.exe")), R::UnresolvedShortName);
    assert_eq!(denied(&d("PROGRA~1/x")), R::UnresolvedShortName);
    assert_eq!(denied(&c("Users/OTHERU~1/x")), R::UnresolvedShortName);
    // Below other components 8.3-looking names are ordinary (temp files often look so).
    allowed(&c("Users/Me/AppData/Local/Temp/ABCDEF~1.TMP"));
}

#[test]
fn ancestors_of_protected_locations_are_denied() {
    // `C:\Users` contains other profiles; the volume roots contain the Recycle Bin.
    assert_eq!(denied(&c("Users")), DenyReason::ContainsProtected);
    assert_eq!(denied(&d("")), DenyReason::VolumeRoot);
    let mut loc = locations();
    loc.windows = Some(c("OS/Windows"));
    loc.program_data = Some(c("OS/ProgramData"));
    let list = Denylist::new(&loc);
    assert_eq!(
        list.decide(&c("OS/Other")),
        DenyDecision::Allowed,
        "sibling of protected folders"
    );
    assert_eq!(
        list.decide(&c("OS")),
        DenyDecision::Denied(DenyReason::ContainsProtected)
    );
}

#[test]
fn exceptions_lift_only_their_contents() {
    let l = dl();
    assert_eq!(
        l.decide(&c("Windows/Temp/x.tmp")),
        DenyDecision::Exception(DenyException::WindowsTemp)
    );
    assert_eq!(
        l.decide(&c("WINDOWS/TEMP/sub/x.tmp")),
        DenyDecision::Exception(DenyException::WindowsTemp)
    );
    // The folder itself stays denied.
    assert_eq!(l.check(&c("Windows/Temp")), Some(DenyReason::SystemRoot));
    // Prefix boundary.
    assert_eq!(l.check(&c("Windows/TempX/x")), Some(DenyReason::SystemRoot));
    assert_eq!(
        l.decide(&c("Windows/MEMORY.DMP")),
        DenyDecision::Exception(DenyException::WindowsMemoryDump)
    );
    assert_eq!(
        l.check(&c("Windows/MEMORY.DMP/x")),
        Some(DenyReason::SystemRoot)
    );
    assert_eq!(
        l.decide(&c(
            "ProgramData/Microsoft/Windows/WER/ReportArchive/AppCrash_x/Report.wer"
        )),
        DenyDecision::Exception(DenyException::WerReportArchive)
    );
    assert_eq!(
        l.check(&c("ProgramData/Microsoft/Windows/WER/Temp/x")),
        Some(DenyReason::ProgramData)
    );
    // An unresolved alias of an exception folder is not lifted (fail-safe).
    assert_eq!(
        l.check(&c("Windows/LIVEKE~1/x.dmp")),
        Some(DenyReason::SystemRoot)
    );
    // Exceptions never lift a profile denial.
    let mut loc = locations();
    loc.other_profiles = Some(vec![c("Windows/Temp/svc")]);
    assert_eq!(
        Denylist::new(&loc).check(&c("Windows/Temp/svc/x")),
        Some(DenyReason::OtherUserProfile)
    );
    assert_eq!(
        Denylist::new(&loc).check(&c("Windows/Temp/svc")),
        Some(DenyReason::OtherUserProfile)
    );
}

#[test]
fn hardlink_denied_if_any_name_denied() {
    let l = dl();
    let sxs = c("Windows/WinSxS/amd64_x/a.dll");
    let user = c("Users/Me/copy.dll");
    let temp = c("Windows/Temp/a.dll");
    assert_eq!(
        l.decide_names([&user, &sxs]),
        DenyDecision::Denied(DenyReason::SystemRoot)
    );
    assert_eq!(
        l.decide_names([&sxs, &user]),
        DenyDecision::Denied(DenyReason::SystemRoot)
    );
    assert_eq!(l.decide_names([&user]), DenyDecision::Allowed);
    assert_eq!(
        l.decide_names([&user, &temp]),
        DenyDecision::Exception(DenyException::WindowsTemp)
    );
    assert_eq!(
        l.decide_names([&temp, &sxs]),
        DenyDecision::Denied(DenyReason::SystemRoot)
    );
    assert_eq!(
        l.decide_names(std::iter::empty()),
        DenyDecision::Denied(DenyReason::NoKnownName)
    );
}

#[test]
fn network_and_unknown_volumes() {
    assert_eq!(
        denied(&CanonicalPath::new("unc:server:share", "a/b")),
        DenyReason::NetworkLocation
    );
    assert_eq!(
        denied(&CanonicalPath::new("unc:localhost:c$", "Windows/x")),
        DenyReason::NetworkLocation
    );
    assert_eq!(
        denied(&CanonicalPath::new("weird", "a")),
        DenyReason::UnknownVolume
    );
}

#[test]
fn fail_safe_when_locations_unknown() {
    use DenyReason as R;
    // Nothing known: everything denied.
    let none = Denylist::new(&SystemLocations::default());
    for p in [c("Users/Me/x"), d("Projects/x"), c("dev/x")] {
        assert_eq!(none.check(&p), Some(R::SystemLocationsUnknown), "{p:?}");
    }

    // Program Files unknown: the boot volume is denied, other volumes are not.
    let mut loc = locations();
    loc.program_files = None;
    let l = Denylist::new(&loc);
    assert_eq!(l.check(&c("Users/Me/x")), Some(R::SystemLocationsUnknown));
    assert_eq!(l.check(&d("Projects/x")), None);

    // ProgramData unknown: likewise.
    let mut loc = locations();
    loc.program_data = None;
    assert_eq!(
        Denylist::new(&loc).check(&c("Users/Me/x")),
        Some(R::SystemLocationsUnknown)
    );

    // ProfileList unreadable: only the current profile stays open.
    let mut loc = locations();
    loc.other_profiles = None;
    let l = Denylist::new(&loc);
    assert_eq!(l.check(&c("Users/Me/x")), None);
    assert_eq!(l.check(&d("Projects/x")), Some(R::SystemLocationsUnknown));
    // ... and the usual rules still apply inside it.
    assert_eq!(l.check(&c("Users/Me/$Recycle.Bin")), Some(R::RecycleBin));
    loc.current_profile = None;
    assert_eq!(
        Denylist::new(&loc).check(&c("Users/Me/x")),
        Some(R::SystemLocationsUnknown)
    );

    // Current profile unknown: the whole profiles folder is denied.
    let mut loc = locations();
    loc.current_profile = None;
    let l = Denylist::new(&loc);
    assert_eq!(l.check(&c("Users/Me/x")), Some(R::OtherUserProfile));
    assert_eq!(l.check(&d("Projects/x")), None);

    // Profiles folder unknown: ProfileList entries still denied.
    let mut loc = locations();
    loc.user_profiles_root = None;
    let l = Denylist::new(&loc);
    assert_eq!(l.check(&c("Users/Other/x")), Some(R::OtherUserProfile));
    assert_eq!(l.check(&c("Users/Me/x")), None);
}

#[test]
fn relocated_known_folders_are_denied_with_defaults() {
    let mut loc = locations();
    loc.program_files = Some(d("Apps"));
    let l = Denylist::new(&loc);
    assert_eq!(l.check(&d("Apps/x")), Some(DenyReason::ProgramFiles));
    // The default folder stays protected as well.
    assert_eq!(
        l.check(&c("Program Files/x")),
        Some(DenyReason::ProgramFiles)
    );
    assert_eq!(l.check(&d("Apps")), Some(DenyReason::ProgramFiles));
    assert_eq!(l.check(&d("Apps2/x")), None);
}

#[test]
fn reasons_serialize_camel_case() {
    assert_eq!(
        serde_json::to_string(&DenyReason::OtherUserProfile).unwrap(),
        "\"otherUserProfile\""
    );
    assert_eq!(
        serde_json::to_string(&DenyException::WindowsTemp).unwrap(),
        "\"windowsTemp\""
    );
}

/// Strategy: a path on C: built from a mix of protected and ordinary components, with random
/// case.
fn arb_path() -> impl Strategy<Value = CanonicalPath> {
    let comp = prop_oneof![
        Just("Windows".to_owned()),
        Just("Program Files".to_owned()),
        Just("ProgramData".to_owned()),
        Just("Users".to_owned()),
        Just("Me".to_owned()),
        Just("Other".to_owned()),
        Just("Temp".to_owned()),
        Just("System32".to_owned()),
        "[a-zA-Z0-9 ._~$-]{1,12}",
    ];
    prop::collection::vec(comp, 0..6).prop_map(|v| c(&v.join("/")))
}

fn random_case(p: &CanonicalPath, mask: u64) -> CanonicalPath {
    let rel: String = p
        .rel()
        .chars()
        .enumerate()
        .map(|(i, ch)| {
            if mask >> (i % 64) & 1 == 1 {
                ch.to_ascii_uppercase()
            } else {
                ch.to_ascii_lowercase()
            }
        })
        .collect();
    CanonicalPath::new(p.volume(), rel)
}

proptest! {
    /// Case never changes the decision.
    #[test]
    fn decision_is_case_insensitive(p in arb_path(), mask in any::<u64>()) {
        let l = dl();
        prop_assert_eq!(l.decide(&p), l.decide(&random_case(&p, mask)));
    }

    /// Everything below a denied folder is denied too, unless lifted by an exception; and
    /// below an exception, nothing becomes denied for a different reason than the folder's.
    #[test]
    fn denial_is_inherited(p in arb_path(), tail in "[a-z]{1,8}") {
        let l = dl();
        if let DenyDecision::Denied(_) = l.decide(&p) {
            let child = p.join(&tail);
            match l.decide(&child) {
                DenyDecision::Denied(_) => {}
                DenyDecision::Exception(_) => {
                    // Only below an exception folder, which is inside a liftable area.
                    prop_assert!(matches!(
                        l.check(&p),
                        Some(DenyReason::SystemRoot | DenyReason::ProgramData)
                    ));
                }
                DenyDecision::Allowed => {
                    // Allowed below a denied entry only for entries denied as a whole but not
                    // their contents (e.g. `C:\dev`, the profile folder).
                    prop_assert!(matches!(
                        l.check(&p),
                        Some(DenyReason::BootVolumeRootEntry | DenyReason::ProfileFolder)
                    ));
                }
            }
        }
    }

    /// A hardlink set is denied iff some name is denied.
    #[test]
    fn hardlink_any_name(names in prop::collection::vec(arb_path(), 1..4)) {
        let l = dl();
        let any_denied = names.iter().any(|p| l.decide(p).is_denied());
        prop_assert_eq!(l.decide_names(&names).is_denied(), any_denied);
    }
}

/// Components that reach every branch of the denylist (exceptions, profiles, fixed names).
fn arb_comp() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::sample::select(vec![
            "Windows",
            "Program Files",
            "ProgramData",
            "Users",
            "Me",
            "Other",
            "Temp",
            "Minidump",
            "LiveKernelReports",
            "MEMORY.DMP",
            "Microsoft",
            "WER",
            "ReportQueue",
            "AppData",
            "Local",
            "system32",
            "config",
            "systemprofile",
            "$Recycle.Bin",
            "System Volume Information",
            "Boot",
            "pagefile.sys",
            "PROGRA~1",
            "Profiles",
            "Third",
        ])
        .prop_map(str::to_owned),
        "[a-z]{1,6}",
    ]
}

fn arb_volume_path() -> impl Strategy<Value = CanonicalPath> {
    (
        prop::sample::select(vec![C, D, "unc:srv:share", "weird"]),
        prop::collection::vec(arb_comp(), 0..6),
    )
        .prop_map(|(v, comps)| CanonicalPath::new(v, comps.join("/")))
}

fn location_variants() -> Vec<SystemLocations> {
    let full = locations();
    let mut no_list = full.clone();
    no_list.other_profiles = None;
    let mut no_pf = full.clone();
    no_pf.program_files = None;
    let mut no_profile = full.clone();
    no_profile.current_profile = None;
    let mut no_root = full.clone();
    no_root.user_profiles_root = None;
    vec![
        full,
        no_list,
        no_pf,
        no_profile,
        no_root,
        SystemLocations::default(),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(2000))]

    /// `subtree_denied` is sound: when it reports a folder as denied as a whole, every path
    /// below it is denied (for some reason), and the folder itself is denied for that reason.
    #[test]
    fn subtree_denied_is_sound(
        which in 0usize..6,
        p in arb_volume_path(),
        tail in prop::collection::vec(arb_comp(), 1..4),
    ) {
        let l = Denylist::new(&location_variants()[which]);
        if let Some(r) = l.subtree_denied(&p.folded()) {
            prop_assert_eq!(l.decide(&p), DenyDecision::Denied(r));
            let mut child = p.clone();
            for t in &tail {
                child = child.join(t);
            }
            prop_assert!(l.decide(&child).is_denied(), "{:?} below {:?}", child, p);
        }
    }

    /// `decide_folded` is `decide` on the folded form.
    #[test]
    fn decide_folded_matches_decide(which in 0usize..6, p in arb_volume_path()) {
        let l = Denylist::new(&location_variants()[which]);
        prop_assert_eq!(l.decide_folded(&p.folded()), l.decide(&p));
    }
}

#[test]
fn subtree_denied_examples() {
    use DenyReason as R;
    let l = dl();
    let f = |p: CanonicalPath| l.subtree_denied(&p.folded());
    assert_eq!(f(c("Windows/System32")), Some(R::SystemRoot));
    // `Windows` holds the `Temp` exception: not uniform.
    assert_eq!(f(c("Windows")), None);
    assert_eq!(f(c("Windows/Temp")), None);
    assert_eq!(f(c("Program Files")), Some(R::ProgramFiles));
    assert_eq!(f(c("Users/Other")), Some(R::OtherUserProfile));
    assert_eq!(f(c("$Recycle.Bin")), Some(R::RecycleBin));
    assert_eq!(
        f(d("x/System Volume Information")),
        Some(R::SystemVolumeInformation)
    );
    // Denied as entries only, or because of something inside.
    assert_eq!(f(c("")), None);
    assert_eq!(f(c("Users")), None);
    assert_eq!(f(c("Users/Me")), None);
    assert_eq!(f(c("dev")), None);
    // Not denied at all.
    assert_eq!(f(c("Users/Me/Documents")), None);
    assert_eq!(
        f(CanonicalPath::new("unc:srv:share", "x")),
        Some(R::NetworkLocation)
    );
}
