//go:build !linux && !darwin

package rpc

import "net"

// peerUID is unsupported here; the server then relies on the 0600 socket in
// a 0700 directory.
func peerUID(c *net.UnixConn) (int, error) { return -1, errPeerUnsupported }
