//go:build desktop && (!darwin || ci)

package desktop

import "fyne.io/fyne/v2"

func configureNativeApp(fyne.Window) {}
