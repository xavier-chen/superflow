//go:build desktop

package desktop

import (
	"context"
	"testing"

	"superflow.local/superflow/internal/windowshare"
)

func TestRemoteWindowDenialKeepsDesktopOpen(t *testing.T) {
	g := testGUI(t, true)
	ctx, cancel := context.WithCancel(g.ctx)
	defer cancel()
	active := &screenShareUI{cancel}
	g.screenShare = active
	waiting, dismiss := remoteWindowProgress(g.window, "Linux", windowshare.ApplicationWindows, cancel)
	waiting.Show()
	g.finishRemoteWindow(active, dismiss, windowshare.ErrRejected, ctx)
	if g.screenShare != nil || g.ctx.Err() != nil {
		t.Fatal("the unsuccessful window request did not return to the running desktop")
	}
}

func TestRemoteWindowProgressDismissal(t *testing.T) {
	g := testGUI(t, true)
	for _, manual := range []bool{false, true} {
		ctx, cancel := context.WithCancel(g.ctx)
		waiting, dismiss := remoteWindowProgress(g.window, "Linux", windowshare.ApplicationWindows, cancel)
		waiting.Show()
		if manual {
			waiting.Dismiss()
		} else {
			dismiss()
		}
		dismiss()
		canceled := ctx.Err() != nil
		cancel()
		if canceled != manual {
			t.Fatalf("canceled = %t when manual dismissal = %t", canceled, manual)
		}
		if g.window.Canvas().Overlays().Top() != nil {
			t.Fatal("the progress dialog remained open")
		}
	}
}
