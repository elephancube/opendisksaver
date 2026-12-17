use super::*;
use std::collections::HashMap;

const C: &str = "{c0ffee00-0000-0000-0000-00000000000c}";

struct Mock(HashMap<String, CanonicalPath>);

impl Mock {
    fn new() -> Self {
        let mut m = HashMap::new();
        let c = |rel: &str| CanonicalPath::new(C, rel);
        m.insert("localappdata".into(), c("Users/Test/AppData/Local"));
        m.insert("appdata".into(), c("Users/Test/AppData/Roaming"));
        m.insert("temp".into(), c("Users/Test/AppData/Local/Temp"));
        m.insert("userprofile".into(), c("Users/Test"));
        m.insert("systemroot".into(), c("Windows"));
        m.insert("programdata".into(), c("ProgramData"));
        Mock(m)
    }
}

impl PathVars for Mock {
    fn resolve(&self, name: &str) -> Option<CanonicalPath> {
        self.0.get(&name.to_lowercase()).cloned()
    }
    fn resolve_drive(&self, letter: char) -> Option<CanonicalPath> {
        match letter {
            'c' => Some(CanonicalPath::new(C, "")),
            'd' => Some(CanonicalPath::new(
                "{d00d0000-0000-0000-0000-00000000000d}",
                "",
            )),
            _ => None,
        }
    }
}

fn load(text: &str) -> Result<RuleSet, RuleError> {
    RuleSet::from_sources(
        &[RuleSource {
            name: "t.toml",
            text,
        }],
        &Mock::new(),
    )
}

fn rule(id: &str, pattern: &str, cat: &str, risk: &str) -> String {
    format!(
        "[[rule]]\nid = \"{id}\"\npattern = '{pattern}'\ncategory = \"{cat}\"\nrisk = \"{risk}\"\n\
         regenerable = true\ndescription = {{ en = \"x\" }}\n"
    )
}

fn file(body: &str) -> String {
    format!("schema_version = 1\n{body}")
}

#[test]
fn builtin_windows_loads_and_all_tests_pass() {
    let vars = Mock::new();
    let set = RuleSet::builtin_windows(&vars).expect("bundled rules load");
    assert!(set.disabled().is_empty(), "{:?}", set.disabled());
    assert!(set.rules().len() >= 20, "only {} rules", set.rules().len());
    let failures = set.check_tests(&vars);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn builtin_rules_are_well_formed() {
    let set = RuleSet::builtin_windows(&Mock::new()).unwrap();
    for r in set.rules() {
        let ja = r.description.ja.as_deref().unwrap_or("");
        assert!(!ja.is_empty(), "{}: ja description missing", r.id);
        assert!(
            r.tests.iter().any(|t| t.expect == Expect::Match),
            "{}: no positive test",
            r.id
        );
        assert!(
            r.tests.iter().any(|t| t.expect == Expect::NoMatch),
            "{}: no negative test",
            r.id
        );
    }
}

#[test]
fn unresolved_variable_disables_rule() {
    let text = file(&rule("a.b", "%NOPE%/x/**", "Review", "low"));
    let set = load(&text).unwrap();
    assert!(set.rules().is_empty());
    assert_eq!(set.disabled().len(), 1);
    assert_eq!(set.disabled()[0].id, "a.b");
}

#[test]
fn rejects_relative_patterns_naming_rule() {
    for bad in [
        "foo/bar/**",
        "*/x",
        "%TEMP%x",
        "**/**",
        "%TEMP%",
        "C:foo",
        "**/..",
        "%TEMP%/../x/**",
        "%TEMP%/%A%/x",
    ] {
        let err = load(&file(&rule("bad.rule", bad, "Review", "low"))).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("t.toml") && msg.contains("bad.rule"),
            "{bad}: {msg}"
        );
    }
}

#[test]
fn rejects_duplicate_id_missing_en_and_bad_schema() {
    let two = file(&format!(
        "{}{}",
        rule("dup", "**/a/**", "Review", "low"),
        rule("dup", "**/b/**", "Review", "low")
    ));
    assert!(matches!(load(&two), Err(RuleError::DuplicateId { .. })));

    let no_en = file(
        "[[rule]]\nid = \"x\"\npattern = '**/a/**'\ncategory = \"Review\"\nrisk = \"low\"\n\
         regenerable = true\ndescription = { ja = \"x\" }\n",
    );
    let e = load(&no_en).unwrap_err().to_string();
    assert!(e.contains("`x`") && e.contains("description.en"), "{e}");

    assert!(matches!(
        load("schema_version = 2\n"),
        Err(RuleError::SchemaVersion { found: 2, .. })
    ));
    assert!(matches!(load("[[rule]]\n"), Err(RuleError::Parse { .. })));
    assert!(matches!(
        load(&file(&rule("x", "**/a", "Nope", "low"))),
        Err(RuleError::Parse { .. })
    ));
}

#[test]
fn precedence_review_then_risk_then_id() {
    let text = file(
        &[
            rule("safe.low", "**/proj/**", "SafeToDelete", "low"),
            rule("safe.high", "**/proj/**", "SafeToDelete", "high"),
            rule("review.low.b", "**/proj/sub/**", "Review", "low"),
            rule("review.low.a", "**/proj/sub/**", "Review", "low"),
            rule("review.high", "**/proj/sub/deep/**", "Review", "high"),
        ]
        .concat(),
    );
    let set = load(&text).unwrap();
    let p = |rel: &str| CanonicalPath::new(C, rel);
    assert_eq!(&*set.classify(&p("proj/x")).unwrap().id, "safe.high");
    assert_eq!(&*set.classify(&p("proj/sub/x")).unwrap().id, "review.low.a");
    assert_eq!(
        &*set.classify(&p("proj/sub/deep/x")).unwrap().id,
        "review.high"
    );
    assert!(set.classify(&p("other/x")).is_none());
}

#[test]
fn matching_is_case_insensitive_and_variable_prefix_is_literal() {
    let text = file(&format!(
        "{}{}",
        rule("t", "%LOCALAPPDATA%/Foo/**", "Review", "low"),
        rule("w", "%WEIRD%/a/**", "Review", "low")
    ));
    let mut vars = Mock::new();
    vars.0
        .insert("weird".into(), CanonicalPath::new(C, "We[i]rd*"));
    let set = RuleSet::from_sources(
        &[RuleSource {
            name: "t.toml",
            text: &text,
        }],
        &vars,
    )
    .unwrap();
    let p = |rel: &str| CanonicalPath::new(C, rel);
    assert!(
        set.classify(&p(r"USERS\test\appdata\LOCAL\FOO\a"))
            .is_some()
    );
    assert!(
        set.classify(&p("Users/Other/AppData/Local/Foo/a"))
            .is_none()
    );
    // Metacharacters in the resolved variable path are matched literally.
    assert!(set.classify(&p("WE[I]RD*/A/b")).is_some());
    assert!(set.classify(&p("Weird/a/b")).is_none());
    assert!(set.classify(&p("We[i]rdX/a/b")).is_none());
}

#[test]
fn any_volume_and_drive_patterns() {
    let text = file(&format!(
        "{}{}",
        rule("any", "**/node_modules/**", "Review", "low"),
        rule("drv", r"D:\data\cache\**", "SafeToDelete", "low")
    ));
    let set = load(&text).unwrap();
    let d = "{d00d0000-0000-0000-0000-00000000000d}";
    assert!(
        set.classify(&CanonicalPath::new(d, "a/node_modules/x"))
            .is_some()
    );
    assert!(
        set.classify(&CanonicalPath::new(C, "node_modules/x"))
            .is_some()
    );
    assert!(
        set.classify(&CanonicalPath::new(d, "Data/Cache/x"))
            .is_some()
    );
    assert!(
        set.classify(&CanonicalPath::new(C, "Data/Cache/x"))
            .is_none()
    );
}

#[test]
fn bad_test_expectation_is_reported() {
    let text = file(
        "[[rule]]\nid = \"x\"\npattern = '**/a/**'\ncategory = \"Review\"\nrisk = \"low\"\n\
         regenerable = true\ndescription = { en = \"x\" }\n\
         tests = [{ path = 'C:/p/a/f', expect = 'no-match' }]\n",
    );
    let set = load(&text).unwrap();
    let f = set.check_tests(&Mock::new());
    assert_eq!(f.len(), 1);
    assert!(f[0].contains("`x`"));
}
