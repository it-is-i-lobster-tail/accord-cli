//go:build darwin

package rpc

import (
	"fmt"
	"net"
	"syscall"
)

const (
	solLocal      = 0 // SOL_LOCAL
	localPeerCred = 1 // LOCAL_PEERCRED -> struct xucred
	xucredVersion = 0 // XUCRED_VERSION
)

// peerUID returns the UID of the process on the other end of c using
// getsockopt(SOL_LOCAL, LOCAL_PEERCRED) (the mechanism behind getpeereid).
//
// The stdlib syscall package has no xucred getter, so this borrows
// GetsockoptICMPv6Filter, which performs a plain getsockopt into a 32-byte
// buffer. The kernel's sooptcopyout copies min(buffer, sizeof(xucred))
// bytes, so the buffer receives the leading fields of struct xucred:
// cr_version (u_int) and cr_uid (uid_t), which is all we need.
func peerUID(c *net.UnixConn) (int, error) {
	raw, err := c.SyscallConn()
	if err != nil {
		return -1, err
	}
	var f *syscall.ICMPv6Filter
	var serr error
	if err := raw.Control(func(fd uintptr) {
		f, serr = syscall.GetsockoptICMPv6Filter(int(fd), solLocal, localPeerCred)
	}); err != nil {
		return -1, err
	}
	if serr != nil {
		return -1, serr
	}
	if f.Filt[0] != xucredVersion {
		return -1, fmt.Errorf("unexpected xucred version %d", f.Filt[0])
	}
	return int(f.Filt[1]), nil
}
