// Package launchd installs accordd as a macOS user LaunchAgent.
package launchd

import (
	"bytes"
	"encoding/xml"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
)

// DefaultLabel is the LaunchAgent label.
const DefaultLabel = "com.accord.accordd"

// ErrUnsupported is returned by Install/Uninstall/Status on non-macOS systems.
var ErrUnsupported = errors.New("launchd is only available on macOS; run `accordd` directly")

// DefaultPATH is the PATH given to accordd so provider CLIs (claude, codex)
// installed by Homebrew or npm are found.
const DefaultPATH = "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"

// PlistPath returns ~/Library/LaunchAgents/<label>.plist.
func PlistPath(label string) (string, error) {
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	return filepath.Join(home, "Library", "LaunchAgents", label+".plist"), nil
}

// LogDir returns <dataDir>/logs.
func LogDir(dataDir string) string { return filepath.Join(dataDir, "logs") }

// Plist renders a user LaunchAgent property list that runs accorddPath with
// ACCORD_HOME=dataDir: RunAtLoad, KeepAlive, ProcessType Background, stdout
// and stderr appended to <dataDir>/logs/accordd.{out,err}.log, and a PATH
// that includes /opt/homebrew/bin and /usr/local/bin (plus ~/.local/bin and
// the directory of accorddPath).
func Plist(label, accorddPath, dataDir string) []byte {
	path := DefaultPATH
	extra := []string{filepath.Dir(accorddPath)}
	if home, err := os.UserHomeDir(); err == nil {
		extra = append(extra, filepath.Join(home, ".local", "bin"))
	}
	for _, d := range extra {
		if d != "" && d != "." && !strings.Contains(":"+path+":", ":"+d+":") {
			path += ":" + d
		}
	}
	logs := LogDir(dataDir)
	var b bytes.Buffer
	b.WriteString(xml.Header)
	b.WriteString(`<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">` + "\n")
	b.WriteString(`<plist version="1.0">` + "\n<dict>\n")
	key := func(k string) { fmt.Fprintf(&b, "\t<key>%s</key>\n", esc(k)) }
	str := func(k, v string) { key(k); fmt.Fprintf(&b, "\t<string>%s</string>\n", esc(v)) }
	boolean := func(k string, v bool) {
		key(k)
		if v {
			b.WriteString("\t<true/>\n")
		} else {
			b.WriteString("\t<false/>\n")
		}
	}
	str("Label", label)
	key("ProgramArguments")
	fmt.Fprintf(&b, "\t<array>\n\t\t<string>%s</string>\n\t</array>\n", esc(accorddPath))
	key("EnvironmentVariables")
	b.WriteString("\t<dict>\n")
	fmt.Fprintf(&b, "\t\t<key>ACCORD_HOME</key>\n\t\t<string>%s</string>\n", esc(dataDir))
	fmt.Fprintf(&b, "\t\t<key>PATH</key>\n\t\t<string>%s</string>\n", esc(path))
	b.WriteString("\t</dict>\n")
	str("WorkingDirectory", dataDir)
	boolean("RunAtLoad", true)
	boolean("KeepAlive", true)
	str("ProcessType", "Background")
	key("ThrottleInterval")
	b.WriteString("\t<integer>10</integer>\n")
	str("StandardOutPath", filepath.Join(logs, "accordd.out.log"))
	str("StandardErrorPath", filepath.Join(logs, "accordd.err.log"))
	b.WriteString("</dict>\n</plist>\n")
	return b.Bytes()
}

func esc(s string) string {
	var b bytes.Buffer
	xml.EscapeText(&b, []byte(s))
	return b.String()
}
