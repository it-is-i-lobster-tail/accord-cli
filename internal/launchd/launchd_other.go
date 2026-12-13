//go:build !darwin

package launchd

// Install is only available on macOS.
func Install(label, accorddPath, dataDir string) (string, error) { return "", ErrUnsupported }

// Uninstall is only available on macOS.
func Uninstall(label string) error { return ErrUnsupported }

// Status is only available on macOS.
func Status(label string) (string, error) { return "", ErrUnsupported }
