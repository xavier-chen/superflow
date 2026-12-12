//go:build desktop

package desktop

import (
	"context"
	"errors"
	"fmt"
	"time"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/dialog"
	"fyne.io/fyne/v2/widget"
	"github.com/quic-go/quic-go"
	"superflow.local/superflow/internal/app"
	"superflow.local/superflow/internal/windowshare"
)

func (g *gui) browseRemoteWindows(peer app.PeerStatus, kind windowshare.TargetKind) {
	if g.screenShare != nil {
		g.showError(windowshare.ErrBusy)
		return
	}
	ctx, cancel := context.WithCancel(g.ctx)
	active := &screenShareUI{cancel}
	g.screenShare = active
	waiting, dismissWaiting := remoteWindowProgress(g.window, peer.Name, kind, cancel)
	waiting.Show()
	go func() {
		setup, stop := context.WithTimeout(ctx, 5*time.Second)
		stream, err := g.service.OpenWindow(setup, peer.ID)
		stop()
		if err != nil {
			g.finishRemoteWindow(active, dismissWaiting, err, ctx)
			return
		}
		defer windowshare.Stop(stream)
		stopStream := context.AfterFunc(ctx, func() { windowshare.Stop(stream) })
		defer stopStream()
		browseKind := kind
		if !peer.WindowScopes {
			browseKind = windowshare.AllTargets
		}
		targets, err := windowshare.Browse(stream, browseKind)
		if err != nil {
			g.finishRemoteWindow(active, dismissWaiting, err, ctx)
			return
		}
		pick, stopPicking := context.WithTimeout(ctx, 65*time.Second)
		defer stopPicking()
		selected := make(chan windowshare.TargetRequest, 1)
		fyne.Do(func() {
			dismissWaiting()
			if g.screenShare != active || pick.Err() != nil {
				return
			}
			g.chooseRemoteWindow(pick, peer.Name, kind.Filter(targets), kind, selected)
		})
		var request windowshare.TargetRequest
		select {
		case request = <-selected:
		case <-pick.Done():
		}
		if request.ID == 0 {
			g.finishRemoteWindow(active, nil, nil, ctx)
			return
		}
		offer, err := windowshare.RequestTarget(stream, request, kind)
		if err != nil {
			g.finishRemoteWindow(active, nil, err, ctx)
			return
		}
		g.runScreenViewer(ctx, active, offer, peer.Name, stream)
	}()
}

// Hiding a Fyne dialog invokes its close callback. Arm cancellation only
// while the waiting dialog is still open and has no result to show.
func remoteWindowProgress(parent fyne.Window, name string, kind windowshare.TargetKind, cancel context.CancelFunc) (*dialog.CustomDialog, func()) {
	title, message := tr("Remote windows"), tr("Loading windows from %s…")
	if kind == windowshare.Displays {
		title, message = tr("Remote desktop"), tr("Loading displays from %s…")
	}
	waiting := dialog.NewCustom(title, tr("Cancel"), explain(fmt.Sprintf(message, name)), parent)
	waiting.Resize(fyne.NewSize(490, 175))
	closed := false
	waiting.SetOnClosed(func() {
		if !closed {
			closed = true
			cancel()
		}
	})
	return waiting, func() {
		if !closed {
			closed = true
			waiting.Hide()
		}
	}
}

func (g *gui) finishRemoteWindow(active *screenShareUI, dismissWaiting func(), err error, ctx context.Context) {
	show := err != nil && ctx.Err() == nil && !errors.Is(err, context.Canceled)
	active.cancel()
	fyne.Do(func() {
		if dismissWaiting != nil {
			dismissWaiting()
		}
		if g.screenShare == active {
			g.endScreenShare(active)
			if show && !g.quitting {
				g.showError(err)
			}
		}
	})
}

func noSharingTargets(kind windowshare.TargetKind) error {
	if kind == windowshare.Displays {
		return errors.New(tr("No displays are available to share."))
	}
	return errors.New(tr("No application windows are available to share."))
}

func (g *gui) chooseRemoteWindow(ctx context.Context, name string, targets []windowshare.Target, kind windowshare.TargetKind, result chan<- windowshare.TargetRequest) {
	if len(targets) == 0 {
		g.showError(noSharingTargets(kind))
		result <- windowshare.TargetRequest{}
		return
	}
	names := make([]string, len(targets))
	for i, target := range targets {
		if target.Whole {
			names[i] = fmt.Sprintf(tr("Entire display · %d"), target.ID)
		} else {
			names[i] = fmt.Sprintf("%s · #%d", shortened(target.Title, 74), target.ID)
		}
	}
	pick := newSelect(names, nil)
	control := widget.NewCheck(tr("Use keyboard and mouse"), nil)
	control.SetChecked(true)
	resize := widget.NewCheck(tr("Fit the remote window to this viewer"), nil)
	update := func() {
		if pick.SelectedIndex() >= 0 && kind == windowshare.ApplicationWindows && control.Checked {
			resize.Enable()
			resize.SetChecked(true)
		} else {
			resize.SetChecked(false)
			resize.Disable()
		}
	}
	pick.OnChanged = func(string) { update() }
	control.OnChanged = func(bool) { update() }
	update()
	title, label := tr("Windows on %s"), tr("Application window")
	if kind == windowshare.Displays {
		title, label = tr("Displays on %s"), tr("Display")
	}
	items := []*widget.FormItem{widget.NewFormItem(label, pick), widget.NewFormItem("", control)}
	if kind == windowshare.ApplicationWindows {
		items = append(items, widget.NewFormItem("", resize))
	}
	completed := false
	d := dialog.NewForm(fmt.Sprintf(title, name), tr("Open"), tr("Cancel"), items,
		func(ok bool) {
			if completed {
				return
			}
			completed = true
			if ok {
				if i := pick.SelectedIndex(); i >= 0 {
					result <- windowshare.TargetRequest{ID: targets[i].ID, Control: control.Checked, Resize: resize.Checked}
					return
				}
				g.showError(errors.New(tr("Choose a source to share.")))
			}
			result <- windowshare.TargetRequest{}
		}, g.window)
	d.Resize(fyne.NewSize(625, 310))
	context.AfterFunc(ctx, func() {
		fyne.Do(func() {
			if !completed {
				d.Hide()
			}
		})
	})
	d.Show()
}

func (g *gui) serveRemoteWindows(parent context.Context, stream *quic.Stream, kind windowshare.TargetKind) {
	ctx, cancel := context.WithCancel(parent)
	defer cancel()
	if !windowshare.CanShare() {
		_ = windowshare.SendSourceError(stream, windowshare.ErrUnavailable)
		return
	}
	active := g.beginIncomingScreenShare(ctx, cancel)
	if active == nil {
		_ = windowshare.SendSourceError(stream, windowshare.ErrBusy)
		return
	}
	stopPeer := context.AfterFunc(stream.Context(), cancel)
	defer stopPeer()
	stopStream := context.AfterFunc(ctx, func() { windowshare.Stop(stream) })
	defer stopStream()

	setup, stop := context.WithTimeout(ctx, 5*time.Second)
	targets, err := windowshare.Targets(setup)
	stop()
	if err != nil {
		_ = windowshare.SendSourceError(stream, err)
		return
	}
	targets = windowshare.OfferedTargets(targets, kind)
	if err := windowshare.SendTargets(stream, targets); err != nil || len(targets) == 0 {
		return
	}
	request, err := windowshare.ReadTargetRequest(stream)
	if err != nil {
		return
	}
	var target *windowshare.Target
	for i := range targets {
		if targets[i].ID == request.ID {
			target = &targets[i]
			break
		}
	}
	if target == nil || request.Resize && target.Whole {
		_ = windowshare.SendSourceError(stream, windowshare.ErrClosed)
		return
	}
	setup, stop = context.WithTimeout(ctx, 5*time.Second)
	source, err := windowshare.Open(setup, *target, request.Control)
	stop()
	if err != nil {
		_ = windowshare.SendSourceError(stream, err)
		return
	}
	title := shortened(target.Title, 96)
	if target.Whole {
		title = tr("Entire display")
	}
	offer := windowshare.Offer{Title: title, Desktop: target.Whole, Control: request.Control, Resize: request.Resize}
	_ = windowshare.Serve(ctx, stream, source, offer, func() {
		fyne.Do(func() {
			if g.screenShare == active {
				g.message.SetText(tr("Screen sharing is active."))
			}
		})
	})
}
