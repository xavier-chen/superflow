//go:build desktop

package desktop

import (
	"runtime"

	"fyne.io/fyne/v2"
	fynedesktop "fyne.io/fyne/v2/driver/desktop"
)

func menuBarOnly() bool { return runtime.GOOS == "darwin" }

func (g *gui) closeWindow() {
	if !g.quitting && (menuBarOnly() || g.app.Preferences().BoolWithFallback("close-to-tray", true) && (g.canRecover || g.trayAvailable)) {
		g.window.Hide()
		g.visible.Store(false)
		return
	}
	g.quit()
}

// Fyne creates a native monitor window when the tray starts. Initialize it on
// the startup thread; Linux's notifier backend handles panel restarts itself.
func (g *gui) initializeTray() {
	if trayInfrastructure() && g.tray == nil {
		if tray, ok := g.app.(fynedesktop.App); ok {
			g.tray = tray
			tray.SetSystemTrayIcon(systemTrayIcon())
			tray.SetSystemTrayWindow(g.window)
			installTrayActivation(g.reveal)
			g.window.SetCloseIntercept(g.closeWindow)
			g.lastTray = ""
			g.updateTray()
		}
	}
	g.syncTray(hasTray())
}
func (g *gui) syncTray(available bool) {
	g.trayAvailable = available
	if g.backgroundHint != nil {
		g.backgroundHint.SetText(g.backgroundDescription())
	}
}
func (g *gui) backgroundDescription() string {
	if menuBarOnly() {
		return tr("Sharing continues when you close the window. Open SuperFlow from its menu bar icon.")
	}
	if g.trayAvailable {
		return tr("Sharing continues when you close the window. Use the tray or reopen SuperFlow to return.")
	}
	if g.canRecover {
		return tr("This desktop has no tray. Reopen SuperFlow to return to your running session.")
	}
	return tr("Closing the window exits SuperFlow.")
}
func (g *gui) installShortcuts() {
	modifier := fyne.KeyModifierControl
	if runtime.GOOS == "darwin" {
		modifier = fyne.KeyModifierSuper
	}
	g.window.Canvas().AddShortcut(&fynedesktop.CustomShortcut{KeyName: fyne.KeyQ, Modifier: modifier}, func(fyne.Shortcut) { g.quit() })
	g.window.Canvas().AddShortcut(&fynedesktop.CustomShortcut{KeyName: fyne.KeyComma, Modifier: modifier}, func(fyne.Shortcut) { g.showPage(5) })
}
