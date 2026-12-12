package app

import (
	"superflow.local/superflow/internal/config"
	"superflow.local/superflow/internal/transport"
	"superflow.local/superflow/internal/wire"
)

// configurePeerLayout uses the connected device's paired layout. Keep the
// configured layout as a fallback for older peers and independent installs.
func (a *App) configurePeerLayout(peer transport.Hello) {
	if len(peer.ScreenPair) == 2 {
		var local, remote config.Screen
		for _, screen := range peer.ScreenPair {
			if screen.Name == a.config.Name {
				local = screen
			}
			if screen.Name == peer.Name {
				remote = screen
			}
		}
		if local.Name != "" && remote.Name != "" &&
			local.X >= -64 && local.X <= 64 && local.Y >= -64 && local.Y <= 64 &&
			remote.X >= -64 && remote.X <= 64 && remote.Y >= -64 && remote.Y <= 64 &&
			(local.X != remote.X || local.Y != remote.Y) {
			a.config.Screens = []config.Screen{local, remote}
		}
	}
	a.config.PlaceScreen(peer.Name)
	a.router.SetScreens(a.config.Screens)
}

// A receiver's epoch is scoped to its current peer. Transfer ownership only
// on a focus message, and clear injected state before accepting a new peer.
func (a *App) receivePeerInput(peer *transport.Session, event wire.Event) error {
	if event.Type == "focus" {
		if event.Epoch == 0 {
			return nil
		}
		accepted, err := a.claimPeerInput(peer, event)
		if peer.Peer.FocusAck {
			reply := wire.Event{Type: "focus_denied", Epoch: event.Epoch}
			if accepted {
				reply.Type = "focus_ack"
			}
			if !peer.SendInput(reply) {
				peer.Close()
			}
		}
		return err
	}
	a.inputMu.Lock()
	if a.inputOwner != peer || event.Epoch != a.inputEpoch {
		a.inputMu.Unlock()
		return nil
	}
	err := a.receiver.Apply(event)
	if event.Type == "blur" {
		a.inputOwner = nil
		a.inputEpoch = 0
	}
	a.inputMu.Unlock()
	if event.Type == "blur" {
		a.router.ReleaseInbound(peer.Peer.Name)
	}
	return err
}

func (a *App) claimPeerInput(peer *transport.Session, focus wire.Event) (bool, error) {
	if a.router == nil || a.receiver == nil {
		return false, nil
	}
	return a.router.AcceptInbound(peer.Peer.Name, func() error {
		a.inputMu.Lock()
		defer a.inputMu.Unlock()
		if a.inputOwner != peer {
			if err := a.receiver.Reset(); err != nil {
				return err
			}
		}
		if err := a.receiver.Apply(focus); err != nil {
			return err
		}
		a.inputOwner = peer
		a.inputEpoch = focus.Epoch
		return nil
	})
}

func (a *App) releasePeerInput(peer *transport.Session) {
	a.inputMu.Lock()
	defer a.inputMu.Unlock()
	if a.inputOwner == peer {
		a.inputOwner = nil
		a.inputEpoch = 0
		_ = a.receiver.Reset()
	}
}
