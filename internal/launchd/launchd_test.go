package launchd

import (
	"bytes"
	"encoding/xml"
	"errors"
	"io"
	"runtime"
	"strings"
	"testing"
)

// parsePlist walks the top-level dict into key -> raw values.
func parsePlist(t *testing.T, b []byte) map[string]string {
	t.Helper()
	dec := xml.NewDecoder(bytes.NewReader(b))
	dec.Strict = true
	out := map[string]string{}
	var stack []string
	var lastKey, text string
	for {
		tok, err := dec.Token()
		if err == io.EOF {
			break
		}
		if err != nil {
			t.Fatalf("malformed XML: %v\n%s", err, b)
		}
		switch v := tok.(type) {
		case xml.StartElement:
			stack = append(stack, v.Name.Local)
			text = ""
			if len(stack) == 3 && (v.Name.Local == "true" || v.Name.Local == "false") {
				out[lastKey] = v.Name.Local
			}
		case xml.CharData:
			text += string(v)
		case xml.EndElement:
			depth := len(stack)
			stack = stack[:depth-1]
			if depth == 3 && v.Name.Local == "key" {
				lastKey = text
			} else if depth == 3 && (v.Name.Local == "string" || v.Name.Local == "integer") {
				out[lastKey] = text
			} else if depth >= 4 && v.Name.Local == "string" {
				// nested (ProgramArguments array or EnvironmentVariables dict)
				out[lastKey+"/"+v.Name.Local] += text + "\n"
			} else if depth == 4 && v.Name.Local == "key" {
				out[lastKey+"/key"] += text + "\n"
			}
		}
	}
	return out
}

func TestPlist(t *testing.T) {
	dir := `/Users/a&b/Library/Application Support/Accord <x>`
	b := Plist(DefaultLabel, "/opt/accord/bin/accordd", dir)
	m := parsePlist(t, b)
	if m["Label"] != DefaultLabel || m["RunAtLoad"] != "true" || m["KeepAlive"] != "true" || m["ProcessType"] != "Background" {
		t.Fatalf("%v", m)
	}
	if m["StandardOutPath"] != dir+"/logs/accordd.out.log" || m["StandardErrorPath"] != dir+"/logs/accordd.err.log" {
		t.Fatalf("log paths: %q", m["StandardOutPath"])
	}
	if !strings.Contains(m["ProgramArguments/string"], "/opt/accord/bin/accordd") {
		t.Fatalf("program: %q", m["ProgramArguments/string"])
	}
	env := m["EnvironmentVariables/string"]
	if !strings.Contains(env, dir+"\n") || !strings.Contains(env, "/opt/homebrew/bin:/usr/local/bin") || !strings.Contains(env, "/opt/accord/bin") {
		t.Fatalf("env: %q", env)
	}
	if !strings.Contains(m["EnvironmentVariables/key"], "ACCORD_HOME") {
		t.Fatal("ACCORD_HOME key")
	}
	if !bytes.Contains(b, []byte("a&amp;b")) || !bytes.Contains(b, []byte("&lt;x&gt;")) {
		t.Fatal("paths not escaped")
	}
}

func TestUnsupportedOffDarwin(t *testing.T) {
	if runtime.GOOS == "darwin" {
		t.Skip("darwin")
	}
	if _, err := Install(DefaultLabel, "/x", "/y"); !errors.Is(err, ErrUnsupported) {
		t.Fatal(err)
	}
	if err := Uninstall(DefaultLabel); !errors.Is(err, ErrUnsupported) {
		t.Fatal(err)
	}
	if _, err := Status(DefaultLabel); !errors.Is(err, ErrUnsupported) {
		t.Fatal(err)
	}
}
