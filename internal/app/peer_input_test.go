package app

import (
	"context"
	"testing"
	"time"

	"github.com/quic-go/quic-go"
	"superflow.local/superflow/internal/audio"
	"superflow.local/superflow/internal/config"
	"superflow.local/superflow/internal/input"
	"superflow.local/superflow/internal/transport"
	"superflow.local/superflow/internal/wire"
)

type testInputDriver struct {
	motions chan wire.Event
}

func (*testInputDriver) Capture(context.Context, func(input.Local) bool) error { return nil }
func (*testInputDriver) Close() error                                          { return nil }
func (d *testInputDriver) Inject(event wire.Event) error {
	if event.Type == "move" {
		d.motions <- event
	}
	return nil
}

func TestPairedDevicesCanControlEachOtherOverOneConnection(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 6*time.Second)
	defer cancel()
	hub, err := config.New("hub", "Mac")
	if err != nil {
		t.Fatal(err)
	}
	hub.Screens = append(hub.Screens, config.Screen{Name: "Ubuntu", X: 1})
	node, err := config.New("node", "Ubuntu")
	if err != nil {
		t.Fatal(err)
	}
	cert, err := transport.ServerTLS(hub)
	if err != nil {
		t.Fatal(err)
	}
	listener, err := quic.ListenAddr("127.0.0.1:0", cert, transport.Settings())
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
	create := func(c *config.Config) (*App, *testInputDriver) {
		runtime, err := New(c)
		if err != nil {
			t.Fatal(err)
		}
		driver := &testInputDriver{motions: make(chan wire.Event, 32)}
		runtime.audio = audio.NewManager(c.Audio)
		runtime.receiver = input.NewReceiver(driver)
		runtime.router = input.NewRouter(c.Name, c.Screens, driver, func(name string) { runtime.focus.Store(name) })
		return runtime, driver
	}
	mac, macDriver := create(hub)
	ubuntu, ubuntuDriver := create(node)
	accepted := make(chan error, 1)
	done := make(chan struct{}, 2)
	go func() {
		conn, err := listener.Accept(ctx)
		if err != nil {
			accepted <- err
			return
		}
		session, err := transport.Accept(ctx, conn, hub)
		accepted <- err
		if err != nil {
			return
		}
		mac.serve(ctx, session)
		done <- struct{}{}
	}()
	session, err := transport.Dial(ctx, node)
	if err != nil {
		t.Fatal(err)
	}
	if err := <-accepted; err != nil {
		t.Fatal(err)
	}
	go func() {
		ubuntu.serve(ctx, session)
		done <- struct{}{}
	}()
	defer func() {
		cancel()
		for range 2 {
			<-done
		}
	}()
	for len(mac.Snapshot().Peers) != 1 || len(ubuntu.Snapshot().Peers) != 1 {
		select {
		case <-ctx.Done():
			t.Fatal("pair did not connect")
		case <-time.After(10 * time.Millisecond):
		}
	}
	expectMotion := func(driver *testInputDriver, at float64) {
		t.Helper()
		for {
			select {
			case move := <-driver.motions:
				if move.X == at {
					return
				}
			case <-ctx.Done():
				t.Fatalf("expected receiver motion at %v", at)
			}
		}
	}
	layout := ubuntu.Snapshot().Screens
	if len(layout) != 2 || layout[0].Name != "Ubuntu" || layout[0].X != 1 || layout[1].X != 0 {
		t.Fatalf("did not use the paired screen layout: %+v", layout)
	}
	mac.router.Handle(input.Local{Event: wire.Event{Type: "move", X: 1, Y: .4}, DeltaX: .02})
	waitTarget := func(runtime *App, want string) {
		t.Helper()
		for runtime.Snapshot().Target != want {
			select {
			case <-ctx.Done():
				t.Fatalf("expected input target %s", want)
			case <-time.After(10 * time.Millisecond):
			}
		}
	}
	waitTarget(mac, "Ubuntu")
	expectMotion(ubuntuDriver, .002)
	mac.router.Local()
	expectMotion(macDriver, .5)
	for ubuntu.Snapshot().Target != "Mac" {
		ubuntu.router.Handle(input.Local{Event: wire.Event{Type: "move", X: 0, Y: .6}, DeltaX: -.02})
		select {
		case <-ctx.Done():
			t.Fatal("Ubuntu left edge did not select Mac")
		case <-time.After(20 * time.Millisecond):
		}
	}
	expectMotion(macDriver, .998)
}
