//go:build !linux && !darwin

package rpc

import "errors"

var errPeerUnsupported = errors.New("peer credentials unsupported")

// lockFile is a no-op where flock is unavailable; the dial test in Listen
// still refuses to replace a live socket.
func lockFile(path string) (func(), error) { return func() {}, nil }
