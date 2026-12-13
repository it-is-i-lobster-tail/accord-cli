package coord

import (
	"crypto/sha256"
	"encoding/binary"
	"fmt"
	"math/rand/v2"
	"strconv"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/board"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

type asgStatus int

const (
	asgReady   asgStatus = iota // assignment available
	asgBlocked                  // impossible (w.blocked set)
	asgAsked                    // a manual_model question was just raised
	asgWaiting                  // a manual_model question is already open
)

// ReasonNoIndependentProvider is the StatusReason of an objective blocked
// because provider independence cannot be satisfied.
const ReasonNoIndependentProvider = "no_independent_provider"

// exclusion returns the provider a persona must differ from for subject:
// the challenger differs from the architect, the reviewer from the task's
// implementer.
func (w *wtx) exclusion(b *board.Board, per model.Persona, subject string) string {
	switch per {
	case model.PersonaChallenger:
		if a, err := w.tx.FindAssignment(w.objID, model.PersonaArchitect, w.objID); err == nil {
			return a.Provider
		}
		if lb, ok := b.LatestBaseline(); ok {
			for _, a := range b.ApprovalsFor(lb.Rec.ID) {
				if a.Data.Persona == model.PersonaArchitect && a.Data.Provider != "" {
					return a.Data.Provider
				}
			}
		}
	case model.PersonaReviewer:
		if a, err := w.tx.FindAssignment(w.objID, model.PersonaImplementer, subject); err == nil {
			return a.Provider
		}
	}
	return ""
}

// candidateProfiles returns the role's profiles that exist and satisfy
// provider independence, or a blocking reason.
func candidateProfiles(cfg model.Config, per model.Persona, exclude string) ([]model.WeightedProfile, model.RoleConfig, string) {
	role, ok := cfg.Roles[per]
	if !ok || len(role.Profiles) == 0 {
		return nil, role, "no_profile_configured_for_" + string(per)
	}
	var valid, indep []model.WeightedProfile
	for _, wp := range role.Profiles {
		p, ok := cfg.Profiles[wp.Profile]
		if !ok {
			continue
		}
		valid = append(valid, wp)
		if exclude == "" || p.Provider != exclude {
			indep = append(indep, wp)
		}
	}
	if len(valid) == 0 {
		return nil, role, "no_profile_configured_for_" + string(per)
	}
	if len(indep) == 0 {
		if cfg.AllowSameProvider {
			return valid, role, ""
		}
		return nil, role, ReasonNoIndependentProvider
	}
	return indep, role, ""
}

// chooseProfile applies the selection rule with a seed derived from the
// objective, persona and subject, so a replay makes the same choice.
func chooseProfile(sel string, profiles []model.WeightedProfile, objID string, per model.Persona, subject string) string {
	if len(profiles) == 1 || sel == model.SelectFixed || sel == "" {
		return profiles[0].Profile
	}
	sum := sha256.Sum256([]byte(objID + "/" + string(per) + "/" + subject))
	r := rand.New(rand.NewPCG(binary.BigEndian.Uint64(sum[:8]), binary.BigEndian.Uint64(sum[8:16])))
	if sel == model.SelectWeighted {
		total := 0.0
		for _, p := range profiles {
			total += weight(p)
		}
		x := r.Float64() * total
		for _, p := range profiles {
			x -= weight(p)
			if x < 0 {
				return p.Profile
			}
		}
		return profiles[len(profiles)-1].Profile
	}
	return profiles[r.IntN(len(profiles))].Profile
}

func weight(p model.WeightedProfile) float64 {
	if p.Weight <= 0 {
		return 1
	}
	return p.Weight
}

// ensureAssignment returns the active assignment for (persona, subject),
// creating one if needed.
func (w *wtx) ensureAssignment(b *board.Board, per model.Persona, subject, exclude string) (model.Assignment, asgStatus, error) {
	if a, err := w.tx.FindAssignment(w.objID, per, subject); err == nil {
		return a, asgReady, nil
	}
	return w.newAssignment(b, per, subject, exclude)
}

// freshAssignment releases any active assignment for (persona, subject) and
// creates a new one (tester: a fresh session for every verify job).
func (w *wtx) freshAssignment(b *board.Board, per model.Persona, subject string) (model.Assignment, asgStatus, error) {
	all, err := w.tx.ListAssignments(w.objID)
	if err != nil {
		return model.Assignment{}, asgBlocked, err
	}
	for _, a := range all {
		if a.Persona == per && a.SubjectID == subject && a.State == model.AssignmentActive {
			a.State = model.AssignmentReleased
			if err := w.tx.UpdateAssignment(a); err != nil {
				return model.Assignment{}, asgBlocked, err
			}
		}
	}
	return w.newAssignment(b, per, subject, w.exclusion(b, per, subject))
}

func (w *wtx) newAssignment(b *board.Board, per model.Persona, subject, exclude string) (model.Assignment, asgStatus, error) {
	cfg, err := w.config()
	if err != nil {
		return model.Assignment{}, asgBlocked, err
	}
	profiles, role, reason := candidateProfiles(cfg, per, exclude)
	if reason != "" {
		w.blocked = reason
		return model.Assignment{}, asgBlocked, nil
	}
	if role.Selection == model.SelectManual {
		opts := make([]model.Option, 0, len(profiles))
		for _, wp := range profiles {
			p := cfg.Profiles[wp.Profile]
			label := wp.Profile + " (" + p.Provider
			if p.Model != "" {
				label += " " + p.Model
			}
			opts = append(opts, model.Option{Key: wp.Profile, Label: label + ")",
				Consequences: fmt.Sprintf("The %s for %s runs on profile %s.", per, subject, wp.Profile)})
		}
		asked, err := w.escalate(b, model.Question{
			Title:          fmt.Sprintf("Choose a model for the %s", per),
			Context:        fmt.Sprintf("The %s role is configured for manual selection; work on %s waits for your choice.", per, subject),
			Options:        opts,
			Recommendation: opts[0].Key,
			Escalation:     escManualModel, SubjectID: string(per) + "/" + subject,
		})
		if err != nil {
			return model.Assignment{}, asgBlocked, err
		}
		if asked {
			return model.Assignment{}, asgAsked, nil
		}
		return model.Assignment{}, asgWaiting, nil
	}
	a, err := w.createAssignment(per, subject, chooseProfile(role.Selection, profiles, w.objID, per, subject))
	if err != nil {
		return a, asgBlocked, err
	}
	return a, asgReady, nil
}

// createAssignment stores a new active assignment on the given profile.
func (w *wtx) createAssignment(per model.Persona, subject, profile string) (model.Assignment, error) {
	cfg, err := w.config()
	if err != nil {
		return model.Assignment{}, err
	}
	p, ok := cfg.Profiles[profile]
	if !ok {
		return model.Assignment{}, api.Errorf(api.CodeInvalid, "unknown profile %q", profile)
	}
	if !cfg.AllowSameProvider {
		b, err := w.board()
		if err != nil {
			return model.Assignment{}, err
		}
		if ex := w.exclusion(b, per, subject); ex != "" && ex == p.Provider {
			return model.Assignment{}, api.Errorf(api.CodeInvalid, "profile %s uses provider %s; the %s must use a different provider", profile, ex, per)
		}
	}
	all, err := w.tx.ListAssignments(w.objID)
	if err != nil {
		return model.Assignment{}, err
	}
	n := 0
	for _, a := range all {
		if a.Persona == per && a.SubjectID == subject {
			n++
		}
	}
	id := "asg_" + hash16(w.objID+"/"+string(per)+"/"+subject+"/"+strconv.Itoa(n))
	a := model.Assignment{ID: id, ObjectiveID: w.objID, Persona: per, SubjectID: subject, Profile: profile,
		Provider: p.Provider, Model: p.Model, Effort: p.Effort, TokenHash: w.c.initialTokenHash(id),
		State: model.AssignmentActive, CreatedAt: w.c.now()}
	if err := w.tx.CreateAssignment(a); err != nil {
		return a, mapErr(err)
	}
	return a, w.event(model.EvAssignmentMade, "", 0, coordinatorActor, map[string]any{
		"assignment_id": id, "persona": per, "subject_id": subject, "profile": profile, "provider": p.Provider, "model": p.Model})
}
