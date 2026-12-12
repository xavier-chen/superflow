//go:build linux

package input

import (
	"context"
	"errors"
	"os"
	"strings"
	"unsafe"

	"github.com/ebitengine/purego"
	"golang.org/x/sys/unix"
	"superflow.local/superflow/internal/i18n"
)

const (
	xiRawKeyPress = 13 + iota
	xiRawKeyRelease
	xiRawButtonPress
	xiRawButtonRelease
	xiRawMotion
)

type xiMask struct {
	Device, Length int32
	Mask           *byte
}

type xCookie struct {
	Type      int32
	Serial    uintptr
	Synthetic int32
	Display   uintptr
	Extension int32
	Event     int32
	Cookie    uint32
	Data      unsafe.Pointer
}

type xiRaw struct {
	Type                       int32
	Serial                     uintptr
	Synthetic                  int32
	Display                    uintptr
	Extension, Event           int32
	Time                       uintptr
	Device, Source, Code, Flag int32
	MaskLen                    int32
	Mask                       *byte
	Values, Raw                *float64
}

type xiDevice struct {
	ID         int32
	Name       *byte
	Use        int32
	Attachment int32
	Enabled    int32
	Count      int32
	Classes    uintptr
}

type xCapture struct {
	display     uintptr
	grabDisplay uintptr
	root        uintptr
	opcode      int32
	fd          int32
	virtual     map[int32]bool
	libs        []uintptr

	open          func(string) uintptr
	close         func(uintptr) int32
	defaultRoot   func(uintptr) uintptr
	connection    func(uintptr) int32
	extension     func(uintptr, string, *int32, *int32, *int32) int32
	queryVersion  func(uintptr, *int32, *int32) int32
	queryDevice   func(uintptr, int32, *int32) *xiDevice
	freeDevices   func(*xiDevice)
	selectEvents  func(uintptr, uintptr, *xiMask, int32) int32
	pending       func(uintptr) int32
	next          func(uintptr, *[24]uintptr) int32
	getEvent      func(uintptr, *xCookie) int32
	freeEvent     func(uintptr, *xCookie)
	pointer       func(uintptr, uintptr, *uintptr, *uintptr, *int32, *int32, *int32, *int32, *uint32) int32
	grabPointer   func(uintptr, uintptr, int32, uint32, int32, int32, uintptr, uintptr, uintptr) int32
	grabKeyboard  func(uintptr, uintptr, int32, int32, int32, uintptr) int32
	ungrabPointer func(uintptr, uintptr) int32
	ungrabKeys    func(uintptr, uintptr) int32
	hide, show    func(uintptr, uintptr)
	sync          func(uintptr, int32) int32
}

func openXCapture() (*xCapture, error) {
	c := &xCapture{virtual: map[int32]bool{}}
	bind := func(library string, symbols map[string]any) error {
		lib, err := purego.Dlopen(library, purego.RTLD_NOW|purego.RTLD_LOCAL)
		if err != nil {
			return err
		}
		c.libs = append(c.libs, lib)
		for name, fn := range symbols {
			address, err := purego.Dlsym(lib, name)
			if err != nil {
				return err
			}
			purego.RegisterFunc(fn, address)
		}
		return nil
	}
	err := bind("libX11.so.6", map[string]any{
		"XOpenDisplay": &c.open, "XCloseDisplay": &c.close, "XDefaultRootWindow": &c.defaultRoot,
		"XConnectionNumber": &c.connection, "XQueryExtension": &c.extension, "XPending": &c.pending,
		"XNextEvent": &c.next, "XGetEventData": &c.getEvent, "XFreeEventData": &c.freeEvent,
		"XQueryPointer": &c.pointer, "XGrabPointer": &c.grabPointer, "XGrabKeyboard": &c.grabKeyboard,
		"XUngrabPointer": &c.ungrabPointer, "XUngrabKeyboard": &c.ungrabKeys, "XSync": &c.sync,
	})
	if err == nil {
		err = bind("libXi.so.6", map[string]any{"XIQueryVersion": &c.queryVersion, "XIQueryDevice": &c.queryDevice,
			"XIFreeDeviceInfo": &c.freeDevices, "XISelectEvents": &c.selectEvents})
	}
	if err == nil {
		err = bind("libXfixes.so.3", map[string]any{"XFixesHideCursor": &c.hide, "XFixesShowCursor": &c.show})
	}
	if err == nil {
		c.display = c.open(os.Getenv("DISPLAY"))
		c.grabDisplay = c.open(os.Getenv("DISPLAY"))
		var eventBase, errorBase, fixesOpcode int32
		if c.display == 0 || c.grabDisplay == 0 || c.extension(c.display, "XInputExtension", &c.opcode, &eventBase, &errorBase) == 0 ||
			c.extension(c.grabDisplay, "XFIXES", &fixesOpcode, &eventBase, &errorBase) == 0 {
			err = errors.New(i18n.T("X11 keyboard and mouse capture requires XInput2 and XFixes."))
		}
	}
	if err == nil {
		major, minor := int32(2), int32(1)
		if c.queryVersion(c.display, &major, &minor) != 0 || major < 2 || major == 2 && minor < 1 {
			err = errors.New(i18n.T("X11 keyboard and mouse capture requires XInput2 and XFixes."))
		}
	}
	if err != nil {
		c.shutdown()
		return nil, err
	}
	c.root = c.defaultRoot(c.display)
	c.fd = c.connection(c.display)
	var count int32
	info := c.queryDevice(c.display, 0, &count)
	if info != nil {
		for _, device := range unsafe.Slice(info, count) {
			var name []byte
			for p := unsafe.Pointer(device.Name); p != nil && *(*byte)(p) != 0 && len(name) < 256; p = unsafe.Add(p, 1) {
				name = append(name, *(*byte)(p))
			}
			if strings.Contains(string(name), "XTEST") {
				c.virtual[device.ID] = true
			}
		}
		c.freeDevices(info)
	}
	if len(c.virtual) == 0 {
		c.shutdown()
		return nil, errors.New(i18n.T("Could not distinguish physical X11 input from virtual input."))
	}
	mask := [4]byte{}
	for kind := xiRawKeyPress; kind <= xiRawMotion; kind++ {
		mask[kind/8] |= 1 << (kind % 8)
	}
	if c.selectEvents(c.display, c.root, &xiMask{Device: 1, Length: 4, Mask: &mask[0]}, 1) != 0 {
		c.shutdown()
		return nil, errors.New(i18n.T("Could not start X11 keyboard and mouse capture."))
	}
	c.sync(c.display, 0)
	return c, nil
}

func (c *xCapture) shutdown() {
	if c.grabDisplay != 0 {
		c.close(c.grabDisplay)
	}
	if c.display != 0 {
		c.close(c.display)
	}
	for i := len(c.libs) - 1; i >= 0; i-- {
		_ = purego.Dlclose(c.libs[i])
	}
}

func (c *xCapture) setRemote(remote bool) error {
	if remote {
		const async = 1
		if c.grabPointer(c.grabDisplay, c.root, 0, 0, async, async, 0, 0, 0) != 0 {
			return errors.New("cannot grab the X11 pointer")
		}
		if c.grabKeyboard(c.grabDisplay, c.root, 0, async, async, 0) != 0 {
			c.ungrabPointer(c.grabDisplay, 0)
			c.sync(c.grabDisplay, 0)
			return errors.New("cannot grab the X11 keyboard")
		}
		c.hide(c.grabDisplay, c.root)
	} else {
		c.show(c.grabDisplay, c.root)
		c.ungrabKeys(c.grabDisplay, 0)
		c.ungrabPointer(c.grabDisplay, 0)
	}
	c.sync(c.grabDisplay, 0)
	return nil
}

func (c *xCapture) read(width, height int, remote bool) (Local, bool) {
	// XI2.1 sends raw events to the root on this connection even when a
	// different client owns the grab. Keep the grab's core events separate.
	var event [24]uintptr
	if remote {
		for n := min(c.pending(c.grabDisplay), 64); n > 0; n-- {
			c.next(c.grabDisplay, &event)
		}
	}
	if c.pending(c.display) == 0 {
		return Local{}, false
	}
	c.next(c.display, &event)
	cookie := (*xCookie)(unsafe.Pointer(&event))
	if cookie.Type != 35 || cookie.Extension != c.opcode || c.getEvent(c.display, cookie) == 0 {
		return Local{}, true
	}
	defer c.freeEvent(c.display, cookie)
	raw := (*xiRaw)(cookie.Data)
	if raw == nil || raw.Source == 0 || c.virtual[raw.Source] {
		return Local{}, true
	}
	var l Local
	switch raw.Event {
	case xiRawKeyPress, xiRawKeyRelease:
		if key, ok := linuxHID[uint16(raw.Code-8)]; ok {
			l.Type, l.Key, l.Down = "key", key, raw.Event == xiRawKeyPress
		}
	case xiRawButtonPress, xiRawButtonRelease:
		if raw.Code >= 4 && raw.Code <= 7 {
			if raw.Event == xiRawButtonPress {
				l.Type = "scroll"
				switch raw.Code {
				case 4:
					l.DY = 1
				case 5:
					l.DY = -1
				case 6:
					l.DX = -1
				case 7:
					l.DX = 1
				}
			}
			break
		}
		for i, button := range [...]int32{1, 3, 2, 8, 9} {
			if button == raw.Code {
				l.Type, l.Button, l.Down = "button", uint8(i+1), raw.Event == xiRawButtonPress
			}
		}
	case xiRawMotion:
		if raw.Mask == nil || raw.Values == nil || raw.MaskLen < 1 {
			break
		}
		if *raw.Mask&1 != 0 {
			l.DeltaX = *raw.Values / float64(width)
		}
		if *raw.Mask&2 != 0 {
			offset := uintptr(*raw.Mask & 1)
			l.DeltaY = *(*float64)(unsafe.Add(unsafe.Pointer(raw.Values), offset*8)) / float64(height)
		}
		if l.DeltaX == 0 && l.DeltaY == 0 {
			break
		}
		l.Type = "move"
		if !remote {
			var root, child uintptr
			var x, y, wx, wy int32
			var buttons uint32
			if c.pointer(c.display, c.root, &root, &child, &x, &y, &wx, &wy, &buttons) == 0 {
				return Local{}, true
			}
			l.X, l.Y = float64(x)/float64(width-1), float64(y)/float64(height-1)
		}
	}
	return l, true
}

func (d *linuxDriver) captureX11(ctx context.Context, fn func(Local) bool) error {
	x, err := openXCapture()
	if err != nil {
		return err
	}
	d.grabMu.Lock()
	d.xCapture = x
	d.grabMu.Unlock()
	defer func() {
		d.grabMu.Lock()
		defer d.grabMu.Unlock()
		d.xCapture = nil
		d.remote.Store(false)
		x.shutdown()
	}()
	poll := []unix.PollFd{{Fd: x.fd, Events: unix.POLLIN}}
	for ctx.Err() == nil {
		d.grabMu.Lock()
		event, more := x.read(d.w, d.h, d.remote.Load())
		d.grabMu.Unlock()
		if more {
			if event.Type != "" {
				fn(event)
			}
			continue
		}
		if _, err := unix.Poll(poll, 20); err != nil && err != unix.EINTR {
			return err
		}
		if poll[0].Revents&(unix.POLLHUP|unix.POLLERR|unix.POLLNVAL) != 0 {
			return errors.New("X11 input connection closed")
		}
	}
	return nil
}
