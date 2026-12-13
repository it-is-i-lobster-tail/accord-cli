// Package rpc carries api.Service over a Unix stream socket.
//
// Wire protocol: newline-delimited JSON. Each request is one line
//
//	{"id":1,"method":"report","cred":{...},"params":{...}}
//
// answered by exactly one line
//
//	{"id":1,"result":...}   or   {"id":1,"error":{"code":"conflict","message":"...","details":{...}}}
//
// Requests on one connection are processed sequentially, in order. Clients
// open several connections for concurrency. Errors carry api.Error intact so
// api.CodeOf works on the client side. Only the socket owner's UID may
// connect (peer credentials are checked on accept).
package rpc

import (
	"encoding/json"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
)

// Method names; one per api.Service method.
const (
	MethodReport         = "report"
	MethodSnapshot       = "snapshot"
	MethodEvents         = "events"
	MethodAck            = "ack"
	MethodView           = "view"
	MethodListObjectives = "list_objectives"
	MethodGetRecord      = "get_record"
	MethodActivity       = "activity"
	MethodPutArtifact    = "put_artifact"
	MethodGetArtifact    = "get_artifact"
	MethodStatus         = "status"
	MethodBackup         = "backup"
)

// MaxMessageSize bounds one encoded request or response line. Artifacts are
// base64-encoded inside JSON (4/3 expansion), so this admits artifacts of
// roughly 64 MiB.
const MaxMessageSize = 96 << 20

// MaxArtifactSize is the largest artifact the transport is meant to carry.
const MaxArtifactSize = 64 << 20

// Request is one wire request.
type Request struct {
	ID     uint64          `json:"id"`
	Method string          `json:"method"`
	Cred   api.Credential  `json:"cred"`
	Params json.RawMessage `json:"params,omitempty"`
}

// Response is one wire response; exactly one of Result/Error is set.
type Response struct {
	ID     uint64          `json:"id"`
	Result json.RawMessage `json:"result,omitempty"`
	Error  *api.Error      `json:"error,omitempty"`
}

// Param shapes for methods whose Service arguments are not a request struct.
type activityParams struct {
	ObjectiveID string `json:"objective_id"`
}

type getArtifactParams struct {
	SHA256 string `json:"sha256"`
}

type backupParams struct {
	DestDir string `json:"dest_dir"`
}
