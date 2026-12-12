//go:build linux && integration

package windowshare

import (
	"context"
	"image"
	"testing"

	"github.com/jezek/xgb"
	"github.com/jezek/xgb/xproto"
)

func TestX11SharesTheSelectedWindowEvenWhenCovered(t *testing.T) {
	if !CanShare() {
		t.Skip("requires an isolated X11 display")
	}
	conn, err := xgb.NewConn()
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	screen := xproto.Setup(conn).DefaultScreen(conn)
	win, err := xproto.NewWindowId(conn)
	if err != nil {
		t.Fatal(err)
	}
	create := func(window xproto.Window, color uint32) {
		t.Helper()
		if err := xproto.CreateWindowChecked(conn, screen.RootDepth, window, screen.Root, 30, 40, 320, 200, 0,
			xproto.WindowClassInputOutput, screen.RootVisual, xproto.CwBackPixel, []uint32{color}).Check(); err != nil {
			t.Fatal(err)
		}
		if err := xproto.MapWindowChecked(conn, window).Check(); err != nil {
			t.Fatal(err)
		}
	}
	const title = "SuperFlow integration window"
	create(win, 0x24ac30)
	if err := xproto.ChangePropertyChecked(conn, xproto.PropModeReplace, win, xproto.AtomWmName,
		xproto.AtomString, 8, uint32(len(title)), []byte(title)).Check(); err != nil {
		t.Fatal(err)
	}
	clients, err := xproto.InternAtom(conn, false, 25, "_NET_CLIENT_LIST_STACKING").Reply()
	if err != nil {
		t.Fatal(err)
	}
	var list [4]byte
	xgb.Put32(list[:], uint32(win))
	if err := xproto.ChangePropertyChecked(conn, xproto.PropModeReplace, screen.Root, clients.Atom,
		xproto.AtomWindow, 32, 1, list[:]).Check(); err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	found, err := Targets(ctx)
	if err != nil || len(found) != 2 || found[1].Title != title {
		t.Fatalf("window listing = %+v, error %v", found, err)
	}
	windows := OfferedTargets(found, ApplicationWindows)
	if len(windows) != 1 || windows[0].ID != uint32(win) {
		t.Fatalf("expected only the application window, got %+v", windows)
	}
	source, err := Open(ctx, windows[0], false)
	if err != nil {
		t.Fatal(err)
	}
	defer source.Close()
	shot, err := source.Capture(ctx, 160, 100)
	if err != nil || shot.rgba.Bounds() != image.Rect(0, 0, 160, 100) {
		t.Fatalf("failed to capture the requested size: %v", err)
	}
	cover, err := xproto.NewWindowId(conn)
	if err != nil {
		t.Fatal(err)
	}
	create(cover, 0xce1020)
	shot, err = source.Capture(ctx, 160, 100)
	if err != nil {
		t.Fatal(err)
	}
	pixel := shot.rgba.RGBAAt(80, 50)
	if pixel.G < 150 || pixel.R > 60 {
		t.Fatalf("captured covering window or missing selected window: %v", pixel)
	}
}
