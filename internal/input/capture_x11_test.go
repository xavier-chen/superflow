//go:build linux && integration

package input

import (
	"os"
	"testing"
	"time"

	"github.com/jezek/xgb"
	"github.com/jezek/xgb/xproto"
	"github.com/jezek/xgb/xtest"
)

func TestX11CaptureCanRecoverLocalPointer(t *testing.T) {
	if os.Getenv("DISPLAY") == "" {
		t.Skip("requires an isolated X11 display")
	}
	capture, err := openXCapture()
	if err != nil {
		t.Fatal(err)
	}
	defer capture.shutdown()
	if err := capture.setRemote(true); err != nil {
		t.Fatal(err)
	}
	// Emulate a physical mouse in this isolated test. Production filters XTEST.
	capture.virtual = nil
	conn, err := xgb.NewConn()
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	if err := xtest.Init(conn); err != nil {
		t.Fatal(err)
	}
	root := xproto.Setup(conn).DefaultScreen(conn).Root
	if err := xtest.FakeInputChecked(conn, 6, 1, 0, root, 40, 10, 0).Check(); err != nil {
		t.Fatal(err)
	}
	var received bool
	for until := time.Now().Add(time.Second); time.Now().Before(until); {
		event, _ := capture.read(1024, 768, true)
		if event.Type == "move" && event.DeltaX > 0 {
			received = true
			break
		}
		time.Sleep(5 * time.Millisecond)
	}
	if !received {
		t.Error("XInput2 did not deliver relative movement while SuperFlow held the pointer grab")
	}
	if err := capture.setRemote(false); err != nil {
		t.Fatal(err)
	}
}
