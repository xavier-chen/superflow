//go:build desktop

package desktop

import (
	"context"
	"image/png"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"fyne.io/fyne/v2"
	"fyne.io/fyne/v2/test"
	"superflow.local/superflow/internal/audio"
	"superflow.local/superflow/internal/config"
	"superflow.local/superflow/internal/control"
	"superflow.local/superflow/internal/i18n"
)

type captureTheme struct {
	superTheme
	font fyne.Resource
}

func (t captureTheme) Font(style fyne.TextStyle) fyne.Resource {
	if t.font != nil {
		return t.font
	}
	return t.superTheme.Font(style)
}
func testGUI(t *testing.T, configured bool) *gui {
	t.Helper()
	ctx, cancel := context.WithCancel(context.Background())
	t.Cleanup(cancel)
	path := filepath.Join(t.TempDir(), "v2.json")
	if configured {
		c, err := config.New("hub", "本机")
		if err != nil {
			t.Fatal(err)
		}
		c.Input = false
		c.Listen = "127.0.0.1:0"
		c.Screens = append(c.Screens, config.Screen{Name: "Linux 工作站", X: 1})
		if err = config.Save(path, c); err != nil {
			t.Fatal(err)
		}
	}
	s, err := control.New(ctx, path)
	if err != nil {
		t.Fatal(err)
	}
	a := test.NewApp()
	t.Cleanup(a.Quit)
	var font fyne.Resource
	if path := os.Getenv("SUPERFLOW_TEST_FONT"); path != "" {
		font, _ = fyne.LoadResourceFromPath(path)
	}
	a.Settings().SetTheme(captureTheme{superTheme{}, font})
	g := newGUI(ctx, cancel, a, s)
	g.audioLoaded = true
	g.audioDevices = []audio.Device{{Kind: "playback", ID: "out", Name: "系统输出"}, {Kind: "capture", ID: "mic", Name: "物理麦克风"}, {Kind: "playback", ID: "virtual", Name: "虚拟音频输入"}}
	g.window.Resize(fyne.NewSize(1120, 850))
	g.window.Show()
	t.Cleanup(g.window.Close)
	return g
}
func TestRenderDesktopPages(t *testing.T) {
	g := testGUI(t, true)
	dir := os.Getenv("SUPERFLOW_SCREENSHOTS")
	for i, name := range []string{"overview", "devices", "audio", "input", "layout", "settings"} {
		g.showPage(i)
		size := g.window.Canvas().Size()
		if size.Width < 900 || size.Height < 600 {
			t.Fatal("unexpected page canvas", size)
		}
		if dir != "" {
			if err := os.MkdirAll(dir, 0755); err != nil {
				t.Fatal(err)
			}
			file, err := os.Create(filepath.Join(dir, name+".png"))
			if err != nil {
				t.Fatal(err)
			}
			err = png.Encode(file, g.window.Canvas().Capture())
			file.Close()
			if err != nil {
				t.Fatal(err)
			}
		}
	}
}

func TestChangeLanguageKeepsSharingAndDeviceIdentity(t *testing.T) {
	g := testGUI(t, true)
	if err := g.service.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = g.service.Stop(context.Background()) })
	deadline := time.Now().Add(3 * time.Second)
	listener := g.service.Snapshot()
	for listener.State != "listening" && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
		listener = g.service.Snapshot()
	}
	if listener.State != "listening" || listener.ListenAddress == "" {
		t.Fatalf("could not start test sharing: %s %s", listener.State, listener.LastError)
	}
	configID := g.service.Config().ID
	g.showPage(5)
	for _, choice := range []struct {
		language, option, settings, quit string
	}{
		{i18n.Chinese, "简体中文", "设置", "退出 SuperFlow"},
		{i18n.English, "English", "Settings", "Quit SuperFlow"},
	} {
		g.languagePicker(nil).SetSelected(choice.option)
		if got := g.app.Preferences().String(languagePreference); got != choice.language {
			t.Fatalf("language preference = %q, want %q", got, choice.language)
		}
		if g.page != 5 || len(g.nav) != 6 || g.nav[5].Text != choice.settings || tr("Quit SuperFlow") != choice.quit {
			t.Fatalf("interface did not refresh for %s", choice.language)
		}
		snapshot := g.service.Snapshot()
		if g.service.Config().ID != configID || snapshot.State != "listening" || snapshot.ListenAddress != listener.ListenAddress {
			t.Fatalf("switching to %s interrupted the service or changed the device identity", choice.language)
		}
	}
}
func TestDragLayoutDoesNotOverwriteOrOverlap(t *testing.T) {
	a := test.NewApp()
	defer a.Quit()
	screens := []config.Screen{{Name: "本机"}, {Name: "node", X: 1}}
	changed := 0
	board := newScreenBoard(screens, "本机", func() { changed++ })
	w := a.NewWindow("layout")
	w.SetContent(board)
	w.Resize(fyne.NewSize(760, 400))
	w.Show()
	defer w.Close()
	_ = test.WidgetRenderer(board)
	board.Refresh()
	first := board.tiles[0]
	first.Move(fyne.NewPos(board.origin.X+board.step.Width, board.origin.Y))
	first.DragEnd()
	if changed != 0 || board.screens[0].X != 0 {
		t.Fatal("overlapping layout accepted")
	}
	first.Move(fyne.NewPos(board.origin.X-board.step.Width, board.origin.Y))
	first.DragEnd()
	if changed != 1 || board.screens[0].X != -1 {
		t.Fatal("drag did not snap")
	}
	if screens[0].X != 0 {
		t.Fatal("unsaved drag mutated live config")
	}
}
func TestRouteKeepsCustomCommandAndRejectsMissingVirtualDevice(t *testing.T) {
	g := testGUI(t, true)
	args := []string{"custom-audio-tool", "--device", "existing"}
	editor, _ := g.route("音频", "", args, true, false)
	got, err := editor.command()
	if err != nil || len(got) != len(args) || got[0] != args[0] {
		t.Fatal("custom command lost", got, err)
	}
	virtual, _ := g.route("远端麦克风", "", nil, false, true)
	virtual.on.Checked = true
	if _, err = virtual.command(); err == nil {
		t.Fatal("remote microphone silently routed to default speaker")
	}
}

func TestTelemetryRefreshKeepsWorkspaceObjects(t *testing.T) {
	g := testGUI(t, true)
	original := g.workspace.Objects[0]
	g.refresh()
	if g.workspace.Objects[0] != original {
		t.Fatal("idle telemetry rebuilt device map")
	}
	g.status.Target = "Linux 工作站"
	g.refresh()
	if g.workspace.Objects[0] == original {
		t.Fatal("device focus did not update device map")
	}
}
func TestRenderConnectionFlows(t *testing.T) {
	for _, name := range []string{"welcome", "join", "invite"} {
		t.Run(name, func(t *testing.T) {
			g := testGUI(t, name == "invite")
			switch name {
			case "welcome":
				g.setup()
			case "join":
				g.joinWorkspace()
			case "invite":
				g.addDevice()
			}
			dir := os.Getenv("SUPERFLOW_SCREENSHOTS")
			if dir == "" {
				return
			}
			if err := os.MkdirAll(dir, 0755); err != nil {
				t.Fatal(err)
			}
			file, err := os.Create(filepath.Join(dir, name+".png"))
			if err != nil {
				t.Fatal(err)
			}
			defer file.Close()
			if err = png.Encode(file, g.window.Canvas().Capture()); err != nil {
				t.Fatal(err)
			}
		})
	}
}

func TestToggleCanBeOperatedWithKeyboard(t *testing.T) {
	g := testGUI(t, true)
	toggle := newToggle(false)
	changed := 0
	toggle.OnChanged = func(bool) { changed++ }
	g.window.SetContent(toggle)
	g.window.Canvas().Focus(toggle)
	toggle.TypedKey(&fyne.KeyEvent{Name: fyne.KeySpace})
	if !toggle.Checked || changed != 1 {
		t.Fatal("space did not activate a sharing switch")
	}
	toggle.TypedKey(&fyne.KeyEvent{Name: fyne.KeyReturn})
	if toggle.Checked || changed != 2 {
		t.Fatal("return did not activate a sharing switch")
	}
}
func TestDiagnosticsExcludePairingAndClipboardContent(t *testing.T) {
	g := testGUI(t, true)
	summary := g.diagnosticSummary()
	for _, value := range []string{g.config.Secret, g.config.PrivateKey, g.config.Certificate, g.config.Pin} {
		if value != "" && strings.Contains(summary, value) {
			t.Fatal("diagnostics exposed pairing material")
		}
	}
}

func TestWorkspaceFitsDeviceCardsWithoutScrolling(t *testing.T) {
	g := testGUI(t, true)
	g.status.Screens = []config.Screen{
		{Name: g.config.Name}, {Name: "Linux", X: 1}, {Name: "Mac", X: 1, Y: 1},
	}
	g.refresh()
	board, ok := g.workspace.Objects[0].(*screenBoard)
	if !ok {
		t.Fatal("the overview embeds the device board in a scroll view")
	}
	renderer := test.WidgetRenderer(board)
	wide := fyne.NewSize(720, 244)
	board.Resize(wide)
	renderer.Layout(wide)
	if board.tiles[1].Position().X <= board.tiles[0].Position().X ||
		board.tiles[2].Position().Y <= board.tiles[1].Position().Y {
		t.Fatal("the overview lost the configured screen arrangement")
	}
	before := board.tiles[0].Size()
	for _, size := range []fyne.Size{{Width: 360, Height: 126}, {Width: 530, Height: 208}, wide} {
		board.Resize(size)
		renderer.Layout(size)
		for _, tile := range board.tiles {
			p, s := tile.Position(), tile.Size()
			if p.X < 0 || p.Y < 0 || p.X+s.Width > size.Width || p.Y+s.Height > size.Height {
				t.Fatalf("device %q extends outside %v: position %v, size %v", tile.name, size, p, s)
			}
		}
		if size != wide && board.tiles[0].Size() == before && size.Width < 500 {
			t.Fatal("cards did not adapt to a smaller window")
		}
	}
}

func TestMacWindowCloseKeepsSharingAndIgnoresForegroundActivation(t *testing.T) {
	if !menuBarOnly() {
		t.Skip("macOS menu-bar behavior")
	}
	g := testGUI(t, true)
	g.app.Preferences().SetBool("close-to-tray", false)
	g.closeWindow()
	g.activated()
	if g.visible.Load() || g.quitting {
		t.Fatal("closing should hide the menu-bar window until it is opened from the menu bar")
	}
}
