package coord

import (
	"context"
	"crypto/hmac"
	"crypto/rand"
	"crypto/sha256"
	"crypto/subtle"
	"encoding/hex"
	"errors"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/store"
)

// Assignment bearer tokens.
//
// The store keeps only sha256(token) in Assignment.TokenHash and (as of this
// writing) offers no method to change TokenHash after creation. Tokens are
// therefore derived: token = hex(HMAC-SHA256(secret, assignmentID)), where
// secret is 32 random bytes kept in meta[coord.token_secret]. Credential
// recomputes the token instead of rotating it. If the store grows a
// `SetAssignmentTokenHash(id, hash string) error` method on *store.Tx,
// Credential switches to true rotation (a fresh random token per call)
// automatically.

type tokenHashSetter interface {
	SetAssignmentTokenHash(id, hash string) error
}

func (c *Coordinator) derivedToken(assignmentID string) string {
	m := hmac.New(sha256.New, c.secret)
	m.Write([]byte("accord-assignment-token/" + assignmentID))
	return hex.EncodeToString(m.Sum(nil))
}

func tokenHash(token string) string { return sha256Hex([]byte(token)) }

// Credential issues a bearer credential for an assignment, for in-process
// use by the executor only. It is never exposed through api.Service.
func (c *Coordinator) Credential(ctx context.Context, assignmentID string) (api.Credential, error) {
	var tok string
	probe := false
	err := c.db.Read(ctx, func(tx *store.Tx) error {
		a, err := tx.GetAssignment(assignmentID)
		if err != nil {
			return err
		}
		if a.State != model.AssignmentActive {
			return api.Errorf(api.CodeUnauthorized, "assignment %s is %s", assignmentID, a.State)
		}
		_, probe = any(tx).(tokenHashSetter)
		return nil
	})
	if err != nil {
		return api.Credential{}, mapErr(err)
	}
	if !probe {
		tok = c.derivedToken(assignmentID)
		return api.Credential{AssignmentID: assignmentID, Token: tok}, nil
	}
	b := make([]byte, 32)
	if _, err := rand.Read(b); err != nil {
		return api.Credential{}, err
	}
	tok = hex.EncodeToString(b)
	err = c.db.Write(ctx, func(tx *store.Tx) error {
		return any(tx).(tokenHashSetter).SetAssignmentTokenHash(assignmentID, tokenHash(tok))
	})
	if err != nil {
		return api.Credential{}, mapErr(err)
	}
	return api.Credential{AssignmentID: assignmentID, Token: tok}, nil
}

// initialTokenHash is the TokenHash stored for a new assignment.
func (c *Coordinator) initialTokenHash(assignmentID string) string {
	return tokenHash(c.derivedToken(assignmentID))
}

// authenticate resolves a credential to an actor. Empty AssignmentID is the
// user (the socket is owner-only); a token without an assignment is
// rejected. Agents must present an active assignment whose token hash
// matches.
func authenticate(tx *store.Tx, cred api.Credential) (model.Actor, *model.Assignment, error) {
	if cred.AssignmentID == "" {
		if cred.Token != "" {
			return model.Actor{}, nil, api.Errorf(api.CodeUnauthorized, "token given without an assignment ID")
		}
		return model.Actor{Persona: model.PersonaUser}, nil, nil
	}
	a, err := tx.GetAssignment(cred.AssignmentID)
	if errors.Is(err, store.ErrNotFound) {
		return model.Actor{}, nil, api.Errorf(api.CodeUnauthorized, "unknown assignment")
	}
	if err != nil {
		return model.Actor{}, nil, err
	}
	if a.State != model.AssignmentActive {
		return model.Actor{}, nil, api.Errorf(api.CodeUnauthorized, "assignment %s is %s", a.ID, a.State)
	}
	got := tokenHash(cred.Token)
	if cred.Token == "" || subtle.ConstantTimeCompare([]byte(got), []byte(a.TokenHash)) != 1 {
		return model.Actor{}, nil, api.Errorf(api.CodeUnauthorized, "invalid token for assignment %s", a.ID)
	}
	return model.Actor{Persona: a.Persona, AssignmentID: a.ID}, &a, nil
}
