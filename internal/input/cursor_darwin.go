//go:build darwin

package input

import "github.com/ebitengine/purego"

type macCursor struct {
	display    uint32
	remote     bool
	hidden     bool
	background bool
}

// The WindowServer setting used by Deskflow allows cursor changes even while
// another application is active. It is optional and only affects our connection.
func loadBackgroundCursor(cg, cf uintptr, api *macAPI) func(bool) bool {
	connectionSymbol, err := purego.Dlsym(cg, "_CGSDefaultConnection")
	if err != nil {
		return nil
	}
	propertySymbol, err := purego.Dlsym(cg, "CGSSetConnectionProperty")
	if err != nil {
		return nil
	}
	var connection func() int32
	var setProperty func(int32, int32, uintptr, uintptr) int32
	var dataCreate func(uintptr, *byte, int) uintptr
	var plistCreate func(uintptr, uintptr, uint64, uintptr, uintptr) uintptr
	purego.RegisterFunc(&connection, connectionSymbol)
	purego.RegisterFunc(&setProperty, propertySymbol)
	purego.RegisterLibFunc(&dataCreate, cf, "CFDataCreate")
	purego.RegisterLibFunc(&plistCreate, cf, "CFPropertyListCreateWithData")

	return func(enabled bool) bool {
		id := connection()
		if id <= 0 {
			return false
		}
		key := api.stringCreate(0, "SetsCursorInBackground", 0x08000100) // UTF-8
		if key == 0 {
			return false
		}
		defer api.release(key)

		// Obtain a native CFBoolean through Core Foundation.
		plist := []byte(`<plist version="1.0"><false/></plist>`)
		if enabled {
			plist = []byte(`<plist version="1.0"><true/></plist>`)
		}
		data := dataCreate(0, &plist[0], len(plist))
		if data == 0 {
			return false
		}
		defer api.release(data)
		value := plistCreate(0, data, 0, 0, 0)
		if value == 0 {
			return false
		}
		defer api.release(value)
		return setProperty(id, id, key, value) == 0
	}
}

func (c *macCursor) update(api *macAPI, remote, entered bool) {
	wasRemote := c.remote
	c.remote = remote
	if !remote {
		c.restore(api, wasRemote || entered)
		return
	}
	if wasRemote || c.hidden {
		return
	}
	c.enableBackground(api)
	c.display = api.mainDisplay()
	c.hidden = api.hideCursor(c.display) == 0
}

func (c *macCursor) enableBackground(api *macAPI) {
	if !c.background && api.backgroundCursor != nil {
		c.background = api.backgroundCursor(true)
	}
}

func (c *macCursor) restore(api *macAPI, entered bool) {
	if c.hidden || entered {
		c.enableBackground(api)
		display := c.display
		if !c.hidden {
			display = api.mainDisplay()
		}
		shown := api.showCursor(display) == 0
		c.hidden = c.hidden && !shown
		if entered || shown {
			// Like Deskflow, also re-associate the pointer. On entry the
			// system can keep the pointer hidden even after ShowCursor.
			api.associateCursor(true)
		}
	}
	if c.background && !c.hidden {
		c.background = !api.backgroundCursor(false)
	}
}
