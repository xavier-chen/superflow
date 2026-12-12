package windowshare

import (
	"context"
	"image"
	"image/color"
	"sync/atomic"
	"testing"
	"time"

	"github.com/quic-go/quic-go"
	"superflow.local/superflow/internal/config"
	"superflow.local/superflow/internal/transport"
	"superflow.local/superflow/internal/wire"
)

type testScreen struct {
	bounds     Bounds
	resizes    chan [2]int
	injections chan wire.Event
	captures   atomic.Int32
	focused    atomic.Bool
}

func (s *testScreen) Bounds() (Bounds, error) { return s.bounds, nil }
func (s *testScreen) Capture(_ context.Context, w, h int) (capturedFrame, error) {
	s.captures.Add(1)
	img := image.NewRGBA(image.Rect(0, 0, w, h))
	for y := 0; y < h; y++ {
		for x := 0; x < w; x++ {
			c := color.RGBA{R: 228, G: 44, B: 22, A: 255}
			if x >= w/2 {
				c = color.RGBA{R: 28, G: 173, B: 225, A: 255}
			}
			img.SetRGBA(x, y, c)
		}
	}
	return capturedFrame{rgba: img}, nil
}
func (s *testScreen) Resize(w, h int) bool {
	s.bounds.Width, s.bounds.Height = float64(w), float64(h)
	s.resizes <- [2]int{w, h}
	return true
}
func (*testScreen) Activate()                             {}
func (s *testScreen) AllowsInput(Bounds, wire.Event) bool { return s.focused.Load() }
func (s *testScreen) Inject(_ Bounds, e wire.Event) error { s.injections <- e; return nil }
func (*testScreen) Release()                              {}
func (*testScreen) Close()                                {}

func TestH264ScreenShareAcrossPairedQUIC(t *testing.T) {
	if !CodecAvailable() {
		t.Skip("native H.264 codec unavailable")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 24*time.Second)
	defer cancel()
	hub, err := config.New("hub", "source")
	if err != nil {
		t.Fatal(err)
	}
	node, err := config.New("node", "viewer")
	if err != nil {
		t.Fatal(err)
	}
	tls, err := transport.ServerTLS(hub)
	if err != nil {
		t.Fatal(err)
	}
	listener, err := quic.ListenAddr("127.0.0.1:0", tls, transport.Settings())
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	code, err := hub.Code()
	if err != nil {
		t.Fatal(err)
	}
	if err := node.Pair(code, listener.Addr().String()); err != nil {
		t.Fatal(err)
	}
	server := make(chan *transport.Session, 1)
	failure := make(chan error, 3)
	go func() {
		conn, err := listener.Accept(ctx)
		if err != nil {
			failure <- err
			return
		}
		s, err := transport.Accept(ctx, conn, hub, true)
		if err != nil {
			failure <- err
			return
		}
		server <- s
	}()
	client, err := transport.Dial(ctx, node, true)
	if err != nil {
		t.Fatal(err)
	}
	defer client.Close()
	var sourceSession *transport.Session
	select {
	case sourceSession = <-server:
	case err := <-failure:
		t.Fatal(err)
	case <-ctx.Done():
		t.Fatal(ctx.Err())
	}
	defer sourceSession.Close()
	go func() { _ = sourceSession.Run(ctx, transport.Handlers{}) }()

	type frame struct {
		layout Layout
		image  *image.RGBA
	}
	type request struct {
		stream *quic.Stream
		offer  Offer
	}
	offered := make(chan request, 1)
	frames := make(chan frame, 1)
	go func() {
		_ = client.Run(ctx, transport.Handlers{
			Window: func(ctx context.Context, peer transport.Hello, stream *quic.Stream) {
				o, err := ReadOffer(stream)
				if err != nil {
					failure <- err
					return
				}
				offered <- request{stream, o}
				failure <- Receive(ctx, stream, Callbacks{Frame: func(l Layout, img *image.RGBA) {
					select {
					case frames <- frame{l, img}:
					default:
					}
				}})
			},
		})
	}()
	stream, err := sourceSession.OpenWindow(ctx)
	if err != nil {
		t.Fatal(err)
	}
	source := &testScreen{bounds: Bounds{Width: 640, Height: 480, Scale: 2}, resizes: make(chan [2]int, 4), injections: make(chan wire.Event, 4)}
	source.focused.Store(true)
	go func() {
		failure <- Serve(ctx, stream, source, Offer{Title: "Test window", Control: true, Resize: true}, nil)
	}()
	var viewer request
	select {
	case viewer = <-offered:
	case err := <-failure:
		t.Fatal(err)
	case <-ctx.Done():
		t.Fatal(ctx.Err())
	}
	if viewer.offer.Title != "Test window" || source.captures.Load() != 0 {
		t.Fatal("captured before acceptance")
	}
	send := func(c Command) {
		t.Helper()
		if err := SendCommand(viewer.stream, c); err != nil {
			t.Fatal(err)
		}
	}
	nextFrame := func(width, height int) frame {
		t.Helper()
		for {
			select {
			case f := <-frames:
				if f.layout.Width == width && f.layout.Height == height {
					return f
				}
			case err := <-failure:
				t.Fatal(err)
			case <-ctx.Done():
				t.Fatal(ctx.Err())
			}
		}
	}
	send(Command{Kind: "view", Viewport: Viewport{Width: 320, Height: 180, PixelWidth: 640, PixelHeight: 360}})
	first := nextFrame(640, 360)
	if got := first.image.RGBAAt(100, 100); got.R < 150 || got.B > 100 {
		t.Fatalf("first region color %v", got)
	}
	if got := first.image.RGBAAt(500, 100); got.B < 150 || got.R > 100 {
		t.Fatalf("second region color %v", got)
	}
	send(Command{Kind: "view", Viewport: Viewport{Width: 200, Height: 150, PixelWidth: 200, PixelHeight: 150}})
	second := nextFrame(200, 150)
	if second.layout.Epoch <= first.layout.Epoch {
		t.Fatal("resize did not advance the epoch")
	}
	send(Command{Kind: "input", Epoch: first.layout.Epoch, Input: wire.Event{Type: "button", Button: 1, Down: true, X: .2, Y: .2}})
	send(Command{Kind: "input", Epoch: second.layout.Epoch, Input: wire.Event{Type: "button", Button: 1, Down: true, X: .8, Y: .4}})
	select {
	case event := <-source.injections:
		if event.X != .8 || event.Y != .4 {
			t.Fatalf("stale input applied: %+v", event)
		}
	case err := <-failure:
		t.Fatal(err)
	case <-ctx.Done():
		t.Fatal(ctx.Err())
	}
	source.focused.Store(false)
	send(Command{Kind: "input", Epoch: second.layout.Epoch, Input: wire.Event{Type: "key", Key: 4, Down: true}})
	select {
	case event := <-source.injections:
		t.Fatalf("input applied after focus loss: %+v", event)
	case <-time.After(140 * time.Millisecond):
	}
	client.SendClipboard("Clipboard remains connected")
	if sourceSession.Context().Err() != nil {
		t.Fatal("screen resize interrupted the existing connection")
	}
}
