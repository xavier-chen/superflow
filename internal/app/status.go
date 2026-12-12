package app

import (
	"context"
	"errors"
	"math"
	"sort"
	"time"

	"github.com/quic-go/quic-go"

	"superflow.local/superflow/internal/audio"
	"superflow.local/superflow/internal/config"
	"superflow.local/superflow/internal/i18n"
	"superflow.local/superflow/internal/transport"
)

type PeerStatus struct {
	Gain                                  float64 `json:"gain"`
	ID                                    string  `json:"id"`
	Name                                  string  `json:"name"`
	Address                               string  `json:"address"`
	Window                                bool    `json:"window_sharing"`
	WindowBrowser                         bool    `json:"window_browser"`
	WindowScopes                          bool    `json:"window_scopes"`
	RTTMS                                 float64 `json:"rtt_ms"`
	BytesSent, BytesReceived, PacketsLost uint64
	DroppedAudio, DroppedMotion           uint64
	Audio                                 audio.PeerStats `json:"audio"`
}
type Status struct {
	Name, Mode, State, Target, ListenAddress, LastError string
	Started                                             time.Time
	Input, Clipboard                                    bool
	Peers                                               []PeerStatus
	Screens                                             []config.Screen
	CanControl                                          bool
	CaptureError                                        string
}

// Snapshot contains operational metadata only, never tokens, certificates or clipboard contents.
func (a *App) Snapshot() Status {
	a.mu.Lock()
	defer a.mu.Unlock()
	s := Status{Name: a.config.Name, Mode: a.config.Mode, State: a.status, Target: a.focus.Load().(string), ListenAddress: a.listenAddress, LastError: a.lastError, Started: a.started, Input: a.config.Input, Clipboard: a.config.Clipboard, Screens: append([]config.Screen(nil), a.config.Screens...), CanControl: a.canControl, CaptureError: a.captureError}
	for _, peer := range a.peers {
		n := peer.Statistics()
		p := PeerStatus{ID: peer.Peer.ID, Name: peer.Peer.Name, Address: peer.RemoteAddr(), Window: peer.Peer.Window, WindowBrowser: peer.Peer.WindowBrowser, WindowScopes: peer.Peer.WindowScopes, RTTMS: float64(n.SmoothedRTT) / float64(time.Millisecond), BytesSent: n.BytesSent, BytesReceived: n.BytesReceived, PacketsLost: n.PacketsLost, DroppedAudio: peer.DroppedAudio.Load(), DroppedMotion: peer.DroppedMotion.Load()}
		if a.audio != nil {
			p.Audio = a.audio.Stats(peer.Peer.ID)
			p.Gain = a.audio.Gain(peer.Peer.ID)
		}
		s.Peers = append(s.Peers, p)
	}
	sort.Slice(s.Peers, func(i, j int) bool { return s.Peers[i].Name < s.Peers[j].Name })
	return s
}

func (a *App) OpenWindow(ctx context.Context, id string) (*quic.Stream, error) {
	a.mu.Lock()
	var target *transport.Session
	for _, peer := range a.peers {
		if peer.Peer.ID == id {
			target = peer
			break
		}
	}
	a.mu.Unlock()
	if target == nil {
		return nil, errors.New(i18n.T("The target device is offline"))
	}
	return target.OpenWindow(ctx)
}
func (a *App) Select(name string) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if !a.canControl || a.router == nil {
		return errors.New(i18n.T("Local keyboard and mouse capture is not running"))
	}
	return a.router.Select(name)
}
func (a *App) ReturnLocal() error { return a.Select(a.config.Name) }
func (a *App) SetGain(name string, gain float64) error {
	if math.IsNaN(gain) || math.IsInf(gain, 0) || gain < 0 || gain > 2 {
		return errors.New("invalid gain")
	}
	a.mu.Lock()
	defer a.mu.Unlock()
	a.gains[name] = gain
	peer := a.peers[name]
	if peer == nil || a.audio == nil {
		return nil
	}
	a.audio.SetGain(peer.Peer.ID, gain)
	return nil
}
