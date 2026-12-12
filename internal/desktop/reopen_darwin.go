//go:build desktop && darwin && !ci

package desktop

import (
	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/driver"
	"github.com/ebitengine/purego/objc"
	"github.com/go-gl/glfw/v3.4/glfw"
)

func prepareNativeProcess() {
	// GLFW normally promotes even an LSUIElement app into the Dock.
	glfw.InitHint(glfw.CocoaMenubar, glfw.False)
}

func configureNativeApp(window fyne.Window) {
	app := objc.ID(objc.GetClass("NSApplication")).Send(objc.RegisterName("sharedApplication"))
	const accessory = 1
	app.Send(objc.RegisterName("setActivationPolicy:"), accessory)
	if delegate := app.Send(objc.RegisterName("delegate")); delegate != 0 {
		delegate.Class().AddMethod(objc.RegisterName("applicationShouldHandleReopen:hasVisibleWindows:"),
			objc.NewIMP(func(_ objc.ID, _ objc.SEL, _ objc.ID, _ bool) bool { return false }), "c@:@c")
	}
	configureMenuBarWindow(window)
}

func configureMenuBarWindow(window fyne.Window) {
	native, ok := window.(driver.NativeWindow)
	if !ok {
		return
	}
	native.RunNative(func(value any) {
		context, ok := value.(driver.MacWindowContext)
		if !ok || context.NSWindow == 0 {
			return
		}
		// The yellow minimize button would otherwise leave a window in the Dock.
		const miniaturizable = 1 << 2
		win := objc.ID(context.NSWindow)
		style := objc.Send[uint](win, objc.RegisterName("styleMask"))
		if style&miniaturizable != 0 {
			win.Send(objc.RegisterName("setStyleMask:"), style&^miniaturizable)
		}
	})
}

func revealNative(window fyne.Window) {
	configureMenuBarWindow(window)
	app := objc.ID(objc.GetClass("NSApplication")).Send(objc.RegisterName("sharedApplication"))
	app.Send(objc.RegisterName("activate"))
}
