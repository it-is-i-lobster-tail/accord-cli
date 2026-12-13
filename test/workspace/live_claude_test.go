package workspace

import (
	"context"
	"crypto/rand"
	"encoding/json"
	"fmt"
	"os"
	"testing"
	"time"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/provider"
)

func uuidV4() string {
	b := make([]byte, 16)
	_, _ = rand.Read(b)
	b[6] = b[6]&0x0f | 0x40
	b[8] = b[8]&0x3f | 0x80
	return fmt.Sprintf("%x-%x-%x-%x-%x", b[0:4], b[4:6], b[6:8], b[8:10], b[10:])
}

// TestLiveClaudeAdapterRunAndResume is the only test that makes real model
// calls (two, model haiku). It is opt-in: ACCORD_LIVE_CLAUDE=1, and the claude
// CLI must already be authenticated.
func TestLiveClaudeAdapterRunAndResume(t *testing.T) {
	if os.Getenv("ACCORD_LIVE_CLAUDE") != "1" {
		t.Skip("live Claude test skipped: set ACCORD_LIVE_CLAUDE=1 (needs an authenticated `claude` CLI; makes 2 real haiku calls)")
	}
	p, err := provider.New("claude", model.ProviderConfig{Kind: "claude", Binary: "claude"})
	if err != nil {
		t.Fatal(err)
	}
	dir := t.TempDir()
	schema := json.RawMessage(`{"type":"object","properties":{"summary":{"type":"string"}},"required":["summary"],"additionalProperties":false}`)
	sid := uuidV4()
	inv := provider.Invocation{
		SessionID:    sid,
		WorkDir:      dir,
		Prompt:       `Reply with the JSON object {"summary":"ok"} and nothing else`,
		Model:        "haiku",
		Access:       provider.AccessReadOnly,
		OutputSchema: schema,
		Timeout:      2 * time.Minute,
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Minute)
	defer cancel()

	res, err := p.Run(ctx, inv)
	if err != nil {
		t.Fatalf("first run: %v (result %+v)", err, res)
	}
	t.Logf("first: session=%s final=%q output=%s cost=%v dur=%v", res.SessionID, res.Final, res.Output, res.CostUSD, res.Duration)
	if res.SessionID == "" {
		t.Error("no session id")
	}
	var out struct {
		Summary string `json:"summary"`
	}
	if err := json.Unmarshal(res.Output, &out); err != nil || out.Summary == "" {
		t.Fatalf("output did not parse: %s (%v)", res.Output, err)
	}

	inv2 := inv
	inv2.SessionID = res.SessionID
	inv2.Resume = true
	inv2.Prompt = `Reply again with the JSON object {"summary":"ok"} and nothing else`
	res2, err := p.Run(ctx, inv2)
	if err != nil {
		t.Fatalf("resume run: %v (result %+v)", err, res2)
	}
	t.Logf("resume: session=%s final=%q output=%s", res2.SessionID, res2.Final, res2.Output)
	if res2.SessionID == "" {
		t.Error("resume returned no session id")
	}
	if err := json.Unmarshal(res2.Output, &out); err != nil || out.Summary == "" {
		t.Fatalf("resume output did not parse: %s (%v)", res2.Output, err)
	}
}
