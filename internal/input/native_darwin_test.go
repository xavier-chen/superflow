//go:build darwin

package input

import (
	"slices"
	"testing"
)

func TestCoreGraphicsBindings(t *testing.T) {
	// Loads APIs and reads geometry only; never creates a hook or injects input.
	if err := loadMac(); err != nil {
		t.Fatal(err)
	}
	b := desktop()
	if b.Size.Width <= 0 || b.Size.Height <= 0 {
		t.Fatalf("invalid CoreGraphics CGRect ABI: %+v", b)
	}
}

func TestMacModifierFlagsFollowEachShiftKey(t *testing.T) {
	const (
		left  = uint16(56)
		right = uint16(60)
		shift = uint64(1 << 17)
	)
	for _, test := range []struct {
		name    string
		code    uint16
		flags   uint64
		wasDown bool
		want    bool
	}{
		{"left press", left, shift | 0x02, false, true},
		{"right press while left held", right, shift | 0x06, false, true},
		{"left release while right held", left, shift | 0x04, true, false},
		{"right release while left held", right, shift | 0x02, true, false},
		{"last Shift released", right, 1 << 18, true, false},
		{"flags without side bits on press", left, shift, false, true},
		{"flags without side bits on release", left, shift, true, false},
	} {
		t.Run(test.name, func(t *testing.T) {
			down, isModifier := macModifierDown(test.code, test.flags, test.wasDown)
			if !isModifier || down != test.want {
				t.Fatalf("got down=%v, isModifier=%v, want down=%v", down, isModifier, test.want)
			}
		})
	}
}

func TestMacCursorReturnsLocalControl(t *testing.T) {
	for _, tt := range []struct {
		name       string
		background bool
		want       []string
	}{
		{"WindowServer setting", true, []string{"enable background", "hide", "show", "associate", "disable background"}},
		{"fallback", false, []string{"hide", "show", "associate"}},
	} {
		t.Run(tt.name, func(t *testing.T) {
			var calls []string
			api := macAPI{
				mainDisplay: func() uint32 { return 7 },
				hideCursor:  func(uint32) int32 { calls = append(calls, "hide"); return 0 },
				showCursor:  func(uint32) int32 { calls = append(calls, "show"); return 0 },
				associateCursor: func(connected bool) int32 {
					if !connected {
						t.Fatal("disconnected the mouse while returning to Mac")
					}
					calls = append(calls, "associate")
					return 0
				},
			}
			if tt.background {
				api.backgroundCursor = func(enabled bool) bool {
					if enabled {
						calls = append(calls, "enable background")
					} else {
						calls = append(calls, "disable background")
					}
					return true
				}
			}
			var cursor macCursor
			cursor.update(&api, true, false)
			cursor.update(&api, true, false)
			cursor.update(&api, false, false)
			cursor.update(&api, false, false)
			if !slices.Equal(calls, tt.want) {
				t.Fatalf("cursor calls: got %v, want %v", calls, tt.want)
			}
		})
	}
}

func TestMacCursorRestoresOnInboundFocus(t *testing.T) {
	var calls []string
	api := macAPI{
		mainDisplay: func() uint32 { return 7 },
		backgroundCursor: func(enabled bool) bool {
			if enabled {
				calls = append(calls, "enable background")
			} else {
				calls = append(calls, "disable background")
			}
			return true
		},
		showCursor: func(display uint32) int32 {
			if display != 7 {
				t.Fatalf("show used display %d", display)
			}
			calls = append(calls, "show")
			return 0
		},
		associateCursor: func(connected bool) int32 {
			if !connected {
				t.Fatal("disconnected the mouse on inbound focus")
			}
			calls = append(calls, "associate")
			return 0
		},
	}
	driver := &nativeDriver{}
	var cursor macCursor
	cursor.update(&api, false, driver.cursorEntry.Swap(false))
	driver.RestoreCursor()
	cursor.update(&api, false, driver.cursorEntry.Swap(false))
	cursor.update(&api, false, driver.cursorEntry.Swap(false))
	want := []string{"enable background", "show", "associate", "disable background"}
	if !slices.Equal(calls, want) {
		t.Fatalf("cursor calls: got %v, want %v", calls, want)
	}
}

func TestMacRemoteSelectionDoesNotTouchWindowServer(t *testing.T) {
	driver := &nativeDriver{}
	if err := driver.SetRemote(true); err != nil || !driver.remote.Load() {
		t.Fatalf("could not select remote input: %v", err)
	}
	if err := driver.Close(); err != nil || driver.remote.Load() {
		t.Fatalf("could not release remote input: %v", err)
	}
	if err := driver.SetRemote(true); err == nil {
		t.Fatal("stopped capture re-entered remote input")
	}
}
