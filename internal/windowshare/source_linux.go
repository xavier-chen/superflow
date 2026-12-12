//go:build linux

package windowshare

import (
	"context"
	"errors"
	"image"
	"os"
	"strings"
	"unicode/utf8"

	"github.com/jezek/xgb"
	"github.com/jezek/xgb/composite"
	"github.com/jezek/xgb/shm"
	"github.com/jezek/xgb/xproto"
	"golang.org/x/image/draw"
	"superflow.local/superflow/internal/input"
	"superflow.local/superflow/internal/wire"
)

func CanShare() bool { return os.Getenv("DISPLAY") != "" && os.Getenv("WAYLAND_DISPLAY") == "" }

func xAtom(c *xgb.Conn, name string) xproto.Atom {
	r, err := xproto.InternAtom(c, true, uint16(len(name)), name).Reply()
	if err == nil {
		return r.Atom
	}
	return 0
}

func xProperty(c *xgb.Conn, window xproto.Window, name string, limit uint32) []byte {
	a := xAtom(c, name)
	if a == 0 {
		return nil
	}
	r, err := xproto.GetProperty(c, false, window, a, xproto.GetPropertyTypeAny, 0, limit).Reply()
	if err != nil {
		return nil
	}
	return r.Value
}

func Targets(ctx context.Context) ([]Target, error) {
	if !CanShare() {
		return nil, ErrUnavailable
	}
	c, err := xgb.NewConn()
	if err != nil {
		return nil, err
	}
	defer c.Close()
	return xTargets(ctx, c)
}

func xTargets(ctx context.Context, c *xgb.Conn) ([]Target, error) {
	root := xproto.Setup(c).DefaultScreen(c).Root
	targets := []Target{{ID: uint32(root), Whole: true}}
	clients := xProperty(c, root, "_NET_CLIENT_LIST_STACKING", 1024)
	if len(clients) == 0 {
		clients = xProperty(c, root, "_NET_CLIENT_LIST", 1024)
	}
	typeProperty := xAtom(c, "_NET_WM_WINDOW_TYPE")
	shellTypes := map[xproto.Atom]bool{}
	for _, name := range []string{"DESKTOP", "DOCK", "TOOLTIP", "NOTIFICATION"} {
		if atom := xAtom(c, "_NET_WM_WINDOW_TYPE_"+name); atom != 0 {
			shellTypes[atom] = true
		}
	}
	for i := len(clients)/4 - 1; i >= 0 && len(targets) < maxTargets; i-- {
		if err := ctx.Err(); err != nil {
			return nil, err
		}
		win := xproto.Window(xgb.Get32(clients[i*4:]))
		if typeProperty != 0 {
			kind, err := xproto.GetProperty(c, false, win, typeProperty, xproto.AtomAtom, 0, 1).Reply()
			if err == nil && kind != nil && len(kind.Value) == 4 && shellTypes[xproto.Atom(xgb.Get32(kind.Value))] {
				continue
			}
		}
		title := xProperty(c, win, "_NET_WM_NAME", 128)
		if len(title) == 0 {
			title = xProperty(c, win, "WM_NAME", 128)
		}
		name := boundedTitle(strings.TrimSpace(strings.TrimRight(strings.ToValidUTF8(string(title), "�"), "\x00")))
		if name == "" || !utf8.ValidString(name) {
			continue
		}
		pid := xProperty(c, win, "_NET_WM_PID", 1)
		target := Target{ID: uint32(win), Title: name}
		if len(pid) == 4 {
			target.PID = int32(xgb.Get32(pid))
		}
		targets = append(targets, target)
	}
	return targets, nil
}

type xSource struct {
	conn           *xgb.Conn
	root, window   xproto.Window
	top            xproto.Window
	width          int
	height         int
	active         xproto.Atom
	driver         input.Driver
	pixmap         xproto.Pixmap
	pixWidth       int
	pixHeight      int
	redirected     bool
	keys           [256]bool
	buttons        [6]bool
	frame          *image.RGBA
	scaled         *image.RGBA
	useSharedImage bool
	sharedImage    *xSharedImage
}

func Open(ctx context.Context, target Target, control bool) (Source, error) {
	if !CanShare() {
		return nil, ErrUnavailable
	}
	c, err := xgb.NewConn()
	if err != nil {
		return nil, err
	}
	screen := xproto.Setup(c).DefaultScreen(c)
	s := &xSource{conn: c, root: screen.Root, width: int(screen.WidthInPixels), height: int(screen.HeightInPixels)}
	ok := false
	defer func() {
		if !ok {
			s.Close()
		}
	}()
	latest, err := xTargets(ctx, c)
	if err != nil {
		return nil, err
	}
	found := false
	for _, item := range latest {
		if item.ID == target.ID && item.PID == target.PID && item.Whole == target.Whole {
			found = true
			break
		}
	}
	if !found {
		return nil, ErrClosed
	}
	if !target.Whole {
		if err := composite.Init(c); err != nil {
			return nil, err
		}
		version, err := composite.QueryVersion(c, 0, 4).Reply()
		if err != nil || version.MajorVersion == 0 && version.MinorVersion < 2 {
			return nil, errors.New("X11 Composite 0.2 or later is required")
		}
		s.window = xproto.Window(target.ID)
		s.active = xAtom(c, "_NET_ACTIVE_WINDOW")
		s.top = s.topLevel(s.window)
	}
	if control {
		s.driver, err = input.New(input.Options{})
		if err != nil {
			return nil, err
		}
	}
	s.useSharedImage = shm.Init(c) == nil
	ok = true
	return s, nil
}

func (s *xSource) Bounds() (Bounds, error) {
	if s.window == 0 {
		r, err := xproto.GetGeometry(s.conn, xproto.Drawable(s.root)).Reply()
		if err != nil {
			return Bounds{}, ErrClosed
		}
		return Bounds{Width: float64(r.Width), Height: float64(r.Height), Scale: 1}, nil
	}
	attributes := xproto.GetWindowAttributes(s.conn, s.window)
	geometry := xproto.GetGeometry(s.conn, xproto.Drawable(s.window))
	position := xproto.TranslateCoordinates(s.conn, s.window, s.root, 0, 0)
	a, err := attributes.Reply()
	g, geoErr := geometry.Reply()
	p, locErr := position.Reply()
	if err != nil || geoErr != nil || locErr != nil {
		return Bounds{}, ErrClosed
	}
	if a.MapState != xproto.MapStateViewable || !p.SameScreen {
		s.freePixmap()
		return Bounds{}, ErrHidden
	}
	return Bounds{float64(p.DstX), float64(p.DstY), float64(g.Width), float64(g.Height), 1}, nil
}

func (s *xSource) freePixmap() {
	if s.pixmap != 0 {
		xproto.FreePixmap(s.conn, s.pixmap)
		s.pixmap = 0
	}
}

func (s *xSource) drawable(width, height int) (xproto.Drawable, error) {
	if s.window == 0 {
		return xproto.Drawable(s.root), nil
	}
	if s.pixmap != 0 && (width != s.pixWidth || height != s.pixHeight) {
		s.freePixmap()
	}
	if s.pixmap == 0 {
		pixmap, err := xproto.NewPixmapId(s.conn)
		if err != nil {
			return 0, err
		}
		err = composite.NameWindowPixmapChecked(s.conn, s.window, pixmap).Check()
		if err != nil && !s.redirected {
			if redirect := composite.RedirectWindowChecked(s.conn, s.window, composite.RedirectAutomatic).Check(); redirect != nil {
				return 0, redirect
			}
			s.redirected = true
			err = composite.NameWindowPixmapChecked(s.conn, s.window, pixmap).Check()
		}
		if err != nil {
			return 0, err
		}
		s.pixmap, s.pixWidth, s.pixHeight = pixmap, width, height
	}
	return xproto.Drawable(s.pixmap), nil
}

func (s *xSource) Capture(ctx context.Context, width, height int) (capturedFrame, error) {
	if err := ctx.Err(); err != nil {
		return capturedFrame{}, err
	}
	b, err := s.Bounds()
	if err != nil {
		return capturedFrame{}, err
	}
	w, h := int(b.Width), int(b.Height)
	if w*h > 16*1024*1024 {
		return capturedFrame{}, errors.New("X11 capture exceeds the source size limit")
	}
	d, err := s.drawable(w, h)
	if err != nil {
		return capturedFrame{}, err
	}
	pixels, err := s.readPixels(d, w, h)
	if err != nil {
		return capturedFrame{}, err
	}
	if s.frame == nil || s.frame.Bounds().Dx() != w || s.frame.Bounds().Dy() != h {
		s.frame = image.NewRGBA(image.Rect(0, 0, w, h))
	}
	for i := 0; i < len(s.frame.Pix); i += 4 {
		s.frame.Pix[i], s.frame.Pix[i+1], s.frame.Pix[i+2], s.frame.Pix[i+3] = pixels[i+2], pixels[i+1], pixels[i], 255
	}
	if w == width && h == height {
		return capturedFrame{rgba: s.frame}, nil
	}
	if s.scaled == nil || s.scaled.Bounds().Dx() != width || s.scaled.Bounds().Dy() != height {
		s.scaled = image.NewRGBA(image.Rect(0, 0, width, height))
	}
	draw.ApproxBiLinear.Scale(s.scaled, s.scaled.Bounds(), s.frame, s.frame.Bounds(), draw.Src, nil)
	return capturedFrame{rgba: s.scaled}, nil
}

func (s *xSource) topLevel(win xproto.Window) xproto.Window {
	for range 24 {
		r, err := xproto.QueryTree(s.conn, win).Reply()
		if err != nil || win == s.root || r.Parent == 0 {
			return 0
		}
		if r.Parent == s.root {
			return win
		}
		win = r.Parent
	}
	return 0
}

func (s *xSource) Activate() {
	if s.window == 0 || s.active == 0 {
		return
	}
	e := xproto.ClientMessageEvent{Format: 32, Window: s.window, Type: s.active,
		Data: xproto.ClientMessageDataUnionData32New([]uint32{2, 0, 0, 0, 0})}
	xproto.SendEvent(s.conn, false, s.root, xproto.EventMaskSubstructureRedirect|xproto.EventMaskSubstructureNotify, string(e.Bytes()))
}

func (s *xSource) Resize(w, h int) bool {
	if s.window == 0 {
		return false
	}
	return xproto.ConfigureWindowChecked(s.conn, s.window, xproto.ConfigWindowWidth|xproto.ConfigWindowHeight, []uint32{uint32(min(w, s.width)), uint32(min(h, s.height))}).Check() == nil
}

func (s *xSource) AllowsInput(b Bounds, e wire.Event) bool {
	if s.driver == nil {
		return false
	}
	if s.window == 0 {
		return true
	}
	active, err := xproto.GetProperty(s.conn, false, s.root, s.active, xproto.AtomWindow, 0, 1).Reply()
	if err != nil || len(active.Value) != 4 || xproto.Window(xgb.Get32(active.Value)) != s.window {
		return false
	}
	if e.Type == "key" {
		return true
	}
	x, y := s.point(b, e)
	if x < 0 || y < 0 || x >= s.width || y >= s.height {
		return false
	}
	position, err := xproto.TranslateCoordinates(s.conn, s.root, s.root, int16(x), int16(y)).Reply()
	return err == nil && position.Child != 0 && position.Child == s.top
}

func (s *xSource) point(b Bounds, e wire.Event) (int, int) {
	return int(b.X + e.X*(b.Width-1)), int(b.Y + e.Y*(b.Height-1))
}

func (s *xSource) Inject(b Bounds, e wire.Event) error {
	if e.Type == "move" || e.Type == "button" || e.Type == "scroll" {
		x, y := s.point(b, e)
		move := wire.Event{Type: "move", X: float64(x) / float64(s.width-1), Y: float64(y) / float64(s.height-1)}
		if err := s.driver.Inject(move); err != nil || e.Type == "move" {
			return err
		}
	}
	if err := s.driver.Inject(e); err != nil {
		return err
	}
	if e.Type == "key" {
		s.keys[e.Key] = e.Down
	} else if e.Type == "button" {
		s.buttons[e.Button] = e.Down
	}
	return nil
}

func (s *xSource) Release() {
	for key, down := range s.keys {
		if down {
			_ = s.driver.Inject(wire.Event{Type: "key", Key: uint16(key)})
			s.keys[key] = false
		}
	}
	for button, down := range s.buttons {
		if down {
			_ = s.driver.Inject(wire.Event{Type: "button", Button: uint8(button)})
			s.buttons[button] = false
		}
	}
}

func (s *xSource) Close() {
	s.Release()
	if s.driver != nil {
		_ = s.driver.Close()
	}
	s.freePixmap()
	if s.sharedImage != nil {
		s.sharedImage.close(s.conn)
	}
	if s.redirected {
		composite.UnredirectWindow(s.conn, s.window, composite.RedirectAutomatic)
	}
	s.conn.Close()
}
