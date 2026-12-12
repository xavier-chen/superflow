package interop

import (
	"bytes"
	"context"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/godbus/dbus/v5"
	"github.com/godbus/dbus/v5/prop"
	"github.com/jezek/xgb"
	"github.com/jezek/xgb/xproto"
	"superflow.local/superflow/internal/config"
)

type registeredTray struct {
	destination string
	path        dbus.ObjectPath
}

type rustTrayWatcher struct {
	registered chan registeredTray
}

func (watcher rustTrayWatcher) RegisterStatusNotifierItem(service string, sender dbus.Sender) *dbus.Error {
	item := registeredTray{destination: service, path: "/StatusNotifierItem"}
	if strings.HasPrefix(service, "/") {
		item.destination = string(sender)
		item.path = dbus.ObjectPath(service)
	}
	select {
	case watcher.registered <- item:
	default:
	}
	return nil
}

func TestRustDesktopReopensFromTray(t *testing.T) {
	rustDesktopReopens(t, true)
}

func TestRustDesktopReopensWithoutTray(t *testing.T) {
	rustDesktopReopens(t, false)
}

func rustDesktopReopens(t *testing.T, withTray bool) {
	t.Helper()
	binary := os.Getenv("SUPERFLOW_RUST_BINARY")
	if binary == "" || os.Getenv("SUPERFLOW_RUST_DESKTOP_X11") != "1" {
		t.Skip("requires the Rust desktop feature and an isolated X11 and D-Bus session")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 18*time.Second)
	defer cancel()
	var bus *dbus.Conn
	watcher := rustTrayWatcher{registered: make(chan registeredTray, 1)}
	if withTray {
		var err error
		bus, err = dbus.ConnectSessionBus()
		if err != nil {
			t.Fatal(err)
		}
		defer bus.Close()
		const service = "org.kde.StatusNotifierWatcher"
		const watcherPath = dbus.ObjectPath("/StatusNotifierWatcher")
		if err := bus.Export(watcher, watcherPath, service); err != nil {
			t.Fatal(err)
		}
		_, err = prop.Export(bus, watcherPath, map[string]map[string]*prop.Prop{service: {
			"IsStatusNotifierHostRegistered": {Value: true},
			"RegisteredStatusNotifierItems":  {Value: []string{}},
			"ProtocolVersion":                {Value: int32(0)},
		}})
		if err != nil {
			t.Fatal(err)
		}
		if reply, err := bus.RequestName(service, dbus.NameFlagDoNotQueue); err != nil || reply != dbus.RequestNameReplyPrimaryOwner {
			t.Fatal("the tray test requires a separate session bus")
		}
	}

	hub, err := config.New("hub", "Rust desktop fixture")
	if err != nil {
		t.Fatal(err)
	}
	hub.Input = false
	hub.Listen = "127.0.0.1:0"
	path := filepath.Join(t.TempDir(), "v2.json")
	if err := config.Save(path, hub); err != nil {
		t.Fatal(err)
	}
	app := exec.CommandContext(ctx, binary, "ui", "--config", path)
	if !withTray {
		app.Env = append(os.Environ(), "DBUS_SESSION_BUS_ADDRESS=unix:path="+filepath.Join(t.TempDir(), "no-session-bus"))
	}
	var logs bytes.Buffer
	app.Stderr = &logs
	if err := app.Start(); err != nil {
		t.Fatal(err)
	}
	defer app.Process.Kill()
	exited := make(chan error, 1)
	go func() { exited <- app.Wait() }()

	var tray registeredTray
	if withTray {
		select {
		case tray = <-watcher.registered:
		case err := <-exited:
			t.Fatalf("Rust desktop exited during tray registration: %v %s", err, logs.String())
		case <-ctx.Done():
			t.Fatal("Rust did not register a tray item")
		}
		var icon dbus.Variant
		if err := bus.Object(tray.destination, tray.path).CallWithContext(ctx,
			"org.freedesktop.DBus.Properties.Get", 0, "org.kde.StatusNotifierItem", "IconPixmap").Store(&icon); err != nil {
			t.Fatal(err)
		}
	}

	display, err := xgb.NewConn()
	if err != nil {
		t.Fatal(err)
	}
	defer display.Close()
	root := xproto.Setup(display).DefaultScreen(display).Root
	var window xproto.Window
	waitVisible := func(want bool) {
		t.Helper()
		tick := time.NewTicker(25 * time.Millisecond)
		defer tick.Stop()
		for {
			select {
			case <-ctx.Done():
				t.Fatalf("Rust workspace did not reach visible=%t", want)
			case err := <-exited:
				t.Fatalf("Rust desktop stopped before visible=%t: %v %s", want, err, logs.String())
			case <-tick.C:
				if window == 0 {
					tree, err := xproto.QueryTree(display, root).Reply()
					if err != nil {
						t.Fatal(err)
					}
					for _, child := range tree.Children {
						property, err := xproto.GetProperty(display, false, child, xproto.AtomWmName, xproto.GetPropertyTypeAny, 0, 128).Reply()
						if err == nil && string(property.Value) == "SuperFlow" {
							window = child
							break
						}
					}
				}
				if window != 0 {
					attrs, err := xproto.GetWindowAttributes(display, window).Reply()
					if err == nil && (attrs.MapState == xproto.MapStateViewable) == want {
						return
					}
				}
			}
		}
	}
	waitVisible(true)
	atom := func(name string) xproto.Atom {
		t.Helper()
		reply, err := xproto.InternAtom(display, false, uint16(len(name)), name).Reply()
		if err != nil {
			t.Fatal(err)
		}
		return reply.Atom
	}
	protocol := xproto.ClientMessageEvent{
		Format: 32, Window: window, Type: atom("WM_PROTOCOLS"),
		Data: xproto.ClientMessageDataUnionData32New([]uint32{uint32(atom("WM_DELETE_WINDOW")), 0, 0, 0, 0}),
	}
	if err := xproto.SendEventChecked(display, false, window, 0, string(protocol.Bytes())).Check(); err != nil {
		t.Fatal(err)
	}
	waitVisible(false)
	second := exec.CommandContext(ctx, binary, "ui", "--config", path)
	if withTray {
		if output, err := second.CombinedOutput(); err == nil || !bytes.Contains(output, []byte("Open it from the tray.")) {
			t.Fatalf("a second launch did not defer to the tray: %v %s", err, output)
		}
		if err := bus.Object(tray.destination, tray.path).CallWithContext(ctx,
			"org.kde.StatusNotifierItem.Activate", 0, int32(0), int32(0)).Err; err != nil {
			t.Fatal(err)
		}
	} else if output, err := second.CombinedOutput(); err != nil {
		t.Fatalf("a second launch could not reopen the workspace without a tray: %v %s", err, output)
	}
	waitVisible(true)
}
