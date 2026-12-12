//go:build darwin && desktop && !ci

package windowshare

import (
	"context"
	"errors"
	"fmt"
	"math"
	"os"
	"runtime"
	"sort"
	"strings"
	"sync"
	"unsafe"

	"github.com/ebitengine/purego"
	"github.com/ebitengine/purego/objc"
	"superflow.local/superflow/internal/input"
	"superflow.local/superflow/internal/wire"
)

type point struct{ X, Y float64 }
type size struct{ Width, Height float64 }
type rect struct {
	Point point
	Size  size
}

type screenAPI struct {
	preflight, request                           func() bool
	windows                                      func(uint32, uint32) objc.ID
	displayBounds                                func(uint32) rect
	displayPixels                                func(uint32) uint
	displayActive                                func(uint32) bool
	session                                      func() objc.ID
	axApp                                        func(int32) objc.ID
	axGet                                        func(objc.ID, objc.ID, *objc.ID) int32
	axSet                                        func(objc.ID, objc.ID, objc.ID) int32
	axAction                                     func(objc.ID, objc.ID) int32
	axValue                                      func(int32, unsafe.Pointer) objc.ID
	axRead                                       func(objc.ID, int32, unsafe.Pointer) bool
	cfString                                     func(uintptr, string, uint32) objc.ID
	cfRetain                                     func(objc.ID) objc.ID
	cfRelease                                    func(objc.ID)
	imageBuffer                                  func(objc.ID) uintptr
	screenshot, shareable, filter, configuration objc.ID
}

var native screenAPI
var nativeOnce sync.Once
var nativeErr error

func loadScreen() error {
	nativeOnce.Do(func() {
		if nativeErr = loadVideo(); nativeErr != nil {
			return
		}
		defer func() {
			if value := recover(); value != nil {
				nativeErr = fmt.Errorf("screen capture APIs: %v", value)
			}
		}()
		for _, framework := range []string{"AppKit", "ScreenCaptureKit", "ApplicationServices", "CoreFoundation"} {
			if _, err := purego.Dlopen("/System/Library/Frameworks/"+framework+".framework/"+framework, purego.RTLD_NOW|purego.RTLD_GLOBAL); err != nil {
				nativeErr = err
				return
			}
		}
		for _, symbol := range []struct {
			dest any
			name string
		}{
			{&native.preflight, "CGPreflightScreenCaptureAccess"},
			{&native.request, "CGRequestScreenCaptureAccess"},
			{&native.windows, "CGWindowListCopyWindowInfo"},
			{&native.displayBounds, "CGDisplayBounds"},
			{&native.displayPixels, "CGDisplayPixelsWide"},
			{&native.displayActive, "CGDisplayIsActive"},
			{&native.session, "CGSessionCopyCurrentDictionary"},
			{&native.axApp, "AXUIElementCreateApplication"},
			{&native.axGet, "AXUIElementCopyAttributeValue"},
			{&native.axSet, "AXUIElementSetAttributeValue"},
			{&native.axAction, "AXUIElementPerformAction"},
			{&native.axValue, "AXValueCreate"},
			{&native.axRead, "AXValueGetValue"},
			{&native.cfString, "CFStringCreateWithCString"},
			{&native.cfRetain, "CFRetain"},
			{&native.cfRelease, "CFRelease"},
			{&native.imageBuffer, "CMSampleBufferGetImageBuffer"},
		} {
			purego.RegisterLibFunc(symbol.dest, purego.RTLD_DEFAULT, symbol.name)
		}
		native.screenshot = objc.ID(objc.GetClass("SCScreenshotManager"))
		native.shareable = objc.ID(objc.GetClass("SCShareableContent"))
		native.filter = objc.ID(objc.GetClass("SCContentFilter"))
		native.configuration = objc.ID(objc.GetClass("SCStreamConfiguration"))
		if native.screenshot == 0 || native.filter == 0 || native.shareable == 0 {
			nativeErr = ErrUnavailable
		}
	})
	return nativeErr
}

var selectors sync.Map

func sel(name string) objc.SEL {
	if value, ok := selectors.Load(name); ok {
		return value.(objc.SEL)
	}
	value := objc.RegisterName(name)
	selectors.Store(name, value)
	return value
}

func send(object objc.ID, name string, args ...any) objc.ID {
	return object.Send(sel(name), args...)
}

func pool() func() {
	runtime.LockOSThread()
	p := send(objc.ID(objc.GetClass("NSAutoreleasePool")), "new")
	return func() {
		send(p, "drain")
		runtime.UnlockOSThread()
	}
}

func cfString(value string) objc.ID { return native.cfString(0, value, 0x08000100) }

func value(object objc.ID, key string) objc.ID {
	k := cfString(key)
	defer native.cfRelease(k)
	return send(object, "objectForKey:", k)
}

func number(object objc.ID, key string) int64 {
	return objc.Send[int64](value(object, key), sel("longLongValue"))
}

func decimal(object objc.ID, key string) float64 {
	return objc.Send[float64](value(object, key), sel("doubleValue"))
}

func yes(object objc.ID, selector string, args ...any) bool {
	return objc.Send[bool](object, sel(selector), args...)
}

func str(object objc.ID) string {
	if object == 0 {
		return ""
	}
	return objc.Send[string](object, sel("UTF8String"))
}

func retain(object objc.ID) objc.ID { return send(object, "retain") }
func release(object objc.ID)        { send(object, "release") }

func CanShare() bool { return loadScreen() == nil }

type capturedObject struct {
	target Target
	object objc.ID
}

func shareable(ctx context.Context) (objc.ID, error) {
	type result struct {
		object objc.ID
		err    error
	}
	results := make(chan result)
	handler := objc.NewBlock(func(_ objc.Block, content, failure objc.ID) {
		var r result
		if content != 0 {
			r.object = retain(content)
		} else {
			r.err = ErrPermission
			if detail := str(send(failure, "localizedDescription")); detail != "" {
				r.err = fmt.Errorf("%w (%s)", ErrPermission, detail)
			}
		}
		select {
		case results <- r:
		case <-ctx.Done():
			release(r.object)
		}
	})
	defer handler.Release()
	send(native.shareable, "getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:", true, true, handler)
	select {
	case <-ctx.Done():
		return 0, ctx.Err()
	case result := <-results:
		return result.object, result.err
	}
}

func sources(content objc.ID) []capturedObject {
	displays := send(content, "displays")
	result := make([]capturedObject, 0)
	for i, count := uint(0), objc.Send[uint](displays, sel("count")); i < count; i++ {
		display := send(displays, "objectAtIndex:", i)
		id := objc.Send[uint32](display, sel("displayID"))
		result = append(result, capturedObject{Target{ID: id, Title: fmt.Sprintf("Display %d", i+1), Whole: true}, display})
	}
	windows := send(content, "windows")
	for i, count := uint(0), objc.Send[uint](windows, sel("count")); i < count; i++ {
		window := send(windows, "objectAtIndex:", i)
		if objc.Send[int](window, sel("windowLayer")) != 0 || !yes(window, "isOnScreen") {
			continue
		}
		app := send(window, "owningApplication")
		pid := objc.Send[int32](app, sel("processID"))
		title := strings.TrimSpace(str(send(window, "title")))
		name := strings.TrimSpace(str(send(app, "applicationName")))
		if pid <= 0 || int(pid) == os.Getpid() || (title == "" && name == "") {
			continue
		}
		label := name
		if title != "" && title != name {
			if label != "" {
				label += " — "
			}
			label += title
		}
		result = append(result, capturedObject{Target{ID: objc.Send[uint32](window, sel("windowID")), PID: pid, Title: label}, window})
	}
	return result
}

func Targets(ctx context.Context) ([]Target, error) {
	if err := loadScreen(); err != nil {
		return nil, err
	}
	if !native.preflight() {
		native.request()
		return nil, ErrPermission
	}
	defer pool()()
	content, err := shareable(ctx)
	if err != nil {
		return nil, err
	}
	defer release(content)
	var targets []Target
	for _, object := range sources(content) {
		targets = append(targets, object.target)
	}
	sort.SliceStable(targets, func(i, j int) bool {
		if targets[i].Whole != targets[j].Whole {
			return targets[i].Whole
		}
		return targets[i].Title < targets[j].Title
	})
	return targets, nil
}

type macSource struct {
	target                Target
	filter, configuration objc.ID
	driver                input.Driver
	keys                  map[uint16]bool
	buttons               map[uint8]bool
	x, y                  float64
	width, height         int
}

func Open(ctx context.Context, target Target, control bool) (Source, error) {
	if err := loadScreen(); err != nil {
		return nil, err
	}
	if !native.preflight() {
		return nil, ErrPermission
	}
	defer pool()()
	content, err := shareable(ctx)
	if err != nil {
		return nil, err
	}
	defer release(content)
	var selected objc.ID
	for _, object := range sources(content) {
		if object.target.ID == target.ID && object.target.PID == target.PID && object.target.Whole == target.Whole {
			selected = object.object
			break
		}
	}
	if selected == 0 {
		return nil, ErrClosed
	}
	var driver input.Driver
	if control {
		driver, err = input.New(input.Options{})
		if err != nil {
			return nil, err
		}
	}
	s := &macSource{target: target, driver: driver, keys: map[uint16]bool{}, buttons: map[uint8]bool{}}
	allocated := send(native.filter, "alloc")
	if target.Whole {
		empty := send(objc.ID(objc.GetClass("NSArray")), "array")
		s.filter = send(allocated, "initWithDisplay:excludingWindows:", selected, empty)
	} else {
		s.filter = send(allocated, "initWithDesktopIndependentWindow:", selected)
	}
	s.configuration = send(native.configuration, "new")
	if s.filter == 0 || s.configuration == 0 {
		s.Close()
		return nil, ErrUnavailable
	}
	send(s.configuration, "setShowsCursor:", false)
	send(s.configuration, "setPixelFormat:", uint32(pixelBGRA))
	send(s.configuration, "setIgnoreShadowsSingleWindow:", true)
	send(s.configuration, "setIgnoreGlobalClipSingleWindow:", true)
	send(s.configuration, "setShouldBeOpaque:", true)
	return s, nil
}

func (s *macSource) Bounds() (Bounds, error) {
	defer pool()()
	if !sessionUnlocked() {
		return Bounds{}, ErrHidden
	}
	if s.target.Whole {
		if !native.displayActive(s.target.ID) {
			return Bounds{}, ErrClosed
		}
		r := native.displayBounds(s.target.ID)
		return Bounds{r.Point.X, r.Point.Y, r.Size.Width, r.Size.Height, float64(native.displayPixels(s.target.ID)) / max(1, r.Size.Width)}, nil
	}
	windows := native.windows(8, s.target.ID) // kCGWindowListOptionIncludingWindow
	if windows == 0 {
		return Bounds{}, ErrClosed
	}
	defer native.cfRelease(windows)
	if objc.Send[uint](windows, sel("count")) != 1 {
		return Bounds{}, ErrClosed
	}
	window := send(windows, "objectAtIndex:", uint(0))
	if number(window, "kCGWindowOwnerPID") != int64(s.target.PID) {
		return Bounds{}, ErrClosed
	}
	if !yes(value(window, "kCGWindowIsOnscreen"), "boolValue") {
		return Bounds{}, ErrHidden
	}
	r := windowBounds(window)
	r.Scale = float64(objc.Send[float32](s.filter, sel("pointPixelScale")))
	if !r.valid() {
		return Bounds{}, ErrHidden
	}
	return r, nil
}

func windowBounds(window objc.ID) Bounds {
	r := value(window, "kCGWindowBounds")
	return Bounds{X: decimal(r, "X"), Y: decimal(r, "Y"), Width: decimal(r, "Width"), Height: decimal(r, "Height")}
}

func (s *macSource) Capture(ctx context.Context, width, height int) (capturedFrame, error) {
	defer pool()()
	if width != s.width || height != s.height {
		send(s.configuration, "setWidth:", uint(width))
		send(s.configuration, "setHeight:", uint(height))
		s.width, s.height = width, height
	}
	type result struct {
		sample objc.ID
		err    error
	}
	ready := make(chan result)
	block := objc.NewBlock(func(_ objc.Block, ref, failure objc.ID) {
		r := result{sample: ref}
		if failure != 0 {
			r.err = errors.New(str(send(failure, "localizedDescription")))
		}
		if ref != 0 {
			native.cfRetain(ref)
		}
		select {
		case ready <- r:
		case <-ctx.Done():
			if r.sample != 0 {
				native.cfRelease(r.sample)
			}
		}
	})
	defer block.Release()
	send(native.screenshot, "captureSampleBufferWithFilter:configuration:completionHandler:", s.filter, s.configuration, block)
	select {
	case <-ctx.Done():
		return capturedFrame{}, ctx.Err()
	case r := <-ready:
		if r.err != nil {
			if r.sample != 0 {
				native.cfRelease(r.sample)
			}
			return capturedFrame{}, r.err
		}
		if r.sample == 0 {
			return capturedFrame{}, errors.New("ScreenCaptureKit returned an empty sample")
		}
		pixel := native.imageBuffer(r.sample)
		if pixel == 0 || vt.pixelWidth(pixel) != uint(width) || vt.pixelHeight(pixel) != uint(height) || vt.pixelFormat(pixel) != pixelBGRA {
			native.cfRelease(r.sample)
			return capturedFrame{}, errors.New("ScreenCaptureKit returned unexpected pixels")
		}
		// The retained sample keeps the captured pixel buffer alive through encoding.
		return capturedFrame{pixel: pixel, release: func() { native.cfRelease(r.sample) }}, nil
	}
}

func axAttribute(element objc.ID, name string) objc.ID {
	key := cfString(name)
	defer native.cfRelease(key)
	var result objc.ID
	if native.axGet(element, key, &result) != 0 {
		return 0
	}
	return result
}

func axBounds(window objc.ID) (point, size, bool) {
	if window == 0 {
		return point{}, size{}, false
	}
	p, sz := axAttribute(window, "AXPosition"), axAttribute(window, "AXSize")
	if p != 0 {
		defer native.cfRelease(p)
	}
	if sz != 0 {
		defer native.cfRelease(sz)
	}
	var position point
	var dimensions size
	ok := p != 0 && sz != 0 && native.axRead(p, 1, unsafe.Pointer(&position)) && native.axRead(sz, 2, unsafe.Pointer(&dimensions))
	return position, dimensions, ok
}

func matches(b Bounds, p point, sz size) bool {
	return math.Abs(b.X-p.X) <= 2 && math.Abs(b.Y-p.Y) <= 2 && math.Abs(b.Width-sz.Width) <= 2 && math.Abs(b.Height-sz.Height) <= 2
}

func (s *macSource) selectedAX(b Bounds) objc.ID {
	app := native.axApp(s.target.PID)
	if app == 0 {
		return 0
	}
	defer native.cfRelease(app)
	windows := axAttribute(app, "AXWindows")
	if windows == 0 {
		return 0
	}
	defer native.cfRelease(windows)
	var found objc.ID
	for i, count := uint(0), objc.Send[uint](windows, sel("count")); i < count; i++ {
		w := send(windows, "objectAtIndex:", i)
		if p, z, ok := axBounds(w); ok && matches(b, p, z) {
			if found != 0 {
				return 0 // Ambiguous AX windows at the same coordinates.
			}
			found = w
		}
	}
	return retain(found)
}

func (s *macSource) Activate() {
	if s.driver == nil || s.target.Whole {
		return
	}
	b, err := s.Bounds()
	if err != nil {
		return
	}
	defer pool()()
	w := s.selectedAX(b)
	if w == 0 {
		return
	}
	defer release(w)
	raise := cfString("AXRaise")
	defer native.cfRelease(raise)
	_ = native.axAction(w, raise)
	app := send(objc.ID(objc.GetClass("NSRunningApplication")), "runningApplicationWithProcessIdentifier:", s.target.PID)
	yes(app, "activateWithOptions:", uint(0))
}

func (s *macSource) Resize(width, height int) bool {
	if s.target.Whole || s.driver == nil {
		return false
	}
	b, err := s.Bounds()
	if err != nil {
		return false
	}
	defer pool()()
	w := s.selectedAX(b)
	if w == 0 {
		return false
	}
	defer release(w)
	dimensions := size{float64(width), float64(height)}
	v := native.axValue(2, unsafe.Pointer(&dimensions))
	if v == 0 {
		return false
	}
	defer native.cfRelease(v)
	key := cfString("AXSize")
	defer native.cfRelease(key)
	return native.axSet(w, key, v) == 0
}

func sessionUnlocked() bool {
	session := native.session()
	if session == 0 {
		return false
	}
	defer native.cfRelease(session)
	return !yes(value(session, "CGSSessionScreenIsLocked"), "boolValue") && yes(value(session, "kCGSSessionOnConsoleKey"), "boolValue")
}

func (s *macSource) AllowsInput(b Bounds, e wire.Event) bool {
	if s.driver == nil {
		return false
	}
	defer pool()()
	if !sessionUnlocked() {
		return false
	}
	workspace := send(objc.ID(objc.GetClass("NSWorkspace")), "sharedWorkspace")
	front := send(workspace, "frontmostApplication")
	pid := objc.Send[int32](front, sel("processIdentifier"))
	if pid <= 0 || (!s.target.Whole && pid != s.target.PID) {
		return false
	}
	if !s.target.Whole || e.Type == "key" {
		app := native.axApp(pid)
		if app == 0 {
			return false
		}
		defer native.cfRelease(app)
		window := axAttribute(app, "AXFocusedWindow")
		if window == 0 {
			return false
		}
		defer native.cfRelease(window)
		pos, sz, ok := axBounds(window)
		if !ok || !s.target.Whole && !matches(b, pos, sz) || s.target.Whole && !b.Contains(pos.X+sz.Width/2, pos.Y+sz.Height/2) {
			return false
		}
	}
	if s.target.Whole || e.Type == "key" {
		return true
	}
	x, y := b.X+e.X*max(0, b.Width-1), b.Y+e.Y*max(0, b.Height-1)
	windows := native.windows(1|16, 0) // On-screen windows in front-to-back order, excluding the desktop.
	if windows == 0 {
		return false
	}
	defer native.cfRelease(windows)
	for i, count := uint(0), objc.Send[uint](windows, sel("count")); i < count; i++ {
		w := send(windows, "objectAtIndex:", i)
		if windowBounds(w).Contains(x, y) {
			return uint32(number(w, "kCGWindowNumber")) == s.target.ID
		}
	}
	return false
}

func (s *macSource) Inject(b Bounds, e wire.Event) error {
	if e.Type == "key" {
		if err := s.driver.Inject(e); err != nil {
			return err
		}
	} else {
		s.x, s.y = b.X+e.X*max(0, b.Width-1), b.Y+e.Y*max(0, b.Height-1)
		if err := input.InjectAt(s.driver, e, s.x, s.y); err != nil {
			return err
		}
	}
	switch e.Type {
	case "key":
		if e.Down {
			s.keys[e.Key] = true
		} else {
			delete(s.keys, e.Key)
		}
	case "button":
		if e.Down {
			s.buttons[e.Button] = true
		} else {
			delete(s.buttons, e.Button)
		}
	}
	return nil
}

func (s *macSource) Release() {
	for key := range s.keys {
		_ = s.driver.Inject(wire.Event{Type: "key", Key: key})
	}
	clear(s.keys)
	for button := range s.buttons {
		_ = input.InjectAt(s.driver, wire.Event{Type: "button", Button: button}, s.x, s.y)
	}
	clear(s.buttons)
}

func (s *macSource) Close() {
	s.Release()
	if s.driver != nil {
		_ = s.driver.Close()
	}
	release(s.configuration)
	release(s.filter)
}
