package input

import (
	"context"
	"testing"
	"time"

	"superflow.local/superflow/internal/config"
	"superflow.local/superflow/internal/wire"
)

type fakeDriver struct{ events []wire.Event }

func (d *fakeDriver) Capture(context.Context, func(Local) bool) error { return nil }
func (d *fakeDriver) Inject(e wire.Event) error                       { d.events = append(d.events, e); return nil }
func (d *fakeDriver) Close() error                                    { return nil }

type fakeSink struct {
	events, motions []wire.Event
	fail            bool
}

type cursorReceiverDriver struct {
	fakeDriver
	entries int
}

func (d *cursorReceiverDriver) RestoreCursor() { d.entries++ }

func TestReceiverRestoresCursorOnNewFocus(t *testing.T) {
	driver := &cursorReceiverDriver{}
	receiver := NewReceiver(driver)
	for _, event := range []wire.Event{
		{Type: "focus", Epoch: 1, X: .998, Y: .5},
		{Type: "move", Epoch: 1, Sequence: 1, X: .9, Y: .5},
		{Type: "focus", Epoch: 1, X: .998, Y: .5},
		{Type: "blur", Epoch: 1},
		{Type: "focus", Epoch: 2, X: .998, Y: .5},
	} {
		if err := receiver.Apply(event); err != nil {
			t.Fatal(err)
		}
	}
	if driver.entries != 2 {
		t.Fatalf("restored cursor %d times, want once per new focus", driver.entries)
	}
}

type physicalDriver struct {
	fakeDriver
	keys    map[uint16]bool
	buttons map[uint8]bool
}

func (d *physicalDriver) KeyPressed(key uint16) bool      { return d.keys[key] }
func (d *physicalDriver) ButtonPressed(button uint8) bool { return d.buttons[button] }

func (s *fakeSink) SendInput(e wire.Event) bool { s.events = append(s.events, e); return !s.fail }
func (s *fakeSink) SendMotion(e wire.Event)     { s.motions = append(s.motions, e) }
func TestReceiverReleasesAndOrders(t *testing.T) {
	d := &fakeDriver{}
	r := NewReceiver(d)
	apply := func(e wire.Event) {
		t.Helper()
		if err := r.Apply(e); err != nil {
			t.Fatal(err)
		}
	}
	apply(wire.Event{Type: "move", Epoch: 1, Sequence: 5, X: .9})
	if len(d.events) != 0 {
		t.Fatal("motion before focus")
	}
	apply(wire.Event{Type: "focus", Epoch: 1, X: .5, Y: .5})
	apply(wire.Event{Type: "move", Epoch: 1, Sequence: 5, X: .8, Y: .5})
	count := len(d.events)
	apply(wire.Event{Type: "move", Epoch: 1, Sequence: 4, X: .2})
	if len(d.events) != count {
		t.Fatal("stale motion applied")
	}
	apply(wire.Event{Type: "key", Epoch: 1, Sequence: 6, Key: 225, Down: true, X: .9, Y: .5})
	apply(wire.Event{Type: "button", Epoch: 1, Sequence: 7, Button: 1, Down: true, X: .9, Y: .5})
	if err := r.Reset(); err != nil {
		t.Fatal(err)
	}
	var keyUp, buttonUp bool
	for _, e := range d.events {
		if e.Type == "key" && e.Key == 225 && !e.Down {
			keyUp = true
		}
		if e.Type == "button" && !e.Down {
			buttonUp = true
		}
	}
	if !keyUp || !buttonUp {
		t.Fatal("disconnect left injected input down")
	}
}
func TestClickRepairsLostMotion(t *testing.T) {
	d := &fakeDriver{}
	r := NewReceiver(d)
	_ = r.Apply(wire.Event{Type: "focus", Epoch: 1})
	_ = r.Apply(wire.Event{Type: "button", Epoch: 1, Sequence: 20, Button: 1, Down: true, X: .75, Y: .25})
	if len(d.events) != 3 || d.events[1].Type != "move" || d.events[1].X != .75 || d.events[2].Type != "button" {
		t.Fatalf("click snapshot: %+v", d.events)
	}
	_ = r.Apply(wire.Event{Type: "move", Epoch: 1, Sequence: 19, X: .1})
	if len(d.events) != 3 {
		t.Fatal("late motion moved cursor back")
	}
}
func TestRouterEdgesHotkeyAndDisconnect(t *testing.T) {
	d := &fakeDriver{}
	s := &fakeSink{}
	r := NewRouter("mac", []config.Screen{{Name: "mac"}, {Name: "linux", X: 1}}, d, nil)
	r.Add("linux", s)
	if !r.Handle(Local{Event: wire.Event{Type: "move", X: 1, Y: .4}, DeltaX: .01}) {
		t.Fatal("edge failed to capture")
	}
	if s.events[0].Type != "focus" {
		t.Fatal("missing focus")
	}
	r.Handle(Local{Event: wire.Event{Type: "key", Key: 4, Down: true}})
	r.Remove("linux")
	if s.events[len(s.events)-1].Type != "blur" || r.active != "mac" {
		t.Fatal("disconnect didn't return local")
	}
	r.Add("linux", s)
	r.cooldown = time.Now().Add(-time.Second)
	r.Handle(Local{Event: wire.Event{Type: "key", Key: 224, Down: true}})
	r.Handle(Local{Event: wire.Event{Type: "key", Key: 226, Down: true}})
	if !r.Handle(Local{Event: wire.Event{Type: "key", Key: 69, Down: true}}) || r.active != "linux" {
		t.Fatal("shortcut failed")
	}
	if !r.Handle(Local{Event: wire.Event{Type: "key", Key: 41, Down: true}}) || r.active != "mac" {
		t.Fatal("emergency return failed")
	}
}
func TestRouterQueueFailureRestoresLocal(t *testing.T) {
	r := NewRouter("mac", []config.Screen{{Name: "mac"}, {Name: "linux", X: 1}}, &fakeDriver{}, nil)
	s := &fakeSink{}
	r.Add("linux", s)
	r.Handle(Local{Event: wire.Event{Type: "move", X: 1}, DeltaX: .1})
	s.fail = true
	r.Handle(Local{Event: wire.Event{Type: "key", Key: 4, Down: true}})
	if r.active != "mac" {
		t.Fatal("queue overflow captured local input")
	}
}

func TestRouterRecoversLostReleaseAfterClickingDevice(t *testing.T) {
	d := &physicalDriver{keys: map[uint16]bool{4: true}}
	s := &fakeSink{}
	r := NewRouter("mac", []config.Screen{{Name: "mac"}, {Name: "linux", X: 1}}, d, nil)
	r.Add("linux", s)
	r.Handle(Local{Event: wire.Event{Type: "key", Key: 4, Down: true}})
	if err := r.Select("linux"); err != nil {
		t.Fatal(err)
	}
	d.keys[4] = false // The release happened while the event tap was interrupted.
	r.cooldown = time.Now().Add(-time.Second)
	r.Handle(Local{Event: wire.Event{Type: "move"}, DeltaX: -.6})
	if r.active != "mac" {
		t.Fatalf("lost key release blocked the return edge: target is %q", r.active)
	}
	if len(s.events) != 3 || s.events[2].Type != "blur" {
		t.Fatalf("expected a release before blur, got %+v", s.events)
	}
	release := s.events[1]
	if release.Type != "key" || release.Key != 4 || release.Down || release.Validate() != nil {
		t.Fatalf("invalid recovery release: %+v", release)
	}
	r.Handle(Local{Event: wire.Event{Type: "key", Key: 5, Down: true}})
	r.cooldown = time.Now().Add(-time.Second)
	r.Handle(Local{Event: wire.Event{Type: "move", X: 1, Y: .4}, DeltaX: .02})
	if r.active != "linux" {
		t.Fatalf("could not reenter the peer after returning: target is %q", r.active)
	}
}

func TestRouterPhysicalDragAndExplicitReturn(t *testing.T) {
	d := &physicalDriver{buttons: map[uint8]bool{1: true}}
	r := NewRouter("mac", []config.Screen{{Name: "mac"}, {Name: "linux", X: 1}}, d, nil)
	r.Add("linux", &fakeSink{})
	if err := r.Select("linux"); err != nil {
		t.Fatal(err)
	}
	r.Handle(Local{Event: wire.Event{Type: "button", Button: 1, Down: true}})
	r.cooldown = time.Now().Add(-time.Second)
	r.Handle(Local{Event: wire.Event{Type: "move"}, DeltaX: -.6})
	if r.active != "linux" {
		t.Fatal("switched during a physical drag")
	}
	if err := r.Select("mac"); err != nil {
		t.Fatalf("explicit return was blocked: %v", err)
	}
	d.buttons[1] = false // The release did not reach the capture callback.
	r.cooldown = time.Now().Add(-time.Second)
	r.Handle(Local{Event: wire.Event{Type: "move", X: 1, Y: .4}, DeltaX: .02})
	if r.active != "linux" {
		t.Fatalf("lost button release blocked reentry: target is %q", r.active)
	}
}

type acknowledgingSink struct{ fakeSink }

func (*acknowledgingSink) RequiresFocusAck() bool { return true }

type captureStateDriver struct {
	fakeDriver
	remote bool
}

func (d *captureStateDriver) SetRemote(remote bool) error {
	d.remote = remote
	return nil
}

func TestHandoffRequiresAcknowledgmentBeforeCapturing(t *testing.T) {
	driver := &captureStateDriver{}
	r := NewRouter("mac", []config.Screen{{Name: "mac"}, {Name: "ubuntu", X: 1}}, driver, nil)
	sink := &acknowledgingSink{}
	r.Add("ubuntu", sink)
	if r.Handle(Local{Event: wire.Event{Type: "move", X: 1}, DeltaX: .01}) || driver.remote {
		t.Fatal("local pointer was grabbed before the other device replied")
	}
	first := sink.events[0].Epoch
	if accepted, err := r.AcceptInbound("ubuntu", func() error { return nil }); accepted || err != nil {
		t.Fatal("crossed handoff was accepted while already requesting the peer")
	}
	r.ConfirmHandoff("ubuntu", first, false)
	if r.pending != nil || r.active != "mac" || driver.remote {
		t.Fatal("rejected handoff did not preserve local control")
	}
	r.Handle(Local{Event: wire.Event{Type: "move", X: 1}, DeltaX: .01})
	second := sink.events[len(sink.events)-1].Epoch
	r.ConfirmHandoff("ubuntu", first, true)
	if driver.remote {
		t.Fatal("received a stale acknowledgment")
	}
	r.ConfirmHandoff("ubuntu", second, true)
	if r.active != "ubuntu" || !driver.remote {
		t.Fatal("the accepted handoff did not activate remote control")
	}
	r.Local()
	if r.active != "mac" || driver.remote {
		t.Fatal("local control did not release the grab")
	}
}

func TestInboundFocusBlocksLocalEdgeUntilReleased(t *testing.T) {
	driver := &captureStateDriver{}
	r := NewRouter("mac", []config.Screen{{Name: "mac"}, {Name: "ubuntu", X: 1}}, driver, nil)
	sink := &acknowledgingSink{}
	r.Add("ubuntu", sink)
	if accepted, err := r.AcceptInbound("ubuntu", func() error { return nil }); !accepted || err != nil {
		t.Fatal("could not claim local input")
	}
	r.Handle(Local{Event: wire.Event{Type: "move", X: 1}, DeltaX: .01})
	if len(sink.events) != 0 || driver.remote {
		t.Fatal("receiving keyboard and mouse input allowed the destination to hide its cursor")
	}
	r.ReleaseInbound("ubuntu")
	r.Handle(Local{Event: wire.Event{Type: "move", X: 1}, DeltaX: .01})
	if len(sink.events) != 1 {
		t.Fatal("edge input remained blocked after remote control ended")
	}
	r.Local()
}
