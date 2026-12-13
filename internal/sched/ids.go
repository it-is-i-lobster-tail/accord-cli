package sched

import (
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"fmt"
	"strconv"
)

// attemptID is deterministic in (job, attempt number): a claim that is
// replayed computes the same ID, and UNIQUE(job_id, n) in the store makes a
// second claim of the same attempt impossible.
func attemptID(jobID string, n int) string {
	sum := sha256.Sum256([]byte(jobID + "/" + strconv.Itoa(n)))
	return "att_" + hex.EncodeToString(sum[:])[:16]
}

// requestIDFor is the attempt's pre-allocated report request ID.
func requestIDFor(attemptID string) string { return "att:" + attemptID }

// newSessionID returns a random RFC 4122 version 4 UUID.
func newSessionID() string {
	var b [16]byte
	if _, err := rand.Read(b[:]); err != nil {
		panic(err) // crypto/rand never fails on supported platforms
	}
	b[6] = (b[6] & 0x0f) | 0x40
	b[8] = (b[8] & 0x3f) | 0x80
	return fmt.Sprintf("%x-%x-%x-%x-%x", b[0:4], b[4:6], b[6:8], b[8:10], b[10:16])
}
