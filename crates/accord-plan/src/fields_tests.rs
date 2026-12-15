use serde_json::json;

use super::*;

fn spec(yaml: &str) -> FieldSpec {
    crate::yaml::decode(yaml).unwrap()
}

fn ok(s: &FieldSpec, v: Value) {
    let ps = validate_value(s, &v, "f");
    assert!(ps.is_empty(), "{v} should be valid for {s:?}: {ps:?}");
}

fn bad(s: &FieldSpec, v: Value, needle: &str) {
    let ps = validate_value(s, &v, "f");
    assert!(
        ps.iter().any(|p| p.message.contains(needle)),
        "{v} should fail with {needle:?}: {ps:?}"
    );
}

fn problems(yaml: &str) -> Vec<Problem> {
    spec(yaml).check("f")
}

fn has(ps: &[Problem], path: &str, needle: &str) -> bool {
    ps.iter()
        .any(|p| p.path == path && p.message.contains(needle))
}

#[test]
fn parse_forms_and_round_trip() {
    let s = spec("{type: list, of: file-path, max_items: 50}");
    assert_eq!(s.of.as_deref(), Some(&FieldSpec::new(FieldType::FilePath)));
    assert_eq!(
        serde_json::to_value(&s).unwrap(),
        json!({"type": "list", "of": "file-path", "max_items": 50})
    );
    let s = spec("{type: list, of: {type: enum, values: [a, b]}, required: false}");
    assert!(!s.required);
    let j = serde_json::to_value(&s).unwrap();
    assert_eq!(j["of"]["values"], json!(["a", "b"]));
    assert_eq!(serde_json::from_value::<FieldSpec>(j).unwrap(), s);
    let s = spec("{type: float, min: 0.5, max: 2}");
    assert_eq!(s.min.as_ref().and_then(Number::as_f64), Some(0.5));
    // Unknown keys and types are parse errors with a path.
    let e = crate::yaml::decode::<FieldSpec>("{type: list, off: str}").unwrap_err();
    assert!(e.message.contains("unknown field"), "{e:?}");
    let e = crate::yaml::decode::<FieldSpec>("{type: list, of: strng}").unwrap_err();
    assert_eq!(e.path, "of");
    assert!(crate::yaml::decode::<FieldSpec>("{type: number}").is_err());
}

#[test]
fn declaration_rules() {
    assert!(has(
        &problems("{type: str, min: 1}"),
        "f.min",
        "applies only to int and float"
    ));
    assert!(has(
        &problems("{type: int, max_len: 3}"),
        "f.max_len",
        "str and text"
    ));
    assert!(has(
        &problems("{type: text, pattern: x}"),
        "f.pattern",
        "applies only to str"
    ));
    assert!(has(
        &problems("{type: str, exists: true}"),
        "f.exists",
        "file-path"
    ));
    assert!(has(
        &problems("{type: str, of: str}"),
        "f.of",
        "applies only to list"
    ));
    assert!(has(
        &problems("{type: str, max_items: 2}"),
        "f.max_items",
        "list"
    ));
    assert!(has(
        &problems("{type: str, values: [a]}"),
        "f.values",
        "enum"
    ));
    assert!(has(
        &problems("{type: bool, fields: {a: {type: str}}}"),
        "f.fields",
        "object"
    ));
    assert!(has(&problems("{type: enum}"), "f.values", "needs values"));
    assert!(has(
        &problems("{type: enum, values: []}"),
        "f.values",
        "at least one"
    ));
    assert!(has(
        &problems("{type: enum, values: [a, a]}"),
        "f.values[1]",
        "twice"
    ));
    assert!(has(
        &problems("{type: enum, values: [' ']}"),
        "f.values[0]",
        "non-empty"
    ));
    assert!(has(&problems("{type: list}"), "f.of", "needs an item type"));
    assert!(has(
        &problems("{type: list, of: {type: str, required: false}}"),
        "f.of.required",
        "cannot be optional"
    ));
    assert!(has(
        &problems("{type: list, of: str, min_items: 3, max_items: 2}"),
        "f.min_items",
        "greater"
    ));
    assert!(has(&problems("{type: object}"), "f.fields", "needs fields"));
    assert!(has(
        &problems("{type: object, fields: {}}"),
        "f.fields",
        "at least one"
    ));
    assert!(has(
        &problems("{type: object, fields: {Bad: {type: str}}}"),
        "f.fields.Bad",
        "must match"
    ));
    assert!(has(&problems("{type: int, min: 0.5}"), "f.min", "integer"));
    assert!(has(
        &problems("{type: int, min: 3, max: 2}"),
        "f.min",
        "greater than max"
    ));
    assert!(has(
        &problems("{type: str, max_len: 0}"),
        "f.max_len",
        "at least 1"
    ));
    assert!(has(
        &problems("{type: str, pattern: '('}"),
        "f.pattern",
        "does not compile"
    ));
    // Nested problems carry the nested path.
    assert!(has(
        &problems("{type: object, fields: {a: {type: list, of: {type: enum}}}}"),
        "f.fields.a.of.values",
        "needs values"
    ));
    for good in [
        "{type: bool}",
        "{type: int, min: -1, max: 9}",
        "{type: float, min: -0.5}",
        "{type: str, max_len: 9, pattern: '[a-z]+'}",
        "{type: text, max_len: 100}",
        "{type: enum, values: [a, b]}",
        "{type: url}",
        "{type: file-path, exists: true}",
        "{type: repo-name}",
        "{type: branch-name}",
        "{type: worktree-name}",
        "{type: commit}",
        "{type: pr}",
        "{type: list, of: str, min_items: 1, max_items: 3}",
        "{type: object, fields: {a: {type: str}, b: {type: int, required: false}}}",
    ] {
        assert_eq!(problems(good), vec![], "{good}");
    }
}

#[test]
fn nesting_is_bounded() {
    let mut y = "{type: str}".to_owned();
    for _ in 0..MAX_FIELD_DEPTH {
        y = format!("{{type: list, of: {y}}}");
    }
    let ps = problems(&y);
    assert!(
        ps.iter().any(|p| p.message.contains("nest deeper")),
        "{ps:?}"
    );
    // The value validator stops at the same depth.
    let s = spec(&y);
    let mut v = json!("x");
    for _ in 0..=MAX_FIELD_DEPTH {
        v = json!([v]);
    }
    let ps = validate_value(&s, &v, "f");
    assert!(
        ps.iter().any(|p| p.message.contains("nests deeper")),
        "{ps:?}"
    );
}

#[test]
fn hostile_patterns_are_refused() {
    let long = "a".repeat(MAX_PATTERN_LEN + 1);
    assert!(compile_pattern(&long).unwrap_err().contains("longer"));
    let huge = "(?:a{1000}){1000}";
    assert!(compile_pattern(huge).unwrap_err().contains("too large"));
    let deep = "(".repeat(100) + &")".repeat(100);
    assert!(compile_pattern(&deep).is_err());
    // Matching is anchored at both ends.
    let re = compile_pattern("[a-z]+").unwrap();
    assert!(re.is_match("abc") && !re.is_match("abc1") && !re.is_match("1abc"));
    let re = compile_pattern("a|b").unwrap();
    assert!(re.is_match("a") && !re.is_match("ab"));
}

#[test]
fn scalar_values() {
    let b = spec("{type: bool}");
    ok(&b, json!(true));
    bad(&b, json!("true"), "expected a boolean, got a string");

    let i = spec("{type: int, min: 1, max: 10}");
    ok(&i, json!(1));
    ok(&i, json!(10));
    ok(&i, json!(3.0));
    bad(&i, json!(3.5), "expected an integer");
    bad(&i, json!(0), "below the minimum");
    bad(&i, json!(11), "above the maximum");
    bad(&i, json!("3"), "expected a number");

    let f = spec("{type: float, min: 0.5}");
    ok(&f, json!(0.5));
    ok(&f, json!(7));
    bad(&f, json!(0.25), "below the minimum");
    bad(&f, json!(null), "got null");

    let s = spec("{type: str, max_len: 5, pattern: '[a-z]+'}");
    ok(&s, json!("abc"));
    bad(&s, json!("abcdef"), "longer than 5");
    bad(&s, json!("ab1"), "does not match");
    bad(&s, json!("a\nb"), "one line");
    bad(&s, json!(1), "expected a string");
    ok(&spec("{type: str}"), json!("héllo wörld"));
    bad(
        &spec("{type: str, max_len: 2}"),
        json!("ééé"),
        "longer than 2",
    );

    let t = spec("{type: text, max_len: 10}");
    ok(&t, json!("# a\n\nb"));
    bad(&t, json!("x".repeat(11)), "longer than 10");

    let e = spec("{type: enum, values: [low, high]}");
    ok(&e, json!("low"));
    bad(&e, json!("mid"), "not one of: low, high");
}

#[test]
fn urls() {
    let u = FieldSpec::new(FieldType::Url);
    ok(&u, json!("https://example.com/a?b=c#d"));
    ok(&u, json!("http://localhost:8080"));
    bad(&u, json!("ftp://example.com"), "http or https");
    bad(&u, json!("example.com/x"), "not an absolute URL");
    bad(&u, json!("https://user:pw@example.com"), "credentials");
    bad(&u, json!("https://user@example.com"), "credentials");
    bad(&u, json!("file:///etc/passwd"), "http or https");
    bad(
        &u,
        json!(format!("https://e.com/{}", "a".repeat(MAX_URL_LEN))),
        "longer",
    );
}

#[test]
fn file_paths() {
    let p = FieldSpec::new(FieldType::FilePath);
    for good in ["src/lib.rs", "./a", "a/b/c.txt", "a..b", ".github/x.yml"] {
        ok(&p, json!(good));
    }
    for (v, needle) in [
        ("", "empty"),
        ("/etc/passwd", "relative"),
        ("\\\\server\\x", "relative"),
        ("C:\\x", "relative"),
        ("../x", ".."),
        ("a/../../x", ".."),
        ("a\\..\\x", ".."),
        ("a\0b", "NUL"),
    ] {
        bad(&p, json!(v), needle);
    }
    bad(&p, json!("a".repeat(MAX_FILE_PATH_LEN + 1)), "longer");
}

#[test]
fn repo_names() {
    let r = FieldSpec::new(FieldType::RepoName);
    for good in ["anthropics/claude-code", "a/b", "Org-1/repo.name_x"] {
        ok(&r, json!(good));
    }
    for v in [
        "a",
        "a/b/c",
        "/b",
        "a/",
        "-a/b",
        "a b/c",
        "a/..",
        "a/.",
        &format!("{}/b", "a".repeat(40)),
    ] {
        bad(&r, json!(v), "owner/name");
    }
}

#[test]
fn branch_names() {
    for good in ["main", "feature/x", "a.b", "release-1.2", "user/x_y", "a@b"] {
        assert_eq!(check_branch_name(good), Ok(()), "{good}");
    }
    for v in [
        "",
        "@",
        "HEAD",
        "-x",
        "/a",
        "a/",
        "a//b",
        "a.",
        "a..b",
        "a@{1}",
        "a b",
        "a~1",
        "a^",
        "a:b",
        "a?",
        "a*",
        "a[b",
        "a\\b",
        ".a",
        "a/.b",
        "a.lock",
        "a/b.lock/c",
        "a\u{7f}",
        "a\tb",
    ] {
        assert!(check_branch_name(v).is_err(), "{v:?}");
    }
    assert!(check_branch_name(&"a".repeat(MAX_BRANCH_LEN + 1)).is_err());
    bad(
        &FieldSpec::new(FieldType::BranchName),
        json!("a..b"),
        "not a valid branch name",
    );
}

#[test]
fn worktree_names_and_commits() {
    let w = FieldSpec::new(FieldType::WorktreeName);
    ok(&w, json!("task-1"));
    bad(&w, json!("Task 1"), "must match");
    let c = FieldSpec::new(FieldType::Commit);
    ok(&c, json!("abc1234"));
    ok(&c, json!("ABCDEF0123456789abcdef0123456789abcdef01"));
    ok(&c, json!("a".repeat(64)));
    bad(&c, json!("abc123"), "7 to 64");
    bad(&c, json!("a".repeat(65)), "7 to 64");
    bad(&c, json!("abcdefg"), "7 to 64");
}

#[test]
fn pull_requests() {
    let p = FieldSpec::new(FieldType::Pr);
    ok(
        &p,
        json!({"repo": "o/r", "number": 3, "url": "https://github.com/o/r/pull/3"}),
    );
    ok(
        &p,
        json!({"repo": "o/r", "number": 3, "url": "https://x.io/3", "title": "T", "state": "merged", "head": "feat/x", "base": "main"}),
    );
    let ps = validate_value(
        &p,
        &json!({"repo": "o", "number": 0, "state": "draft", "extra": 1}),
        "pr",
    );
    for (path, needle) in [
        ("pr.repo", "owner/name"),
        ("pr.number", "below the minimum"),
        ("pr.url", "required field"),
        ("pr.state", "not one of"),
        ("pr.extra", "unknown field"),
    ] {
        assert!(has(&ps, path, needle), "{path}: {ps:?}");
    }
    bad(&p, json!("https://x"), "expected an object");
}

#[test]
fn lists_and_objects() {
    let l = spec("{type: list, of: file-path, min_items: 1, max_items: 2}");
    ok(&l, json!(["a", "b"]));
    bad(&l, json!([]), "at least 1");
    bad(&l, json!(["a", "b", "c"]), "at most 2");
    bad(&l, json!("a"), "expected an array");
    let ps = validate_value(&l, &json!(["a", "/b"]), "files");
    assert!(has(&ps, "files[1]", "relative"), "{ps:?}");

    let o = spec("{type: object, fields: {k: {type: str}, n: {type: int, required: false}}}");
    ok(&o, json!({"k": "x"}));
    ok(&o, json!({"k": "x", "n": null}));
    let ps = validate_value(&o, &json!({"n": "1", "z": 0}), "o");
    assert!(
        has(&ps, "o.k", "required field \"k\" (str) is missing"),
        "{ps:?}"
    );
    assert!(has(&ps, "o.n", "expected a number"), "{ps:?}");
    assert!(has(&ps, "o.z", "unknown field"), "{ps:?}");
    bad(&o, json!(null), "expected an object");
}

#[test]
fn outputs_objects() {
    let schema: BTreeMap<String, FieldSpec> = crate::yaml::decode(
        "risk_level: {type: enum, values: [low, high]}\nbreaking: {type: bool}\nentry_points: {type: list, of: file-path}\ntracker: {type: url, required: false}\n",
    )
    .unwrap();
    assert_eq!(
        validate_outputs(
            &schema,
            &json!({"risk_level": "low", "breaking": false, "entry_points": []})
        ),
        vec![]
    );
    let ps = validate_outputs(
        &schema,
        &json!({"risk_level": "mid", "breaking": null, "entry_points": ["../x"], "tracker": "ftp://x", "other": 1}),
    );
    assert!(has(&ps, "risk_level", "not one of"), "{ps:?}");
    assert!(has(&ps, "breaking", "is missing"), "{ps:?}");
    assert!(has(&ps, "entry_points[0]", ".."), "{ps:?}");
    assert!(has(&ps, "tracker", "http or https"), "{ps:?}");
    assert!(
        has(
            &ps,
            "other",
            "unknown field \"other\" (declared: breaking, entry_points, risk_level, tracker)"
        ),
        "{ps:?}"
    );
    // null is an empty object; a non-object is refused.
    assert_eq!(validate_outputs(&BTreeMap::new(), &Value::Null), vec![]);
    let ps = validate_outputs(&schema, &Value::Null);
    assert_eq!(ps.len(), 3, "{ps:?}");
    let ps = validate_outputs(&schema, &json!([1]));
    assert_eq!(ps[0].message, "expected an object, got an array");
    let ps = validate_outputs(&BTreeMap::new(), &json!({"x": 1}));
    assert!(ps[0].message.contains("declared: none"), "{ps:?}");
}

#[test]
fn deferred_repository_checks() {
    let schema: BTreeMap<String, FieldSpec> = crate::yaml::decode(
        "entry: {type: file-path, exists: true}\nloose: {type: file-path}\nshas: {type: list, of: commit}\nmeta: {type: object, fields: {head: {type: commit}}}\n",
    )
    .unwrap();
    let v = json!({"entry": "src/a.rs", "loose": "b", "shas": ["abc1234", "def5678"], "meta": {"head": "0123456"}});
    assert_eq!(validate_outputs(&schema, &v), vec![]);
    let checks = deferred_output_checks(&schema, &v);
    assert_eq!(
        checks,
        vec![
            DeferredCheck::FileExists {
                path: "entry".into(),
                file: "src/a.rs".into()
            },
            DeferredCheck::CommitExists {
                path: "meta.head".into(),
                commit: "0123456".into()
            },
            DeferredCheck::CommitExists {
                path: "shas[0]".into(),
                commit: "abc1234".into()
            },
            DeferredCheck::CommitExists {
                path: "shas[1]".into(),
                commit: "def5678".into()
            },
        ]
    );
    assert_eq!(
        serde_json::to_value(&checks[0]).unwrap(),
        json!({"check": "file_exists", "path": "entry", "file": "src/a.rs"})
    );
    assert_eq!(
        deferred_checks(&FieldSpec::new(FieldType::Commit), &json!("abc1234"), "x").len(),
        1
    );
}

#[test]
fn builtin_fields_per_kind() {
    let names = |k: PhaseKind| builtin_outputs(k).fields.into_keys().collect::<Vec<_>>();
    assert_eq!(
        names(PhaseKind::Implement),
        ["base", "branch", "files", "head", "worktree"]
    );
    assert_eq!(
        builtin_outputs(PhaseKind::Implement).scope,
        OutputScope::Task
    );
    assert_eq!(names(PhaseKind::Integrate), ["branch", "head", "merged"]);
    assert_eq!(names(PhaseKind::Verify), ["command", "exit_code", "result"]);
    assert_eq!(
        builtin_outputs(PhaseKind::Verify).scope,
        OutputScope::Criterion
    );
    assert_eq!(names(PhaseKind::Research), ["brief"]);
    assert_eq!(names(PhaseKind::Design), ["baseline"]);
    assert_eq!(names(PhaseKind::Breakdown), ["tasks"]);
    let i = builtin_outputs(PhaseKind::Implement);
    assert_eq!(i.fields["branch"].ty, FieldType::BranchName);
    assert_eq!(i.fields["worktree"].ty, FieldType::WorktreeName);
    assert_eq!(i.fields["head"].ty, FieldType::Commit);
    assert_eq!(i.fields["files"].type_label(), "list of file-path");
    assert_eq!(
        builtin_outputs(PhaseKind::Integrate).fields["merged"].type_label(),
        "list of commit"
    );
    assert_eq!(
        builtin_outputs(PhaseKind::Verify).fields["result"].type_label(),
        "enum(pass, fail)"
    );
    for k in PhaseKind::ALL {
        for (n, f) in builtin_outputs(*k).fields {
            assert_eq!(f.check(&n), vec![], "{k}.{n}");
        }
    }
    assert_eq!(
        custom_builtin_outputs(Produces::Changes),
        builtin_outputs(PhaseKind::Implement)
    );
    assert!(
        custom_builtin_outputs(Produces::Document)
            .fields
            .contains_key("body")
    );
    assert_eq!(
        declared_scope(Some(PhaseKind::Implement), None),
        OutputScope::Task
    );
    assert_eq!(
        declared_scope(None, Some(Produces::Changes)),
        OutputScope::Task
    );
    assert_eq!(
        declared_scope(Some(PhaseKind::Verify), None),
        OutputScope::Phase
    );
}

#[test]
fn same_type_ignores_constraints() {
    let a = spec("{type: enum, values: [a, b], description: x}");
    assert!(a.same_type(&spec("{type: enum, values: [b, a], required: false}")));
    assert!(!a.same_type(&spec("{type: enum, values: [a]}")));
    assert!(spec("{type: list, of: str, max_items: 3}").same_type(&spec("{type: list, of: str}")));
    assert!(!spec("{type: list, of: str}").same_type(&spec("{type: list, of: text}")));
    let o = spec("{type: object, fields: {a: {type: str}}}");
    assert!(o.same_type(&spec(
        "{type: object, fields: {a: {type: str, max_len: 2}}}"
    )));
    assert!(!o.same_type(&spec("{type: object, fields: {b: {type: str}}}")));
    assert!(!spec("{type: str}").same_type(&spec("{type: text}")));
}
