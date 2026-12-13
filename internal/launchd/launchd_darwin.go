//go:build darwin

package launchd

import (
	"bytes"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

func domain() string { return fmt.Sprintf("gui/%d", os.Getuid()) }

func launchctl(args ...string) (string, error) {
	var out bytes.Buffer
	cmd := exec.Command("launchctl", args...)
	cmd.Stdout, cmd.Stderr = &out, &out
	err := cmd.Run()
	s := strings.TrimSpace(out.String())
	if err != nil {
		return s, fmt.Errorf("launchctl %s: %v: %s", strings.Join(args, " "), err, s)
	}
	return s, nil
}

// Install writes the LaunchAgent plist and (re)loads it with
// `launchctl bootstrap gui/<uid>`. It returns the plist path.
func Install(label, accorddPath, dataDir string) (string, error) {
	if !filepath.IsAbs(accorddPath) {
		return "", fmt.Errorf("accordd path must be absolute: %s", accorddPath)
	}
	if _, err := os.Stat(accorddPath); err != nil {
		return "", fmt.Errorf("accordd binary: %w", err)
	}
	p, err := PlistPath(label)
	if err != nil {
		return "", err
	}
	if err := os.MkdirAll(LogDir(dataDir), 0o700); err != nil {
		return "", err
	}
	if err := os.MkdirAll(filepath.Dir(p), 0o755); err != nil {
		return "", err
	}
	if err := os.WriteFile(p, Plist(label, accorddPath, dataDir), 0o644); err != nil {
		return "", err
	}
	_, _ = launchctl("bootout", domain()+"/"+label) // not loaded is fine
	if _, err := launchctl("bootstrap", domain(), p); err != nil {
		return p, err
	}
	return p, nil
}

// Uninstall unloads the agent (`launchctl bootout`) and removes the plist.
func Uninstall(label string) error {
	p, err := PlistPath(label)
	if err != nil {
		return err
	}
	_, berr := launchctl("bootout", domain()+"/"+label)
	if rerr := os.Remove(p); rerr != nil && !os.IsNotExist(rerr) {
		return rerr
	}
	if berr != nil && !strings.Contains(berr.Error(), "No such process") && !strings.Contains(berr.Error(), "Could not find") {
		return berr
	}
	return nil
}

// Status returns the output of `launchctl print gui/<uid>/<label>`.
func Status(label string) (string, error) {
	return launchctl("print", domain()+"/"+label)
}
