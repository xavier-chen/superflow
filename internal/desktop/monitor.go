//go:build desktop

package desktop

import (
	"image/color"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/canvas"
	"fyne.io/fyne/v2/theme"
	"fyne.io/fyne/v2/widget"
)

type monitorRenderer struct {
	frame, iconBackground *canvas.Rectangle
	icon                  *widget.Icon
	status                *canvas.Circle
	name, detail          *widget.Label
	objects               []fyne.CanvasObject
}

func newMonitorRenderer(tile *deviceTile) *monitorRenderer {
	r := &monitorRenderer{
		frame: canvas.NewRectangle(panelColor), iconBackground: canvas.NewRectangle(sidebarColor),
		icon: widget.NewIcon(tile.icon), status: canvas.NewCircle(lineColor),
		name:   widget.NewLabelWithStyle(tile.name, fyne.TextAlignLeading, fyne.TextStyle{Bold: true}),
		detail: widget.NewLabel(tile.detail),
	}
	r.frame.CornerRadius = 8
	r.frame.StrokeColor = lineColor
	r.frame.StrokeWidth = 1
	r.iconBackground.CornerRadius = 8
	r.name.Truncation = fyne.TextTruncateEllipsis
	r.detail.Truncation = fyne.TextTruncateEllipsis
	r.detail.SizeName = theme.SizeNameCaptionText
	r.detail.Importance = widget.LowImportance
	if tile.connected {
		r.status.FillColor = successColor
	}
	if tile.active {
		r.frame.FillColor = color.NRGBA{R: 236, G: 243, B: 239, A: 255}
		r.frame.StrokeColor = successColor
		r.iconBackground.FillColor = color.NRGBA{R: 219, G: 233, B: 224, A: 255}
	}
	r.objects = []fyne.CanvasObject{r.frame, r.iconBackground, r.icon, r.name, r.status, r.detail}
	return r
}

func (r *monitorRenderer) Layout(size fyne.Size) {
	r.frame.Resize(size)
	start := float32(8)
	if size.Width >= 148 && size.Height >= 60 {
		y := (size.Height - 36) / 2
		r.iconBackground.Show()
		r.iconBackground.Move(fyne.NewPos(12, y))
		r.iconBackground.Resize(fyne.NewSquareSize(36))
		r.icon.Show()
		r.icon.Move(fyne.NewPos(21, y+9))
		r.icon.Resize(fyne.NewSquareSize(18))
		start = 52
	} else {
		r.iconBackground.Hide()
		r.icon.Hide()
	}
	if size.Height >= 52 {
		r.name.Move(fyne.NewPos(start, size.Height/2-24))
		r.name.Resize(fyne.NewSize(max(1, size.Width-start-8), 24))
		r.status.Show()
		r.status.Move(fyne.NewPos(start+7, size.Height/2+8))
		r.status.Resize(fyne.NewSquareSize(5))
		r.detail.Show()
		r.detail.Move(fyne.NewPos(start+11, size.Height/2))
		r.detail.Resize(fyne.NewSize(max(1, size.Width-start-18), 21))
	} else {
		r.name.Move(fyne.NewPos(start, (size.Height-23)/2))
		r.name.Resize(fyne.NewSize(max(1, size.Width-start-8), 23))
		r.status.Hide()
		r.detail.Hide()
	}
}

func (r *monitorRenderer) MinSize() fyne.Size           { return fyne.NewSize(108, 44) }
func (r *monitorRenderer) Objects() []fyne.CanvasObject { return r.objects }
func (r *monitorRenderer) Destroy()                     {}
func (r *monitorRenderer) Refresh() {
	for _, object := range r.objects {
		object.Refresh()
	}
}
