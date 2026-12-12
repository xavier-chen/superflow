// Package windowshare implements the single-peer screen sharing session.
package windowshare

import (
	"context"
	"image"
	"math"

	"superflow.local/superflow/internal/i18n"
	"superflow.local/superflow/internal/wire"
)

type Target struct {
	ID    uint32
	PID   int32
	Title string
	Whole bool
}

type Bounds struct {
	X, Y, Width, Height float64
	Scale               float64
}

func (b Bounds) Contains(x, y float64) bool {
	return x >= b.X && y >= b.Y && x < b.X+b.Width && y < b.Y+b.Height
}

func (b Bounds) valid() bool {
	return b.Width >= 1 && b.Height >= 1 && b.Width <= 32768 && b.Height <= 32768 && b.Scale > 0 && b.Scale <= 8 &&
		!math.IsNaN(b.X) && !math.IsNaN(b.Y) && !math.IsInf(b.X, 0) && !math.IsInf(b.Y, 0)
}

type Source interface {
	Bounds() (Bounds, error)
	Capture(context.Context, int, int) (capturedFrame, error)
	Resize(int, int) bool
	Activate()
	AllowsInput(Bounds, wire.Event) bool
	Inject(Bounds, wire.Event) error
	Release()
	Close()
}

type capturedFrame struct {
	rgba    *image.RGBA
	pixel   uintptr
	release func()
}

func (f capturedFrame) close() {
	if f.release != nil {
		f.release()
	}
}

var (
	ErrUnavailable = i18n.Error("Screen sharing sources are available on macOS 14 or later and Linux X11.")
	ErrClosed      = i18n.Error("The selected window or display is no longer available.")
	ErrHidden      = i18n.Error("Waiting for the shared window to become visible.")
	ErrPermission  = i18n.Error("Allow SuperFlow to record the screen in System Settings, then try again.")
	ErrCodec       = i18n.Error("The system H.264 codec is unavailable.")
	ErrRejected    = i18n.Error("The other device declined or is unavailable for screen sharing.")
	ErrBusy        = i18n.Error("Stop the current screen share before starting another.")
)
