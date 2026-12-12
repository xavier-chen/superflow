//go:build desktop

package desktop

import (
	"math"
	"sort"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/theme"
	"fyne.io/fyne/v2/widget"
	"superflow.local/superflow/internal/config"
)

type screenBoard struct {
	widget.BaseWidget
	screens  []config.Screen
	local    string
	origin   fyne.Position
	step     fyne.Size
	dragging bool
	changed  func()
	tiles    []*dragScreen
	readOnly bool
	focus    string
	details  map[string]string
	online   map[string]bool
	onTap    func(string)
}

func newScreenBoard(screens []config.Screen, local string, changed func()) *screenBoard {
	b := &screenBoard{screens: append([]config.Screen(nil), screens...), local: local, changed: changed}
	b.ExtendBaseWidget(b)
	return b
}
func (b *screenBoard) CreateRenderer() fyne.WidgetRenderer {
	r := &boardRenderer{board: b}
	b.tiles = nil
	for i, screen := range b.screens {
		detail := tr("Drag to arrange")
		if screen.Name == b.local {
			detail = tr("This computer · Drag to arrange")
		}
		base := &deviceTile{name: screen.Name, detail: detail, icon: theme.ComputerIcon(), active: screen.Name == b.local, connected: b.online[screen.Name]}
		if b.readOnly {
			base.detail = b.details[screen.Name]
			base.active = screen.Name == b.focus
			if b.onTap != nil {
				base.tap = func() { b.onTap(screen.Name) }
			}
		}
		tile := &dragScreen{deviceTile: base, board: b, index: i}
		tile.ExtendBaseWidget(tile)
		b.tiles = append(b.tiles, tile)
		r.objects = append(r.objects, tile)
	}
	return r
}
func (b *screenBoard) bounds() (int, int, int, int) {
	if len(b.screens) == 0 {
		return 0, 0, 0, 0
	}
	minX, maxX, minY, maxY := b.screens[0].X, b.screens[0].X, b.screens[0].Y, b.screens[0].Y
	for _, s := range b.screens {
		minX = min(minX, s.X)
		maxX = max(maxX, s.X)
		minY = min(minY, s.Y)
		maxY = max(maxY, s.Y)
	}
	return minX, maxX, minY, maxY
}

type boardRenderer struct {
	board   *screenBoard
	objects []fyne.CanvasObject
}

func (r *boardRenderer) Layout(size fyne.Size) {
	board := r.board
	if board.dragging || len(board.tiles) == 0 {
		return
	}
	minX, maxX, minY, maxY := board.bounds()
	cols := float32(float64(maxX)-float64(minX)) + 1
	rows := float32(float64(maxY)-float64(minY)) + 1
	width, height := max(1, size.Width-24), max(1, size.Height-16)
	if board.readOnly && (width/cols < 125 || height/rows < 60) {
		r.layoutCompact(width, height, size)
		return
	}
	// The editor leaves room to drag a screen beyond the occupied grid.
	padding := float32(0)
	if !board.readOnly {
		padding = 2
	}
	step := fyne.NewSize(min(258, width/(cols+padding)), min(112, height/(rows+padding)))
	tileSize := fittedTileSize(step)
	x := (size.Width - (cols-1)*step.Width - tileSize.Width) / 2
	y := (size.Height - (rows-1)*step.Height - tileSize.Height) / 2
	board.origin = fyne.NewPos(x-float32(minX)*step.Width, y-float32(minY)*step.Height)
	board.step = step
	for i, tile := range board.tiles {
		screen := board.screens[i]
		tile.Resize(tileSize)
		tile.Move(fyne.NewPos(
			x+float32(float64(screen.X)-float64(minX))*step.Width,
			y+float32(float64(screen.Y)-float64(minY))*step.Height))
	}
}

func (r *boardRenderer) layoutCompact(width, height float32, size fyne.Size) {
	screens := r.board.screens
	order := make([]int, len(screens))
	for i := range order {
		order[i] = i
	}
	sort.Slice(order, func(i, j int) bool {
		a, b := screens[order[i]], screens[order[j]]
		if a.Y == b.Y {
			return a.X < b.X
		}
		return a.Y < b.Y
	})
	cols := min(len(order), max(1, int(width/135)))
	rows := (len(order) + cols - 1) / cols
	step := fyne.NewSize(min(258, width/float32(cols)), min(112, height/float32(rows)))
	tileSize := fittedTileSize(step)
	y := (size.Height - float32(rows-1)*step.Height - tileSize.Height) / 2
	for index, id := range order {
		tile := r.board.tiles[id]
		row, col := index/cols, index%cols
		count := min(cols, len(order)-row*cols)
		x := (size.Width - float32(count-1)*step.Width - tileSize.Width) / 2
		tile.Resize(tileSize)
		tile.Move(fyne.NewPos(x+float32(col)*step.Width, y+float32(row)*step.Height))
	}
}

func fittedTileSize(step fyne.Size) fyne.Size {
	return fyne.NewSize(step.Width-min(12, step.Width/5), min(88, step.Height-min(12, step.Height/5)))
}

func (r *boardRenderer) MinSize() fyne.Size {
	if r.board.readOnly {
		return fyne.NewSize(300, 122)
	}
	return fyne.NewSize(350, 290)
}
func (r *boardRenderer) Refresh() {
	r.Layout(r.board.Size())
	for _, t := range r.board.tiles {
		t.Refresh()
	}
}
func (r *boardRenderer) Objects() []fyne.CanvasObject { return r.objects }
func (r *boardRenderer) Destroy()                     {}

type dragScreen struct {
	*deviceTile
	board *screenBoard
	index int
}

func (t *dragScreen) Dragged(event *fyne.DragEvent) {
	if t.board.readOnly {
		return
	}
	t.board.dragging = true
	t.Move(t.Position().Add(event.Dragged))
}
func (t *dragScreen) DragEnd() {
	b := t.board
	if b.readOnly {
		return
	}
	x := int(math.Round(float64((t.Position().X - b.origin.X) / b.step.Width)))
	y := int(math.Round(float64((t.Position().Y - b.origin.Y) / b.step.Height)))
	x = max(-16, min(16, x))
	y = max(-16, min(16, y))
	occupied := false
	for i, s := range b.screens {
		if i != t.index && s.X == x && s.Y == y {
			occupied = true
		}
	}
	if !occupied && (b.screens[t.index].X != x || b.screens[t.index].Y != y) {
		b.screens[t.index].X = x
		b.screens[t.index].Y = y
		if b.changed != nil {
			b.changed()
		}
	}
	b.dragging = false
	b.Refresh()
}

var _ fyne.Draggable = (*dragScreen)(nil)
