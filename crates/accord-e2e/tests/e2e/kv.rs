//! The project under work: a tiny shell toolkit, a writer that emits
//! `key=value` lines and a reader that finds a key in lines on stdin.
//! `make test` runs `tests/test_*.sh`.

use std::collections::BTreeMap;

use accord_e2e::scenario::{Check, ImplRound, PlanTask, Scenario};

use crate::harness::{Env, must};

const MAKEFILE: &str = ".PHONY: build test\n\
build:\n\
\t@for f in src/*.sh; do [ -e \"$$f\" ] || continue; sh -n \"$$f\" || exit 1; done\n\
test: build\n\
\t@sh tests/run.sh\n";

const RUN_TESTS: &str = r#"#!/bin/sh
# Runs every tests/test_*.sh from the repository root.
fail=0
for t in tests/test_*.sh; do
  [ -e "$t" ] || continue
  if sh "$t"; then echo "PASS $t"; else echo "FAIL $t"; fail=1; fi
done
exit $fail
"#;

pub const WRITER_SH: &str = r#"#!/bin/sh
# usage: writer.sh key value [key value ...]  -> one key=value line per pair
while [ $# -ge 2 ]; do
  printf '%s=%s\n' "$1" "$2"
  shift 2
done
"#;

pub const WRITER_SH_V2: &str = r#"#!/bin/sh
# usage: writer.sh key value [key value ...]  -> one key=value line per pair
# (v2: documented and stops on an odd trailing argument)
while [ $# -ge 2 ]; do
  printf '%s=%s\n' "$1" "$2"
  shift 2
done
"#;

pub const WRITER_TEST: &str = r#"#!/bin/sh
out=$(sh src/writer.sh a 1 b 2)
want="a=1
b=2"
[ "$out" = "$want" ] || { echo "writer output wrong: $out"; exit 1; }
"#;

/// Parses `key=value` lines.
pub const READER_EQ: &str = r#"#!/bin/sh
# usage: reader.sh key  -- reads key=value lines on stdin, prints the value
key="$1"
while IFS= read -r line; do
  case "$line" in
    "$key="*) printf '%s\n' "${line#"$key="}"; exit 0;;
  esac
done
exit 1
"#;

pub const READER_EQ_TEST: &str = r#"#!/bin/sh
out=$(printf 'a=1\nb=2\n' | sh src/reader.sh b)
[ "$out" = "2" ] || { echo "reader gave: $out"; exit 1; }
"#;

/// Parses "key: value" lines: the deliberate cross-component defect
/// (incompatible with the writer's key=value).
pub const READER_COLON: &str = r#"#!/bin/sh
# usage: reader.sh key  -- reads "key: value" lines on stdin, prints the value
key="$1"
while IFS= read -r line; do
  case "$line" in
    "$key: "*) printf '%s\n' "${line#"$key: "}"; exit 0;;
  esac
done
exit 1
"#;

pub const READER_COLON_TEST: &str = r#"#!/bin/sh
out=$(printf 'a: 1\nb: 2\n' | sh src/reader.sh b)
[ "$out" = "2" ] || { echo "reader gave: $out"; exit 1; }
"#;

/// Accepts both separators (the fix for the defect).
pub const READER_BOTH: &str = r#"#!/bin/sh
# usage: reader.sh key  -- reads key=value or "key: value" lines on stdin
key="$1"
while IFS= read -r line; do
  case "$line" in
    "$key="*) printf '%s\n' "${line#"$key="}"; exit 0;;
    "$key: "*) printf '%s\n' "${line#"$key: "}"; exit 0;;
  esac
done
exit 1
"#;

pub const READER_BOTH_TEST: &str = r#"#!/bin/sh
out=$(printf 'a: 1\nb: 2\n' | sh src/reader.sh b)
[ "$out" = "2" ] || { echo "colon form: reader gave: $out"; exit 1; }
out=$(printf 'a=1\nb=2\n' | sh src/reader.sh b)
[ "$out" = "2" ] || { echo "equals form: reader gave: $out"; exit 1; }
"#;

// Criteria texts start with a word that is not a CLI prefix like `unit:`.
pub const CRIT_WRITER: &str =
    "writer: emits one key=value line per key and value pair given on the command line";
pub const CRIT_READER: &str =
    "reader: prints the value stored under a key from lines read on standard input";
pub const CRIT_ROUND: &str =
    "round trip: piping the writer output into the reader returns the original value";

pub fn kv_criteria() -> [String; 3] {
    [
        format!("unit:{CRIT_WRITER}"),
        format!("unit:{CRIT_READER}"),
        format!("system:{CRIT_ROUND}"),
    ]
}

/// The criteria as `&str`s for `start_objective`.
pub fn crit_args(c: &[String; 3]) -> Vec<&str> {
    c.iter().map(String::as_str).collect()
}

pub const CHECK_WRITER: &str = r#"test "$(sh src/writer.sh a 1 b 2)" = "$(printf 'a=1\nb=2')""#;
pub const CHECK_ROUND: &str = r#"test "$(sh src/writer.sh a 1 b 2 | sh src/reader.sh b)" = 2"#;

pub fn reader_check(sep: &str) -> String {
    format!(r#"test "$(printf 'a{sep}1\nb{sep}2\n' | sh src/reader.sh b)" = 2"#)
}

fn files(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

pub fn round(files_: &[(&str, &str)], summary: &str) -> ImplRound {
    ImplRound {
        files: files(files_),
        summary: summary.into(),
        ..ImplRound::default()
    }
}

/// The baseline scenario: writer task, then a reader task that depends on
/// it; everything is approved first time.
pub fn kv_scenario() -> Scenario {
    Scenario {
        plan: vec![
            PlanTask {
                key: "t1-writer".into(),
                title: "Writer".into(),
                description: "Implement src/writer.sh and its test.".into(),
                criteria: vec!["writer:".into()],
                deps: vec![],
                tests: "make test".into(),
            },
            PlanTask {
                key: "t2-reader".into(),
                title: "Reader".into(),
                description: "Implement src/reader.sh and its test.".into(),
                criteria: vec!["reader:".into(), "round trip".into()],
                deps: vec!["t1-writer".into()],
                tests: "make test".into(),
            },
        ],
        implement: BTreeMap::from([
            (
                "t1-writer".to_owned(),
                vec![round(
                    &[
                        ("src/writer.sh", WRITER_SH),
                        ("tests/test_writer.sh", WRITER_TEST),
                    ],
                    "Added the writer",
                )],
            ),
            (
                "t2-reader".to_owned(),
                vec![round(
                    &[
                        ("src/reader.sh", READER_EQ),
                        ("tests/test_reader.sh", READER_EQ_TEST),
                    ],
                    "Added the reader",
                )],
            ),
        ]),
        checks: vec![
            Check {
                match_: "writer:".into(),
                command: CHECK_WRITER.into(),
            },
            Check {
                match_: "reader:".into(),
                command: reader_check("="),
            },
            Check {
                match_: "round trip".into(),
                command: CHECK_ROUND.into(),
            },
        ],
        ..Scenario::default()
    }
}

/// A review-fix round: re-implements the writer with documentation.
pub fn impl_fix() -> ImplRound {
    round(
        &[("src/writer.sh", WRITER_SH_V2)],
        "Addressed review: documented the writer",
    )
}

impl Env {
    /// Creates the project repository on branch main.
    pub fn make_repo(&mut self) {
        let files = [
            ("README.md", "# kvtool\n\nTiny key=value shell toolkit.\n"),
            ("Makefile", MAKEFILE),
            ("tests/run.sh", RUN_TESTS),
            ("src/.gitkeep", ""),
        ];
        must(std::fs::create_dir_all(&self.repo), "mkdir repo");
        let repo = self.repo.clone();
        self.git(&repo, &["init", "-q", "-b", "main"]);
        for (p, c) in files {
            let full = repo.join(p);
            must(
                std::fs::create_dir_all(full.parent().expect("parent")),
                "mkdir",
            );
            must(std::fs::write(&full, c), "write file");
        }
        self.git(&repo, &["add", "-A"]);
        self.git(
            &repo,
            &[
                "-c",
                "user.name=Owner",
                "-c",
                "user.email=owner@example.com",
                "commit",
                "-q",
                "-m",
                "initial",
            ],
        );
    }
}
