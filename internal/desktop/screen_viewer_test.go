//go:build desktop

package desktop

import (
	"image"
	"image/color"
	"testing"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/test"
	"superflow.local/superflow/internal/windowshare"
)

func TestVideoSurfacePaintsFirstFrameWithoutResizing(t *testing.T) {
	app := test.NewApp()
	defer app.Quit()
	window := app.NewWindow("Test")
	defer window.Close()
	window.Resize(fyne.NewSize(160, 120))
	view := newVideoSurface(window.Canvas(), func(windowshare.Command) {})
	window.SetContent(view)
	window.Show()
	if !view.picture.Visible() {
		t.Fatal("video image is missing from the canvas before the first frame")
	}
	size := window.Canvas().Size()
	pixels := image.NewRGBA(image.Rect(0, 0, 80, 60))
	for y := 0; y < 60; y++ {
		for x := 0; x < 80; x++ {
			pixels.SetRGBA(x, y, color.RGBA{R: 233, G: 154, B: 23, A: 255})
		}
	}
	view.frame = windowshare.Layout{Epoch: 1, Width: 80, Height: 60}
	view.picture.Image = pixels
	view.Refresh()

	capture := window.Canvas().Capture()
	bounds := capture.Bounds()
	r, g, b, _ := capture.At(bounds.Dx()/2, bounds.Dy()/2).RGBA()
	if r>>8 < 200 || g>>8 < 100 || b>>8 > 50 || window.Canvas().Size() != size {
		t.Fatalf("viewer did not paint the first frame at its original size: %v", capture.At(bounds.Dx()/2, bounds.Dy()/2))
	}
}
