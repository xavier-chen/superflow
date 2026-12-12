// Package input implements the KVM state machine in Go. Native code only bridges OS APIs.
package input

import (
	"context"
	"errors"
	"math"
	"sort"
	"sync"
	"time"

	"superflow.local/superflow/internal/config"
	"superflow.local/superflow/internal/i18n"
	"superflow.local/superflow/internal/wire"
)

// Local motion includes normalized coordinates and normalized relative deltas.
type Local struct {
	wire.Event
	DeltaX, DeltaY float64
}
type Options struct {
	Devices       []string
	Width, Height int
	Capture       bool
}
type Driver interface {
	Capture(context.Context, func(Local) bool) error
	Inject(wire.Event) error
	Close() error
}

// pressedState lets capture recover when a release never reaches the event tap.
type pressedState interface {
	KeyPressed(uint16) bool
	ButtonPressed(uint8) bool
}

type Sink interface {
	SendInput(wire.Event) bool
	SendMotion(wire.Event)
}

// Receiver owns all injected-down state, releasing it on disconnect and focus loss.
type Receiver struct {
	mu         sync.Mutex
	driver     Driver
	epoch, seq uint64
	focused    bool
	keys       map[uint16]bool
	buttons    map[uint8]bool
}

func NewReceiver(d Driver) *Receiver {
	return &Receiver{driver: d, keys: map[uint16]bool{}, buttons: map[uint8]bool{}}
}
func (r *Receiver) reset() error {
	var err error
	for k := range r.keys {
		err = errors.Join(err, r.driver.Inject(wire.Event{Type: "key", Key: k}))
	}
	clear(r.keys)
	for b := range r.buttons {
		err = errors.Join(err, r.driver.Inject(wire.Event{Type: "button", Button: b}))
	}
	clear(r.buttons)
	r.focused = false
	return err
}
func (r *Receiver) Reset() error {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.epoch = 0
	r.seq = 0
	return r.reset()
}
func (r *Receiver) Apply(e wire.Event) error {
	if err := e.Validate(); err != nil {
		return err
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if e.Type == "focus" {
		if e.Epoch <= r.epoch {
			return nil
		}
		if err := r.reset(); err != nil {
			return err
		}
		r.epoch = e.Epoch
		r.seq = 0
		r.focused = true
		if target, ok := r.driver.(interface{ RestoreCursor() }); ok {
			target.RestoreCursor()
		}
		return r.driver.Inject(wire.Event{Type: "move", X: e.X, Y: e.Y})
	}
	if !r.focused || e.Epoch != r.epoch {
		return nil
	}
	if e.Type == "blur" {
		return r.reset()
	}
	if e.Type == "move" {
		if e.Sequence <= r.seq {
			return nil
		}
		r.seq = e.Sequence
		return r.driver.Inject(e)
	}
	// A click carries its latest pointer snapshot, even when its datagram was lost.
	if e.Sequence >= r.seq {
		r.seq = e.Sequence
		if err := r.driver.Inject(wire.Event{Type: "move", X: e.X, Y: e.Y}); err != nil {
			return err
		}
	}
	switch e.Type {
	case "key":
		if !e.Down && !r.keys[e.Key] {
			return nil
		}
		r.keys[e.Key] = e.Down
		if !e.Down {
			delete(r.keys, e.Key)
		}
	case "button":
		if !e.Down && !r.buttons[e.Button] {
			return nil
		}
		r.buttons[e.Button] = e.Down
		if !e.Down {
			delete(r.buttons, e.Button)
		}
	}
	return r.driver.Inject(e)
}

type handoff struct {
	name  string
	epoch uint64
	x, y  float64
	timer *time.Timer
}

type Router struct {
	mu            sync.Mutex
	local, active string
	screens       []config.Screen
	peers         map[string]Sink
	driver        Driver
	keys          map[uint16]bool
	buttons       map[uint8]bool
	epoch, seq    uint64
	nextEpoch     uint64
	pending       *handoff
	incoming      string
	x, y          float64
	cooldown      time.Time
	onChange      func(string)
}

func NewRouter(local string, screens []config.Screen, d Driver, onChange func(string)) *Router {
	return &Router{local: local, active: local, screens: screens, peers: map[string]Sink{}, driver: d,
		keys: map[uint16]bool{}, buttons: map[uint8]bool{}, x: .5, y: .5, onChange: onChange}
}
func (r *Router) Add(name string, s Sink) { r.mu.Lock(); defer r.mu.Unlock(); r.peers[name] = s }
func (r *Router) SetScreens(screens []config.Screen) {
	r.mu.Lock()
	defer r.mu.Unlock()
	r.screens = append([]config.Screen(nil), screens...)
}
func (r *Router) Remove(name string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.active == name {
		r.switchTo(r.local, .5, .5)
	}
	if r.pending != nil && r.pending.name == name {
		r.cancelHandoff()
	}
	if r.incoming == name {
		r.incoming = ""
	}
	delete(r.peers, name)
}
func (r *Router) Local() { r.mu.Lock(); defer r.mu.Unlock(); r.switchTo(r.local, .5, .5) }
func (r *Router) Select(name string) error {
	r.mu.Lock()
	defer r.mu.Unlock()
	if name != r.local {
		if r.peers[name] == nil {
			return errors.New(i18n.T("The target device is offline"))
		}
		found := false
		for _, s := range r.screens {
			if s.Name == name {
				found = true
				break
			}
		}
		if !found {
			return errors.New(i18n.T("Add the target to the screen layout first"))
		}
		r.reconcilePressed()
		if len(r.buttons) > 0 {
			return errors.New(i18n.T("Release the mouse buttons first"))
		}
	}
	r.switchTo(name, .5, .5)
	if r.active != name && (r.pending == nil || r.pending.name != name) {
		return errors.New(i18n.T("Could not switch devices. Check input permissions."))
	}
	return nil
}
func (r *Router) switchTo(name string, x, y float64) {
	if name != r.local && r.incoming != "" {
		return
	}
	if r.pending != nil && r.pending.name == name {
		return
	}
	r.cancelHandoff()
	if name == r.active {
		return
	}
	sink := r.peers[name]
	if name != r.local && sink == nil {
		return
	}
	r.nextEpoch++
	epoch := r.nextEpoch
	if peer, ok := sink.(interface{ RequiresFocusAck() bool }); ok && peer.RequiresFocusAck() {
		h := &handoff{name: name, epoch: epoch, x: clamp(x), y: clamp(y)}
		if !sink.SendInput(wire.Event{Type: "focus", Epoch: epoch, X: h.x, Y: h.y}) {
			return
		}
		r.pending = h
		h.timer = time.AfterFunc(750*time.Millisecond, func() {
			r.mu.Lock()
			defer r.mu.Unlock()
			if r.pending == h {
				r.cancelHandoff()
			}
		})
		return
	}
	r.commitHandoff(name, epoch, x, y, false)
}

func (r *Router) cancelHandoff() {
	if h := r.pending; h != nil {
		h.timer.Stop()
		r.pending = nil
		if sink := r.peers[h.name]; sink != nil {
			sink.SendInput(wire.Event{Type: "blur", Epoch: h.epoch})
		}
	}
}

func (r *Router) ConfirmHandoff(name string, epoch uint64, accepted bool) {
	r.mu.Lock()
	defer r.mu.Unlock()
	h := r.pending
	if h == nil || h.name != name || h.epoch != epoch {
		return
	}
	if !accepted || len(r.buttons) != 0 {
		r.cancelHandoff()
		return
	}
	h.timer.Stop()
	r.pending = nil
	if !r.commitHandoff(name, epoch, h.x, h.y, true) {
		if sink := r.peers[name]; sink != nil {
			sink.SendInput(wire.Event{Type: "blur", Epoch: epoch})
		}
	}
}

// AcceptInbound serializes receive-side focus with local edge handoffs.
func (r *Router) AcceptInbound(name string, apply func() error) (bool, error) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.active != r.local || r.pending != nil || r.incoming != "" && r.incoming != name {
		return false, nil
	}
	if err := apply(); err != nil {
		return false, err
	}
	r.incoming = name
	return true, nil
}

func (r *Router) ReleaseInbound(name string) {
	r.mu.Lock()
	defer r.mu.Unlock()
	if r.incoming == name {
		r.incoming = ""
	}
}

func (r *Router) commitHandoff(name string, epoch uint64, x, y float64, acknowledged bool) bool {
	if driver, ok := r.driver.(interface{ SetRemote(bool) error }); ok {
		if err := driver.SetRemote(name != r.local); err != nil {
			return false
		}
	}
	if s := r.peers[r.active]; s != nil {
		s.SendInput(wire.Event{Type: "blur", Epoch: r.epoch})
	}
	// Release physically held modifiers locally before suppressing subsequent events.
	if r.active == r.local && r.driver != nil {
		for k := range r.keys {
			_ = r.driver.Inject(wire.Event{Type: "key", Key: k})
		}
	}
	r.epoch = epoch
	r.seq = 0
	r.x = clamp(x)
	r.y = clamp(y)
	r.active = name
	r.cooldown = time.Now().Add(350 * time.Millisecond)
	if s := r.peers[name]; s != nil {
		if !acknowledged && !s.SendInput(wire.Event{Type: "focus", Epoch: r.epoch, X: r.x, Y: r.y}) {
			r.active = r.local
			if driver, ok := r.driver.(interface{ SetRemote(bool) error }); ok {
				_ = driver.SetRemote(false)
			}
		}
	} else if r.driver != nil {
		_ = r.driver.Inject(wire.Event{Type: "move", X: r.x, Y: r.y})
	}
	if r.onChange != nil {
		r.onChange(r.active)
	}
	return r.active == name
}
func clamp(v float64) float64 { return math.Max(0, math.Min(1, v)) }

func (r *Router) reconcilePressed() {
	state, ok := r.driver.(pressedState)
	if !ok {
		return
	}
	for k := range r.keys {
		if !state.KeyPressed(k) {
			delete(r.keys, k)
			if r.active != r.local {
				r.forward(wire.Event{Type: "key", Key: k})
			}
		}
	}
	for b := range r.buttons {
		if !state.ButtonPressed(b) {
			delete(r.buttons, b)
			if r.active != r.local {
				r.forward(wire.Event{Type: "button", Button: b})
			}
		}
	}
}

func (r *Router) neighbor(dx, dy int) string {
	var cur *config.Screen
	for i := range r.screens {
		if r.screens[i].Name == r.active {
			cur = &r.screens[i]
			break
		}
	}
	if cur == nil {
		return ""
	}
	for _, s := range r.screens {
		if s.X == cur.X+dx && s.Y == cur.Y+dy && (s.Name == r.local || r.peers[s.Name] != nil) {
			return s.Name
		}
	}
	return ""
}

// Handle returns true when the physical event must be suppressed on the host.
func (r *Router) Handle(l Local) bool {
	r.mu.Lock()
	defer r.mu.Unlock()
	e := l.Event
	wasRemote := r.active != r.local
	if e.Type == "key" {
		repeated := e.Down && r.keys[e.Key]
		if e.Down {
			r.keys[e.Key] = true
		} else {
			delete(r.keys, e.Key)
		}
		ctrl := r.keys[224] || r.keys[228]
		alt := r.keys[226] || r.keys[230]
		if e.Key == 69 || e.Key == 41 {
			if e.Down && ctrl && alt {
				if repeated {
					return true
				}
				if wasRemote || e.Key == 41 {
					r.switchTo(r.local, .5, .5)
				} else {
					var names []string
					for _, s := range r.screens {
						if r.peers[s.Name] != nil {
							names = append(names, s.Name)
						}
					}
					sort.Strings(names)
					if len(names) > 0 {
						r.switchTo(names[0], .5, .5)
					}
				}
				return true
			}
			// Consume the shortcut's release as well.
			if !e.Down && ctrl && alt {
				return true
			}
		}
	}
	if e.Type == "button" {
		if e.Down {
			r.buttons[e.Button] = true
		} else {
			delete(r.buttons, e.Button)
		}
	}
	if e.Type == "move" {
		if wasRemote {
			r.x += l.DeltaX
			r.y += l.DeltaY
		} else {
			r.x = e.X
			r.y = e.Y
		}
		r.x = clamp(r.x)
		r.y = clamp(r.y)
		if time.Now().After(r.cooldown) {
			dx, dy := 0, 0
			x, y := r.x, r.y
			if r.x >= .999 && l.DeltaX > 0 {
				dx = 1
				x = .002
			} else if r.x <= .001 && l.DeltaX < 0 {
				dx = -1
				x = .998
			} else if r.y >= .999 && l.DeltaY > 0 {
				dy = 1
				y = .002
			} else if r.y <= .001 && l.DeltaY < 0 {
				dy = -1
				y = .998
			}
			if dx != 0 || dy != 0 {
				if name := r.neighbor(dx, dy); name != "" {
					active := r.active
					r.reconcilePressed()
					if r.active == active && len(r.buttons) == 0 && len(r.keys) == 0 {
						r.switchTo(name, x, y)
					}
				}
			}
		}
	}
	if r.active == r.local {
		return wasRemote
	}
	return r.forward(e)
}

func (r *Router) forward(e wire.Event) bool {
	s := r.peers[r.active]
	if s == nil {
		r.switchTo(r.local, .5, .5)
		return false
	}
	r.seq++
	e.Epoch = r.epoch
	e.Sequence = r.seq
	e.X = r.x
	e.Y = r.y
	if e.Type == "move" {
		s.SendMotion(e)
	} else if !s.SendInput(e) {
		r.switchTo(r.local, .5, .5)
		return false
	}
	return true
}
