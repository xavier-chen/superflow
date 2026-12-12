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
	"superflow.local/superflow/internal/transport"
	"superflow.local/superflow/internal/windowshare"
)

type screenShareUI struct {
	cancel context.CancelFunc
}

func (g *gui) startScreenShare(kind windowshare.TargetKind) {
	if g.screenShare != nil {
		g.showError(windowshare.ErrBusy)
		return
	}
	var peers, ids []string
	for _, peer := range g.service.Snapshot().Peers {
		if peer.Window {
			peers = append(peers, peer.Name)
			ids = append(ids, peer.ID)
		}
	}
	if len(peers) == 0 {
		g.showError(errors.New(tr("Connect a device with screen sharing support first.")))
		return
	}
	g.message.SetText(tr("Looking for windows and displays…"))
	go func() {
		ctx, cancel := context.WithTimeout(g.ctx, 10*time.Second)
		defer cancel()
		targets, err := windowshare.Targets(ctx)
		fyne.Do(func() {
			if g.ctx.Err() != nil {
				return
			}
			g.message.SetText(tr("Ready"))
			if err != nil {
				g.showError(err)
				return
			}
			g.chooseScreenShare(peers, ids, kind.Filter(targets), kind)
		})
	}()
}

func (g *gui) chooseScreenShare(peers, ids []string, targets []windowshare.Target, kind windowshare.TargetKind) {
	title, action := tr("Share an application window"), tr("Share window")
	if kind == windowshare.Displays {
		title, action = tr("Share a display"), tr("Share desktop")
	}
	if len(targets) == 0 {
		g.showError(noSharingTargets(kind))
		return
	}
	sources := make([]string, len(targets))
	for i, target := range targets {
		if target.Whole {
			sources[i] = fmt.Sprintf(tr("Entire display · %d"), target.ID)
		} else {
			sources[i] = fmt.Sprintf("%s · #%d", shortened(target.Title, 76), target.ID)
		}
	}
	target := newSelect(sources, nil)
	peer := newSelect(peers, nil)
	peer.SetSelectedIndex(0)
	control := widget.NewCheck(tr("Allow keyboard and mouse"), nil)
	resize := widget.NewCheck(tr("Allow the receiver to resize this window"), nil)
	resize.Disable()
	updateResize := func() {
		if target.SelectedIndex() >= 0 && kind == windowshare.ApplicationWindows && control.Checked {
			resize.Enable()
			return
		}
		resize.SetChecked(false)
		resize.Disable()
	}
	control.OnChanged = func(bool) { updateResize() }
	target.OnChanged = func(string) { updateResize() }
	items := []*widget.FormItem{
		widget.NewFormItem(tr("Send to"), peer),
		widget.NewFormItem(tr("Source"), target),
		widget.NewFormItem("", control),
	}
	if kind == windowshare.ApplicationWindows {
		items = append(items, widget.NewFormItem("", resize))
	}
	form := dialog.NewForm(title, action, tr("Cancel"), items, func(ok bool) {
		if !ok {
			return
		}
		if target.SelectedIndex() < 0 {
			g.showError(errors.New(tr("Choose a source to share.")))
			return
		}
		item := targets[target.SelectedIndex()]
		g.shareScreen(ids[peer.SelectedIndex()], item, control.Checked, resize.Checked)
	}, g.window)
	form.Resize(fyne.NewSize(630, 350))
	form.Show()
}

func shortened(value string, maxRunes int) string {
	r := []rune(value)
	if len(r) > maxRunes {
		return string(r[:maxRunes-1]) + "…"
	}
	return value
}

func (g *gui) shareScreen(id string, target windowshare.Target, control, resize bool) {
	if g.screenShare != nil {
		g.showError(windowshare.ErrBusy)
		return
	}
	ctx, cancel := context.WithCancel(g.ctx)
	active := &screenShareUI{cancel}
	g.screenShare = active
	g.lastTray = ""
	g.updateTray()

	title := shortened(target.Title, 110)
	if target.Whole {
		title = tr("Entire display")
	}
	text := fmt.Sprintf(tr("Sharing %s with one device."), title)
	if control {
		text += "\n" + tr("The receiver can use your keyboard and mouse while sharing is active.")
	}
	panel := dialog.NewCustom(tr("Screen sharing"), tr("Stop screen share"), explain(text), g.window)
	panel.SetOnClosed(cancel)
	panel.Resize(fyne.NewSize(500, 210))
	panel.Show()
	g.message.SetText(tr("Waiting for the receiver…"))
	go func() {
		defer cancel()
		setup, stop := context.WithTimeout(ctx, 8*time.Second)
		var err error
		var source windowshare.Source
		source, err = windowshare.Open(setup, target, control)
		if err == nil {
			var stream *quic.Stream
			stream, err = g.service.OpenWindow(setup, id)
			stop()
			if err != nil {
				source.Close()
			} else {
				offer := windowshare.Offer{Title: title, Desktop: target.Whole, Control: control, Resize: resize}
				err = windowshare.Serve(ctx, stream, source, offer, func() {
					fyne.Do(func() {
						if g.screenShare == active {
							g.message.SetText(tr("Screen sharing is active."))
						}
					})
				})
			}
		} else {
			stop()
		}
		showError := err != nil && ctx.Err() == nil && !errors.Is(err, context.Canceled)
		fyne.Do(func() {
			if g.screenShare != active {
				return
			}
			g.endScreenShare(active)
			panel.Hide()
			if showError {
				g.showError(err)
			}
		})
	}()
}

func (g *gui) endScreenShare(active *screenShareUI) {
	if g.screenShare == active {
		g.screenShare = nil
		g.message.SetText(tr("Screen sharing ended."))
		g.lastTray = ""
		g.updateTray()
	}
}

// Only authenticated sessions can open the screen-sharing stream. The
// pairing is the grant for both screen requests and incoming shares.
func (g *gui) offerScreen(parent context.Context, peer transport.Hello, stream *quic.Stream) {
	offer, kind, err := windowshare.ReadOpening(stream)
	if err != nil {
		return
	}
	if kind != "" {
		g.serveRemoteWindows(parent, stream, kind)
		return
	}
	ctx, cancel := context.WithCancel(parent)
	defer cancel()
	active := g.beginIncomingScreenShare(ctx, cancel)
	if active == nil {
		_ = windowshare.SendCommand(stream, windowshare.Command{Kind: "decline"})
		return
	}
	g.runScreenViewer(ctx, active, offer, peer.Name, stream)
}

func (g *gui) beginIncomingScreenShare(ctx context.Context, cancel context.CancelFunc) *screenShareUI {
	ready := make(chan *screenShareUI, 1)
	fyne.Do(func() {
		if g.screenShare != nil || g.quitting || ctx.Err() != nil {
			ready <- nil
			return
		}
		active := &screenShareUI{cancel}
		g.screenShare = active
		g.updateTray()
		context.AfterFunc(ctx, func() { fyne.Do(func() { g.endScreenShare(active) }) })
		ready <- active
	})
	select {
	case active := <-ready:
		return active
	case <-ctx.Done():
		return nil
	}
}

func (g *gui) runScreenViewer(ctx context.Context, active *screenShareUI, offer windowshare.Offer, peer string, stream *quic.Stream) {
	defer active.cancel()
	ready := make(chan *screenViewer, 1)
	fyne.Do(func() {
		if g.screenShare == active && ctx.Err() == nil {
			ready <- g.openScreenViewer(ctx, active.cancel, offer, peer)
		} else {
			ready <- nil
		}
	})
	select {
	case view := <-ready:
		if view != nil {
			err := view.run(ctx, stream)
			fyne.Do(func() {
				g.endScreenShare(active)
				view.finished(err)
			})
		}
	case <-ctx.Done():
		g.finishRemoteWindow(active, nil, nil, ctx)
	}
}
