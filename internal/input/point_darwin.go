//go:build darwin && desktop && !ci

package input

import "superflow.local/superflow/internal/wire"

// InjectAt posts a pointer event in Core Graphics desktop coordinates.
func InjectAt(driver Driver, e wire.Event, x, y float64) error {
	return driver.(*nativeDriver).injectEvent(e, &cgPoint{x, y})
}
