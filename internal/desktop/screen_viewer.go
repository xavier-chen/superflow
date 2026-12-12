//go:build desktop

package desktop

import (
	"context"
	"errors"
	"fmt"
	"image"
	"image/color"
	"io"
	"math"
	"sync/atomic"
	"time"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/canvas"
	"fyne.io/fyne/v2/container"
	fynedesktop "fyne.io/fyne/v2/driver/desktop"
	"fyne.io/fyne/v2/layout"
	"fyne.io/fyne/v2/theme"
	"fyne.io/fyne/v2/widget"
	"github.com/quic-go/quic-go"
	"superflow.local/superflow/internal/windowshare"
	"superflow.local/superflow/internal/wire"
)

type screenViewer struct {
	window   fyne.Window
	scroll   *container.Scroll
	surface  *videoSurface
	status   *widget.Label
	stats    *widget.Label
	commands chan windowshare.Command
	cancel   context.CancelFunc
	native   bool
	closed   bool
	allowed  bool
	state    string
	pending  atomic.Pointer[decodedScreen]
	painting atomic.Bool
}

type decodedScreen struct {
	layout windowshare.Layout
	image  *image.RGBA
}

func (g *gui) openScreenViewer(ctx context.Context, cancel context.CancelFunc, offer windowshare.Offer, peer string) *screenViewer {
	window := g.app.NewWindow(offer.Title + " · " + peer)
	v := &screenViewer{window: window, commands: make(chan windowshare.Command, 96), cancel: cancel,
		status: widget.NewLabel(tr("Connecting…")), stats: widget.NewLabel("H.264"), allowed: offer.Control}
	v.status.Truncation = fyne.TextTruncateEllipsis
	v.stats.Importance = widget.LowImportance
	v.surface = newVideoSurface(window.Canvas(), v.send)
	v.scroll = container.NewScroll(v.surface)
	mode := newSelect([]string{tr("Match window"), tr("100% pixels")}, nil)
	mode.SetSelectedIndex(0)
	mode.OnChanged = func(string) {
		v.native = mode.SelectedIndex() == 1
		v.surface.native = v.native
		v.surface.Refresh()
		v.scroll.Refresh()
	}
	full := widget.NewButtonWithIcon(tr("Full screen"), theme.ViewFullScreenIcon(), func() { window.SetFullScreen(!window.FullScreen()) })
	stop := widget.NewButton(tr("Stop screen share"), func() { window.Close() })
	bar := container.NewHBox(mode, full, v.stats, layout.NewSpacer(), stop)
	if offer.Control {
		control := widget.NewCheck(tr("Control"), func(allowed bool) {
			v.allowed = allowed
			if !allowed {
				v.send(windowshare.Command{Kind: "release"})
			}
			v.inputState()
		})
		control.SetChecked(true)
		bar = container.NewHBox(mode, full, control, v.stats, layout.NewSpacer(), stop)
	}
	window.SetContent(container.NewBorder(bar, v.status, nil, nil, v.scroll))
	window.Resize(fyne.NewSize(980, 680))
	window.SetOnClosed(func() { v.closed = true; cancel() })
	window.Show()
	go v.watchViewport(ctx)
	return v
}

func (v *screenViewer) inputState() {
	v.surface.enabled = v.allowed && v.state == "active"
	if v.state == "hidden" {
		v.surface.frame = windowshare.Layout{}
		v.surface.picture.Image = nil
		v.surface.Refresh()
	}
	switch v.state {
	case "active":
		label := tr("View only")
		if v.allowed {
			label = tr("Click the image to send keyboard input.")
		}
		v.status.SetText(label)
	case "hidden":
		v.status.SetText(windowshare.ErrHidden.Error())
	case "focus":
		v.status.SetText(tr("Control paused. Focus the shared window on the source device."))
	}
}

func (v *screenViewer) send(c windowshare.Command) {
	select {
	case v.commands <- c:
	default:
		v.cancel()
	}
}

func (v *screenViewer) watchViewport(ctx context.Context) {
	tick := time.NewTicker(60 * time.Millisecond)
	defer tick.Stop()
	var pending, last windowshare.Viewport
	changed := time.Now()
	for {
		select {
		case <-ctx.Done():
			return
		case <-tick.C:
			fyne.Do(func() {
				if ctx.Err() != nil || v.closed {
					return
				}
				area := v.scroll.Size()
				if area.Width < 64 || area.Height < 64 {
					return
				}
				w, h := v.window.Canvas().PixelCoordinateForPosition(fyne.NewPos(area.Width, area.Height))
				request := windowshare.Viewport{Width: min(int(area.Width), 8192), Height: min(int(area.Height), 8192), PixelWidth: min(w, 16384), PixelHeight: min(h, 16384), Native: v.native}
				if request != pending {
					pending, changed = request, time.Now()
				}
				if request != last && (last == (windowshare.Viewport{}) || time.Since(changed) >= 120*time.Millisecond) {
					last = request
					v.send(windowshare.Command{Kind: "view", Viewport: request})
				}
			})
		}
	}
}

func (v *screenViewer) run(ctx context.Context, stream *quic.Stream) error {
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	defer windowshare.Stop(stream)
	go func() {
		defer cancel()
		tick := time.NewTicker(time.Second)
		defer tick.Stop()
		// The source won't send any media until we accept with a viewport.
		started := false
		for {
			select {
			case <-ctx.Done():
				return
			case c := <-v.commands:
				if !started && c.Kind != "view" {
					continue
				}
				if windowshare.SendCommand(stream, c) != nil {
					return
				}
				started = true
			case <-tick.C:
				if started && windowshare.SendCommand(stream, windowshare.Command{Kind: "ping"}) != nil {
					return
				}
			}
		}
	}()
	return windowshare.Receive(ctx, stream, windowshare.Callbacks{
		Layout: func(next windowshare.Layout) {
			fyne.Do(func() {
				if v.closed {
					return
				}
				v.surface.expected = next.Epoch
				v.stats.SetText(fmt.Sprintf("H.264 · %d × %d", next.Width, next.Height))
			})
		},
		Status: func(state string) {
			fyne.Do(func() {
				if !v.closed {
					v.state = state
					v.inputState()
				}
			})
		},
		Frame: func(l windowshare.Layout, image *image.RGBA) {
			v.pending.Store(&decodedScreen{l, image})
			if !v.painting.CompareAndSwap(false, true) {
				return
			}
			fyne.Do(func() {
				v.painting.Store(false)
				frame := v.pending.Swap(nil)
				if v.closed || frame == nil || frame.layout.Epoch != v.surface.expected || v.state == "hidden" {
					return
				}
				v.surface.frame = frame.layout
				v.surface.picture.Image = frame.image
				v.surface.Refresh()
				if v.native {
					v.scroll.Refresh()
				}
			})
		},
	})
}

func (v *screenViewer) finished(err error) {
	if v.closed {
		return
	}
	v.surface.enabled = false
	v.surface.frame = windowshare.Layout{}
	v.surface.picture.Image = nil
	v.surface.Refresh()
	v.status.SetText(tr("Screen sharing ended."))
	var reset *quic.StreamError
	if err != nil && !errors.Is(err, context.Canceled) && !errors.Is(err, io.EOF) &&
		(!errors.As(err, &reset) || reset.ErrorCode != 0) {
		v.status.SetText(err.Error())
	}
}

type videoSurface struct {
	widget.BaseWidget
	picture    *canvas.Image
	background *canvas.Rectangle
	canvas     fyne.Canvas
	send       func(windowshare.Command)
	frame      windowshare.Layout
	expected   uint64
	native     bool
	enabled    bool
	lastMove   time.Time
}

func newVideoSurface(c fyne.Canvas, send func(windowshare.Command)) *videoSurface {
	// A non-nil transparent placeholder gives Fyne an image to render before
	// the first frame, without imposing that frame's dimensions on the window.
	picture := canvas.NewImageFromImage(image.NewRGBA(image.Rect(0, 0, 1, 1)))
	picture.FillMode = canvas.ImageFillStretch
	picture.ScaleMode = canvas.ImageScaleFastest
	v := &videoSurface{picture: picture, background: canvas.NewRectangle(color.NRGBA{R: 19, G: 23, B: 29, A: 255}), canvas: c, send: send}
	v.ExtendBaseWidget(v)
	return v
}

type videoRenderer struct{ view *videoSurface }

func (v *videoSurface) CreateRenderer() fyne.WidgetRenderer { return &videoRenderer{v} }
func (r *videoRenderer) Destroy()                           {}
func (r *videoRenderer) Objects() []fyne.CanvasObject {
	return []fyne.CanvasObject{r.view.background, r.view.picture}
}
func (r *videoRenderer) MinSize() fyne.Size {
	v := r.view
	if !v.native || v.frame.Epoch == 0 {
		return fyne.NewSize(64, 64)
	}
	pixels, _ := v.canvas.PixelCoordinateForPosition(fyne.NewPos(100, 100))
	scale := max(float32(pixels)/100, 0.1)
	return fyne.NewSize(float32(v.frame.Width)/scale, float32(v.frame.Height)/scale)
}
func (r *videoRenderer) Layout(area fyne.Size) {
	v := r.view
	v.background.Resize(area)
	if v.frame.Width == 0 || v.frame.Height == 0 || v.picture.Image == nil {
		// Leave the image registered with the canvas before the first decoded frame.
		v.picture.Move(fyne.Position{})
		v.picture.Resize(fyne.NewSquareSize(1))
		return
	}
	w, h := float32(v.frame.Width), float32(v.frame.Height)
	scale := min(area.Width/w, area.Height/h)
	if v.native {
		px, _ := v.canvas.PixelCoordinateForPosition(fyne.NewPos(100, 100))
		scale = min(scale, 100/float32(max(px, 1)))
	}
	w, h = w*scale, h*scale
	v.picture.Move(fyne.NewPos((area.Width-w)/2, (area.Height-h)/2))
	v.picture.Resize(fyne.NewSize(w, h))
}
func (r *videoRenderer) Refresh() {
	r.Layout(r.view.Size())
	// Refresh on the owning canvas even if the image has never been painted.
	r.view.canvas.Refresh(r.view.picture)
	canvas.Refresh(r.view)
}

func (v *videoSurface) pointer(p fyne.Position, e wire.Event, release bool) {
	if !v.enabled || v.frame.Epoch != v.expected || v.frame.Epoch == 0 {
		return
	}
	origin, size := v.picture.Position(), v.picture.Size()
	if size.Width <= 0 || size.Height <= 0 {
		return
	}
	x, y := (p.X-origin.X)/size.Width, (p.Y-origin.Y)/size.Height
	if x < 0 || y < 0 || x >= 1 || y >= 1 {
		if release {
			v.send(windowshare.Command{Kind: "release"})
		}
		return
	}
	e.X, e.Y = float64(x), float64(y)
	v.send(windowshare.Command{Kind: "input", Epoch: v.frame.Epoch, Input: e})
}
func screenButton(button fynedesktop.MouseButton) uint8 {
	switch button {
	case fynedesktop.MouseButtonPrimary:
		return 1
	case fynedesktop.MouseButtonSecondary:
		return 2
	case fynedesktop.MouseButtonTertiary:
		return 3
	}
	return 0
}
func (v *videoSurface) MouseDown(e *fynedesktop.MouseEvent) {
	if button := screenButton(e.Button); button != 0 {
		v.canvas.Focus(v)
		v.pointer(e.Position, wire.Event{Type: "button", Button: button, Down: true}, false)
	}
}
func (v *videoSurface) MouseUp(e *fynedesktop.MouseEvent) {
	if button := screenButton(e.Button); button != 0 {
		v.pointer(e.Position, wire.Event{Type: "button", Button: button}, true)
	}
}
func (v *videoSurface) MouseIn(e *fynedesktop.MouseEvent) { v.MouseMoved(e) }
func (v *videoSurface) MouseMoved(e *fynedesktop.MouseEvent) {
	if time.Since(v.lastMove) >= time.Second/60 {
		v.lastMove = time.Now()
		v.pointer(e.Position, wire.Event{Type: "move"}, false)
	}
}
func (v *videoSurface) MouseOut() { v.send(windowshare.Command{Kind: "release"}) }
func (v *videoSurface) Dragged(e *fyne.DragEvent) {
	v.pointer(e.Position, wire.Event{Type: "move"}, true)
}
func (v *videoSurface) DragEnd() { v.send(windowshare.Command{Kind: "release"}) }
func (v *videoSurface) Scrolled(e *fyne.ScrollEvent) {
	v.pointer(e.Position, wire.Event{Type: "scroll", DX: math.Max(-120, math.Min(120, float64(e.Scrolled.DX))), DY: math.Max(-120, math.Min(120, float64(e.Scrolled.DY)))}, false)
}
func (*videoSurface) FocusGained()               {}
func (v *videoSurface) FocusLost()               { v.send(windowshare.Command{Kind: "release"}) }
func (*videoSurface) TypedRune(rune)             {}
func (*videoSurface) TypedKey(*fyne.KeyEvent)    {}
func (v *videoSurface) KeyDown(e *fyne.KeyEvent) { v.key(e.Name, true) }
func (v *videoSurface) KeyUp(e *fyne.KeyEvent)   { v.key(e.Name, false) }
func (v *videoSurface) key(key fyne.KeyName, down bool) {
	if !v.enabled || v.frame.Epoch != v.expected || v.frame.Epoch == 0 {
		return
	}
	if code := screenKey(key); code != 0 {
		v.send(windowshare.Command{Kind: "input", Epoch: v.frame.Epoch, Input: wire.Event{Type: "key", Key: code, Down: down}})
	}
}

func screenKey(key fyne.KeyName) uint16 {
	if len(key) == 1 {
		switch key[0] {
		case 'A', 'B', 'C', 'D', 'E', 'F', 'G', 'H', 'I', 'J', 'K', 'L', 'M', 'N', 'O', 'P', 'Q', 'R', 'S', 'T', 'U', 'V', 'W', 'X', 'Y', 'Z':
			return uint16(key[0]-'A') + 4
		case '1', '2', '3', '4', '5', '6', '7', '8', '9':
			return uint16(key[0]-'1') + 30
		case '0':
			return 39
		}
	}
	return screenKeys[key]
}

var screenKeys = map[fyne.KeyName]uint16{
	fyne.KeyReturn: 40, fyne.KeyEnter: 40, fyne.KeyEscape: 41, fyne.KeyBackspace: 42, fyne.KeyTab: 43, fyne.KeySpace: 44, fyne.KeyMinus: 45, fyne.KeyEqual: 46,
	fyne.KeyLeftBracket: 47, fyne.KeyRightBracket: 48, fyne.KeyBackslash: 49, fyne.KeySemicolon: 51, fyne.KeyApostrophe: 52, fyne.KeyBackTick: 53,
	fyne.KeyComma: 54, fyne.KeyPeriod: 55, fyne.KeySlash: 56, fyne.KeyF1: 58, fyne.KeyF2: 59, fyne.KeyF3: 60, fyne.KeyF4: 61, fyne.KeyF5: 62, fyne.KeyF6: 63,
	fyne.KeyF7: 64, fyne.KeyF8: 65, fyne.KeyF9: 66, fyne.KeyF10: 67, fyne.KeyF11: 68, fyne.KeyF12: 69, fyne.KeyInsert: 73, fyne.KeyHome: 74,
	fyne.KeyPageUp: 75, fyne.KeyDelete: 76, fyne.KeyEnd: 77, fyne.KeyPageDown: 78, fyne.KeyRight: 79, fyne.KeyLeft: 80, fyne.KeyDown: 81, fyne.KeyUp: 82,
	fynedesktop.KeyControlLeft: 224, fynedesktop.KeyShiftLeft: 225, fynedesktop.KeyAltLeft: 226, fynedesktop.KeySuperLeft: 227,
	fynedesktop.KeyControlRight: 228, fynedesktop.KeyShiftRight: 229, fynedesktop.KeyAltRight: 230, fynedesktop.KeySuperRight: 231,
}
