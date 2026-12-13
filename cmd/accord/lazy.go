package main

import (
	"context"
	"encoding/json"
	"sync"

	"github.com/it-is-i-lobster-tail/accord-cli/internal/api"
	"github.com/it-is-i-lobster-tail/accord-cli/internal/model"
)

// lazyService connects on first use and retries the connection on later
// calls while it fails, so `accord mcp` can start before accordd.
type lazyService struct {
	connect func() (api.Service, error)
	mu      sync.Mutex
	svc     api.Service
}

func (l *lazyService) get() (api.Service, error) {
	l.mu.Lock()
	defer l.mu.Unlock()
	if l.svc != nil {
		return l.svc, nil
	}
	s, err := l.connect()
	if err != nil {
		return nil, err
	}
	l.svc = s
	return s, nil
}

func (l *lazyService) Report(ctx context.Context, c api.Credential, r api.ReportRequest) (*api.Receipt, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.Report(ctx, c, r)
}

func (l *lazyService) Snapshot(ctx context.Context, c api.Credential, r api.SnapshotRequest) (*api.Snapshot, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.Snapshot(ctx, c, r)
}

func (l *lazyService) Events(ctx context.Context, c api.Credential, r api.EventsRequest) (*api.EventsPage, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.Events(ctx, c, r)
}

func (l *lazyService) Ack(ctx context.Context, c api.Credential, r api.AckRequest) (*api.AckResponse, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.Ack(ctx, c, r)
}

func (l *lazyService) View(ctx context.Context, c api.Credential, r api.ViewRequest) (json.RawMessage, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.View(ctx, c, r)
}

func (l *lazyService) ListObjectives(ctx context.Context, c api.Credential) ([]model.Record, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.ListObjectives(ctx, c)
}

func (l *lazyService) GetRecord(ctx context.Context, c api.Credential, r api.GetRecordRequest) (*api.RecordWithHistory, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.GetRecord(ctx, c, r)
}

func (l *lazyService) Activity(ctx context.Context, c api.Credential, id string) (*api.Activity, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.Activity(ctx, c, id)
}

func (l *lazyService) PutArtifact(ctx context.Context, c api.Credential, r api.PutArtifactRequest) (*model.ArtifactRef, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.PutArtifact(ctx, c, r)
}

func (l *lazyService) GetArtifact(ctx context.Context, c api.Credential, sha string) ([]byte, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.GetArtifact(ctx, c, sha)
}

func (l *lazyService) Status(ctx context.Context, c api.Credential) (*api.Status, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.Status(ctx, c)
}

func (l *lazyService) Backup(ctx context.Context, c api.Credential, dir string) (*api.BackupResult, error) {
	s, err := l.get()
	if err != nil {
		return nil, err
	}
	return s.Backup(ctx, c, dir)
}

var _ api.Service = (*lazyService)(nil)
