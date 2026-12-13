package e2e

import (
	"os"
	"path/filepath"

	"github.com/it-is-i-lobster-tail/accord-cli/test/e2e/scenario"
)

// The project under work is a tiny shell toolkit: a writer that emits
// key=value lines and a reader that finds a key in lines on stdin. `make
// test` runs tests/test_*.sh.

const makefile = ".PHONY: build test\n" +
	"build:\n" +
	"\t@for f in src/*.sh; do [ -e \"$$f\" ] || continue; sh -n \"$$f\" || exit 1; done\n" +
	"test: build\n" +
	"\t@sh tests/run.sh\n"

const runTests = `#!/bin/sh
# Runs every tests/test_*.sh from the repository root.
fail=0
for t in tests/test_*.sh; do
  [ -e "$t" ] || continue
  if sh "$t"; then echo "PASS $t"; else echo "FAIL $t"; fail=1; fi
done
exit $fail
`

const writerSh = `#!/bin/sh
# usage: writer.sh key value [key value ...]  -> one key=value line per pair
while [ $# -ge 2 ]; do
  printf '%s=%s\n' "$1" "$2"
  shift 2
done
`

const writerTest = `#!/bin/sh
out=$(sh src/writer.sh a 1 b 2)
want="a=1
b=2"
[ "$out" = "$want" ] || { echo "writer output wrong: $out"; exit 1; }
`

// readerEq parses key=value lines.
const readerEq = `#!/bin/sh
# usage: reader.sh key  -- reads key=value lines on stdin, prints the value
key="$1"
while IFS= read -r line; do
  case "$line" in
    "$key="*) printf '%s\n' "${line#"$key="}"; exit 0;;
  esac
done
exit 1
`

const readerEqTest = `#!/bin/sh
out=$(printf 'a=1\nb=2\n' | sh src/reader.sh b)
[ "$out" = "2" ] || { echo "reader gave: $out"; exit 1; }
`

// readerColon parses "key: value" lines: the deliberate cross-component
// defect (incompatible with the writer's key=value).
const readerColon = `#!/bin/sh
# usage: reader.sh key  -- reads "key: value" lines on stdin, prints the value
key="$1"
while IFS= read -r line; do
  case "$line" in
    "$key: "*) printf '%s\n' "${line#"$key: "}"; exit 0;;
  esac
done
exit 1
`

const readerColonTest = `#!/bin/sh
out=$(printf 'a: 1\nb: 2\n' | sh src/reader.sh b)
[ "$out" = "2" ] || { echo "reader gave: $out"; exit 1; }
`

// readerBoth accepts both separators (the fix for the defect).
const readerBoth = `#!/bin/sh
# usage: reader.sh key  -- reads key=value or "key: value" lines on stdin
key="$1"
while IFS= read -r line; do
  case "$line" in
    "$key="*) printf '%s\n' "${line#"$key="}"; exit 0;;
    "$key: "*) printf '%s\n' "${line#"$key: "}"; exit 0;;
  esac
done
exit 1
`

const readerBothTest = `#!/bin/sh
out=$(printf 'a: 1\nb: 2\n' | sh src/reader.sh b)
[ "$out" = "2" ] || { echo "colon form: reader gave: $out"; exit 1; }
out=$(printf 'a=1\nb=2\n' | sh src/reader.sh b)
[ "$out" = "2" ] || { echo "equals form: reader gave: $out"; exit 1; }
`

// Criteria (texts start with a word that is not a CLI prefix like unit:).
const (
	critWriter = "writer: emits one key=value line per key and value pair given on the command line"
	critReader = "reader: prints the value stored under a key from lines read on standard input"
	critRound  = "round trip: piping the writer output into the reader returns the original value"
)

var kvCriteria = []string{"unit:" + critWriter, "unit:" + critReader, "system:" + critRound}

const (
	checkWriter = `test "$(sh src/writer.sh a 1 b 2)" = "$(printf 'a=1\nb=2')"`
	checkRound  = `test "$(sh src/writer.sh a 1 b 2 | sh src/reader.sh b)" = 2`
)

func readerCheck(sep string) string {
	return `test "$(printf 'a` + sep + `1\nb` + sep + `2\n' | sh src/reader.sh b)" = 2`
}

// makeRepo creates the project repository on branch main.
func (e *env) makeRepo() {
	files := map[string]string{
		"README.md":    "# kvtool\n\nTiny key=value shell toolkit.\n",
		"Makefile":     makefile,
		"tests/run.sh": runTests,
		"src/.gitkeep": "",
	}
	must(e.t, os.MkdirAll(e.repo, 0o755))
	e.git(e.repo, "init", "-q", "-b", "main")
	for p, c := range files {
		full := filepath.Join(e.repo, p)
		must(e.t, os.MkdirAll(filepath.Dir(full), 0o755))
		must(e.t, os.WriteFile(full, []byte(c), 0o644))
	}
	e.git(e.repo, "add", "-A")
	e.git(e.repo, "-c", "user.name=Owner", "-c", "user.email=owner@example.com", "commit", "-q", "-m", "initial")
}

// kvScenario is the baseline scenario: writer task, then reader task that
// depends on it; everything is approved first time.
func kvScenario() *scenario.Scenario {
	return &scenario.Scenario{
		Plan: []scenario.PlanTask{
			{Key: "t1-writer", Title: "Writer", Description: "Implement src/writer.sh and its test.",
				Criteria: []string{"writer:"}, Tests: "make test"},
			{Key: "t2-reader", Title: "Reader", Description: "Implement src/reader.sh and its test.",
				Criteria: []string{"reader:", "round trip"}, Deps: []string{"t1-writer"}, Tests: "make test"},
		},
		Implement: map[string][]scenario.ImplRound{
			"t1-writer": {{Files: map[string]string{"src/writer.sh": writerSh, "tests/test_writer.sh": writerTest}, Summary: "Added the writer"}},
			"t2-reader": {{Files: map[string]string{"src/reader.sh": readerEq, "tests/test_reader.sh": readerEqTest}, Summary: "Added the reader"}},
		},
		Checks: []scenario.Check{
			{Match: "writer:", Command: checkWriter},
			{Match: "reader:", Command: readerCheck("=")},
			{Match: "round trip", Command: checkRound},
		},
	}
}

func scenarioImplFix() scenario.ImplRound {
	return scenario.ImplRound{Files: map[string]string{"src/writer.sh": writerShV2}, Summary: "Addressed review: documented the writer"}
}
