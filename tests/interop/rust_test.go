// Package interop exercises the real Go transport against the Rust preview
// using temporary, loopback-only identities. The optional native test must run
// in an isolated X11 session.
package interop

import (
	"bufio"
	"bytes"
	"context"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"image"
	"io"
	"math"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/jezek/xgb"
	"github.com/jezek/xgb/xproto"
	"github.com/quic-go/quic-go"
	"superflow.local/superflow/internal/audio"
	"superflow.local/superflow/internal/config"
	"superflow.local/superflow/internal/discovery"
	"superflow.local/superflow/internal/transport"
	"superflow.local/superflow/internal/windowshare"
	"superflow.local/superflow/internal/wire"
)

func TestRustGoInputInterop(t *testing.T) {
	binary := os.Getenv("SUPERFLOW_RUST_BINARY")
	if binary == "" {
		t.Skip("set SUPERFLOW_RUST_BINARY to the built Rust preview")
	}
	nativeX11 := os.Getenv("SUPERFLOW_RUST_X11") == "1"
	if nativeX11 && (runtime.GOOS != "linux" || os.Getenv("DISPLAY") == "") {
		t.Fatal("run the native interoperability test on Linux in an isolated X11 session")
	}
	for _, rustHub := range []bool{true, false} {
		name := "Rust node"
		if rustHub {
			name = "Rust hub"
		}
		t.Run(name, func(t *testing.T) {
			ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
			defer cancel()
			hub, err := config.New("hub", "Desk")
			if err != nil {
				t.Fatal(err)
			}
			hub.Listen = "127.0.0.1:0"
			hub.Screens = []config.Screen{{Name: "Desk", X: -3, Y: 2}, {Name: "Laptop", X: -2, Y: 2}}
			node, err := config.New("node", "Laptop")
			if err != nil {
				t.Fatal(err)
			}
			code, err := hub.Code()
			if err != nil {
				t.Fatal(err)
			}

			var peer *transport.Session
			var logs <-chan string
			if rustHub {
				logs = startRust(t, ctx, binary, hub, "Laptop", nativeX11)
				address := expectLog(t, ctx, logs, "Rust input hub listening on ")
				if err := node.Pair(code, address); err != nil {
					t.Fatal(err)
				}
				wrongPin := node.Clone()
				wrongPin.Pin = strings.Repeat("0", 64)
				expectRejected(t, ctx, wrongPin)
				wrongToken := node.Clone()
				wrongToken.Secret = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"
				expectRejected(t, ctx, wrongToken)
				peer, err = transport.Dial(ctx, node)
				if err == nil && (len(peer.Peer.ScreenPair) != 2 || peer.Peer.ScreenPair[1] != hub.Screens[1]) {
					t.Fatalf("Rust hub changed the saved layout: %+v", peer.Peer.ScreenPair)
				}
			} else {
				cert, err := transport.ServerTLS(hub)
				if err != nil {
					t.Fatal(err)
				}
				// Explicit socket ownership also verifies that the fixture never
				// leaves a listening port behind after a failed assertion.
				listener, err := quic.ListenAddr(hub.Listen, cert, transport.Settings())
				if err != nil {
					t.Fatal(err)
				}
				defer listener.Close()
				if err := node.Pair(code, listener.Addr().String()); err != nil {
					t.Fatal(err)
				}
				logs = startRust(t, ctx, binary, node, "Desk", nativeX11)
				connection, acceptErr := listener.Accept(ctx)
				if acceptErr != nil {
					t.Fatal(acceptErr)
				}
				peer, err = transport.Accept(ctx, connection, hub)
			}
			if err != nil {
				t.Fatal(err)
			}
			defer peer.Close()
			layout := expectLog(t, ctx, logs, "peer connected: ")
			if !strings.Contains(layout, "Desk (-3, 2), Laptop (-2, 2)") {
				t.Fatalf("did not retain the paired coordinates: %s", layout)
			}
			events := make(chan wire.Event, 8)
			done := make(chan struct{})
			go func() {
				defer close(done)
				_ = peer.Run(ctx, transport.Handlers{Input: func(e wire.Event) { events <- e }})
			}()
			defer func() { peer.Close(); <-done }()
			if !peer.SendInput(wire.Event{Type: "focus", Epoch: 1, X: .998, Y: .4}) {
				t.Fatal("could not send focus")
			}
			select {
			case e := <-events:
				if e.Type != "focus_ack" || e.Epoch != 1 {
					t.Fatalf("unexpected focus reply: %+v", e)
				}
			case <-ctx.Done():
				t.Fatal("Rust did not acknowledge focus")
			}
			for seq, shift := range []struct {
				key  uint16
				down bool
			}{{225, true}, {229, true}, {225, false}} {
				if !peer.SendInput(wire.Event{Type: "key", Epoch: 1, Sequence: uint64(seq + 1), Key: shift.key, Down: shift.down, X: .998, Y: .4}) {
					t.Fatal("could not send Shift")
				}
			}
			prefix := "probe"
			if nativeX11 {
				prefix = "injected"
			}
			expectLog(t, ctx, logs, prefix+" left Shift down")
			expectLog(t, ctx, logs, prefix+" right Shift down")
			expectLog(t, ctx, logs, prefix+" left Shift up")
			if nativeX11 {
				checkX11Shift(t, false, true)
			}
			peer.SendMotion(wire.Event{Type: "move", Epoch: 1, Sequence: 4, X: .9, Y: .4})
			peer.Close()
			if nativeX11 {
				expectLog(t, ctx, logs, "injected right Shift up")
				checkX11Shift(t, false, false)
			} else {
				expectLog(t, ctx, logs, "probe released 1 held keys")
			}
		})
	}
}

func TestRustPairingCommandsProduceGoProfiles(t *testing.T) {
	binary := os.Getenv("SUPERFLOW_RUST_BINARY")
	if binary == "" {
		t.Skip("set SUPERFLOW_RUST_BINARY to the built Rust preview")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	run := func(input string, args ...string) string {
		t.Helper()
		command := exec.CommandContext(ctx, binary, args...)
		command.Stdin = strings.NewReader(input)
		out, err := command.Output()
		if err != nil {
			t.Fatalf("Rust %s: %v", args[0], err)
		}
		return strings.TrimSpace(string(out))
	}
	path := filepath.Join(t.TempDir(), "v2.json")
	run("", "init", "--config", path, "--name", "Rust Pairing Hub", "--listen", "127.0.0.1:0")
	hub, err := config.Load(path)
	if err != nil {
		t.Fatal(err)
	}
	cert, err := transport.ServerTLS(hub)
	if err != nil {
		t.Fatal(err)
	}
	listener, err := quic.ListenAddr(hub.Listen, cert, transport.Settings())
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	address := listener.Addr().String()
	code, err := hub.Code()
	if err != nil || code != run("", "code", "--config", path) {
		t.Fatal("Rust pairing code differs from the same Go profile")
	}
	invitation := run("", "invitation", "--config", path, "--address", address)
	parsed, err := config.ParseInvitation(invitation)
	if err != nil || parsed.Code != code || parsed.Addresses[0] != address {
		t.Fatal("Go rejected the Rust invitation")
	}
	nodePath := filepath.Join(t.TempDir(), "v2.json")
	run(invitation, "pair", "--config", nodePath, "--name", "Rust Pairing Node")
	node, err := config.Load(nodePath)
	if err != nil || node.Mode != "node" || node.Pin != hub.Pin || node.Secret != hub.Secret {
		t.Fatal("Go rejected the Rust paired profile")
	}
	if err := exec.CommandContext(ctx, binary, "init", "--config", path, "--name", "Different").Run(); err == nil {
		t.Fatal("initialization replaced an existing paired identity")
	}
	if code != run("", "code", "--config", path) {
		t.Fatal("the existing pairing identity changed")
	}
	logs := startRust(t, ctx, binary, node, hub.Name, false)
	conn, err := listener.Accept(ctx)
	if err != nil {
		t.Fatal(err)
	}
	peer, err := transport.Accept(ctx, conn, hub)
	if err != nil {
		t.Fatal(err)
	}
	defer peer.Close()
	expectLog(t, ctx, logs, "peer connected: "+hub.Name)

	logs = startRustProfile(t, ctx, binary, path, "", true, "--no-input")
	newAddress := expectLog(t, ctx, logs, "Rust input hub listening on ")
	newNode, err := config.New("node", "New Go Device")
	if err != nil {
		t.Fatal(err)
	}
	newNode.Input = false
	if err := newNode.Pair(code, newAddress); err != nil {
		t.Fatal(err)
	}
	paired, err := transport.Dial(ctx, newNode)
	if err != nil {
		t.Fatal(err)
	}
	defer paired.Close()
	expectLog(t, ctx, logs, "peer connected: New Go Device")
	persisted, err := config.Load(path)
	if err != nil || persisted.Pin != hub.Pin || len(persisted.Screens) != 2 ||
		persisted.Screens[0] != hub.Screens[0] ||
		persisted.Screens[1] != (config.Screen{Name: newNode.Name, X: 1}) {
		t.Fatal("Rust did not preserve the old layout and save the new placement")
	}
}

func TestRustReusesLegacyProfileIdentity(t *testing.T) {
	binary := os.Getenv("SUPERFLOW_RUST_BINARY")
	if binary == "" {
		t.Skip("set SUPERFLOW_RUST_BINARY to the built Rust preview")
	}
	home := t.TempDir()
	root := filepath.Join(home, ".config")
	switch runtime.GOOS {
	case "darwin":
		root = filepath.Join(home, "Library", "Application Support")
	case "windows":
		root = filepath.Join(home, "AppData", "Roaming")
	}
	previous := filepath.Join(root, "SoundFlow", "v2.json")
	current := filepath.Join(root, "SuperFlow", "v2.json")
	goProfile, err := config.New("hub", "Migrated fixture")
	if err != nil {
		t.Fatal(err)
	}
	goProfile.Screens = append(goProfile.Screens, config.Screen{Name: "Other display", X: -2, Y: 3})
	if err := config.Save(previous, goProfile); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	process := exec.CommandContext(ctx, binary, "doctor")
	process.Env = append(os.Environ(), "HOME="+home, "XDG_CONFIG_HOME="+root, "APPDATA="+root)
	if output, err := process.CombinedOutput(); err != nil {
		t.Fatalf("Rust did not load the legacy profile: %v %s", err, output)
	}
	migrated, err := config.Load(current)
	if err != nil {
		t.Fatal(err)
	}
	if migrated.ID != goProfile.ID || migrated.Secret != goProfile.Secret || migrated.Pin != goProfile.Pin || len(migrated.Screens) != 2 || migrated.Screens[1] != goProfile.Screens[1] {
		t.Fatal("the migration changed the existing identity or screen layout")
	}
}

func TestRustDiscoversGoHub(t *testing.T) {
	binary := os.Getenv("SUPERFLOW_RUST_BINARY")
	if binary == "" || os.Getenv("SUPERFLOW_RUST_DISCOVERY") != "1" {
		t.Skip("run the multicast fixture on an isolated network")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 7*time.Second)
	defer cancel()
	hub, err := config.New("hub", "Go Discovery Fixture")
	if err != nil {
		t.Fatal(err)
	}
	browser, err := discovery.Start(ctx, func() discovery.Announcement {
		return discovery.Announcement{
			Protocol: "superflow/2", ID: hub.ID, Name: hub.Name, OS: runtime.GOOS,
			Port: 42800, Pin: hub.Pin, Ready: true,
		}
	})
	if err != nil {
		t.Fatal(err)
	}
	defer browser.Close()
	out, err := exec.CommandContext(ctx, binary, "discover").Output()
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(out), hub.ID) || !strings.Contains(string(out), hub.Pin) {
		t.Fatal("Rust did not discover the Go announcement")
	}
	if strings.Contains(string(out), hub.Secret) {
		t.Fatal("discovery contains pairing credentials")
	}
}

func TestRustHubKeepsFocusAcrossPeerDisconnect(t *testing.T) {
	binary := os.Getenv("SUPERFLOW_RUST_BINARY")
	if binary == "" {
		t.Skip("set SUPERFLOW_RUST_BINARY to the built Rust preview")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 12*time.Second)
	defer cancel()
	hub, err := config.New("hub", "Desk")
	if err != nil {
		t.Fatal(err)
	}
	hub.Listen = "127.0.0.1:0"
	hub.AutoLayout = true
	hub.Screens = []config.Screen{{Name: "Desk", X: -3, Y: 2}, {Name: "Laptop", X: -2, Y: 2}}
	code, err := hub.Code()
	if err != nil {
		t.Fatal(err)
	}
	logs := startRust(t, ctx, binary, hub, "", false)
	address := expectLog(t, ctx, logs, "Rust input hub listening on ")

	node := func(name string) *config.Config {
		t.Helper()
		cfg, err := config.New("node", name)
		if err != nil {
			t.Fatal(err)
		}
		if err = cfg.Pair(code, address); err != nil {
			t.Fatal(err)
		}
		return cfg
	}
	connect := func(cfg *config.Config) (*transport.Session, <-chan wire.Event) {
		t.Helper()
		peer, err := transport.Dial(ctx, cfg)
		if err != nil {
			t.Fatal(err)
		}
		events := make(chan wire.Event, 8)
		done := make(chan struct{})
		go func() {
			defer close(done)
			_ = peer.Run(ctx, transport.Handlers{Input: func(e wire.Event) {
				select {
				case events <- e:
				case <-ctx.Done():
				}
			}})
		}()
		t.Cleanup(func() { peer.Close(); <-done })
		expectLog(t, ctx, logs, "peer connected: "+cfg.Name)
		return peer, events
	}
	focus := func(peer *transport.Session, events <-chan wire.Event, epoch uint64, want string) {
		t.Helper()
		if !peer.SendInput(wire.Event{Type: "focus", Epoch: epoch, X: .998, Y: .4}) {
			t.Fatal("could not send focus")
		}
		select {
		case e := <-events:
			if e.Type != want || e.Epoch != epoch {
				t.Fatalf("focus reply = %+v, want %s for epoch %d", e, want, epoch)
			}
		case <-ctx.Done():
			t.Fatal("Rust did not reply to focus")
		}
	}
	shift := func(peer *transport.Session, sequence uint64, down bool) {
		t.Helper()
		if !peer.SendInput(wire.Event{Type: "key", Epoch: 1, Sequence: sequence, Key: 229, Down: down}) {
			t.Fatal("could not send Shift")
		}
	}

	laptop := node("Laptop")
	first, firstEvents := connect(laptop)
	remote, remoteEvents := connect(node("Workstation"))
	if pair := remote.Peer.ScreenPair; len(pair) != 2 || pair[1] != (config.Screen{Name: "Workstation", X: -1, Y: 2}) {
		t.Fatalf("unexpected automatic layout: %+v", pair)
	}
	expectRejected(t, ctx, laptop)
	focus(first, firstEvents, 1, "focus_ack")
	focus(remote, remoteEvents, 1, "focus_denied")
	shift(first, 1, true)
	expectLog(t, ctx, logs, "probe right Shift down")
	remote.Close()
	expectLog(t, ctx, logs, "peer disconnected: Workstation")
	shift(first, 2, false)
	expectLog(t, ctx, logs, "probe right Shift up")
	shift(first, 3, true)
	expectLog(t, ctx, logs, "probe right Shift down")
	first.Close()
	expectLog(t, ctx, logs, "probe released 1 held keys")

	rejoined, rejoinedEvents := connect(laptop)
	focus(rejoined, rejoinedEvents, 1, "focus_ack")
}

func TestRustListsWindowsOnExistingPeerConnection(t *testing.T) {
	rustBinary := os.Getenv("SUPERFLOW_RUST_BINARY")
	if rustBinary == "" {
		t.Skip("set SUPERFLOW_RUST_BINARY to the built Rust preview")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	hub, err := config.New("hub", "Live Rust")
	if err != nil {
		t.Fatal(err)
	}
	hub.Listen = "127.0.0.1:0"
	hub.Screens = append(hub.Screens, config.Screen{Name: "Window Go", X: 1})
	viewerOutput, descriptor, _, logs := startRustRelay(t, ctx, rustBinary, hub, "--probe")
	address := expectLog(t, ctx, logs, "Rust input hub listening on ")
	local, err := json.Marshal(struct {
		Access json.RawMessage `json:"access"`
		Peer   string          `json:"peer"`
	}{descriptor, "Window Go"})
	if err != nil {
		t.Fatal("Rust returned an invalid viewer descriptor")
	}

	goNode, err := config.New("node", "Window Go")
	if err != nil {
		t.Fatal(err)
	}
	code, err := hub.Code()
	if err != nil {
		t.Fatal(err)
	}
	if err := goNode.Pair(code, address); err != nil {
		t.Fatal(err)
	}
	peer, err := transport.Dial(ctx, goNode, true, true)
	if err != nil {
		t.Fatal(err)
	}
	defer peer.Close()
	expectLog(t, ctx, logs, "peer connected: Window Go")
	events := make(chan wire.Event, 8)
	go func() {
		_ = peer.Run(ctx, transport.Handlers{
			Input: func(event wire.Event) { events <- event },
			Window: func(_ context.Context, _ transport.Hello, stream *quic.Stream) {
				_, kind, err := windowshare.ReadOpening(stream)
				if err == nil && kind == windowshare.ApplicationWindows {
					_ = windowshare.SendTargets(stream, []windowshare.Target{{ID: 123, Title: "Connected editor"}})
					_ = stream.Close()
				} else {
					windowshare.Stop(stream)
				}
			},
		})
	}()
	viewer := exec.CommandContext(ctx, rustBinary, "window-list")
	viewer.Env = append(os.Environ(), "SUPERFLOW_LOCAL_WINDOW="+string(local))
	out, err := viewer.CombinedOutput()
	if err != nil || !bytes.Contains(out, []byte("Connected editor")) {
		t.Fatalf("Rust did not browse the existing Go connection: %v %s", err, out)
	}
	if !peer.SendInput(wire.Event{Type: "focus", Epoch: 1}) {
		t.Fatal("window listing interrupted the peer session")
	}
	select {
	case event := <-events:
		if event.Type != "focus_ack" || event.Epoch != 1 {
			t.Fatalf("unexpected focus result after window listing: %+v", event)
		}
	case <-ctx.Done():
		t.Fatal("the live Go session lost keyboard focus capability")
	}

	// The paired Go sender can also initiate a share without browsing first.
	incoming, err := peer.OpenWindow(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer windowshare.Stop(incoming)
	offer := []byte(`{"title":"Incoming Go document","desktop":false,"control":true,"resize":true}`)
	var header [5]byte
	header[0] = 1
	binary.BigEndian.PutUint32(header[1:], uint32(len(offer)))
	if _, err := incoming.Write(append(header[:], offer...)); err != nil {
		t.Fatal(err)
	}
	offerID := uint64(0)
	for offerID == 0 {
		line, err := viewerOutput.ReadString('\n')
		if err != nil {
			t.Fatal("paired offer did not reach the local viewer")
		}
		if id, ok := strings.CutPrefix(strings.TrimSpace(line), "window "); ok {
			offerID, _ = strconv.ParseUint(id, 10, 64)
		}
	}
	var relay struct {
		Address string
		Token   string
	}
	if err := json.Unmarshal(descriptor, &relay); err != nil {
		t.Fatal("invalid viewer relay descriptor")
	}
	viewerConn, err := (&net.Dialer{}).DialContext(ctx, "tcp", relay.Address)
	if err != nil {
		t.Fatal(err)
	}
	defer viewerConn.Close()
	deadline, _ := ctx.Deadline()
	_ = viewerConn.SetDeadline(deadline)
	if err := wire.Write(viewerConn, map[string]any{"token": relay.Token, "offer": offerID}); err != nil {
		t.Fatal("could not accept the local viewing request")
	}
	reply := make([]byte, 1+len(header)+len(offer))
	if _, err := io.ReadFull(viewerConn, reply); err != nil || reply[0] != 1 || !bytes.Equal(reply[1:6], header[:]) || !bytes.Equal(reply[6:], offer) {
		t.Fatalf("local viewer did not receive the Go offer: %v", err)
	}
}

func TestRustGoAudioInterop(t *testing.T) {
	rustBinary := os.Getenv("SUPERFLOW_RUST_BINARY")
	if rustBinary == "" || runtime.GOOS == "windows" {
		t.Skip("the synthetic audio fixture uses a POSIX shell")
	}
	for name, kind := range map[string]byte{"pcm": wire.PCM, "opus": wire.Opus} {
		t.Run(name, func(t *testing.T) {
			encoder, err := audio.NewCodec(kind, true)
			if err != nil {
				t.Skipf("Go fixture cannot encode %s: %v", name, err)
			}
			defer encoder.Close()
			decoder, err := audio.NewCodec(kind, false)
			if err != nil {
				t.Fatal(err)
			}
			defer decoder.Close()

			ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
			defer cancel()
			hub, err := config.New("hub", "Audio Rust")
			if err != nil {
				t.Fatal(err)
			}
			hub.Input = false
			hub.Listen = "127.0.0.1:0"
			x := make([]byte, encoder.Frames*4)
			for frame := range encoder.Frames {
				sample := int16(16000 * math.Sin(2*math.Pi*float64(frame)/48))
				binary.LittleEndian.PutUint16(x[frame*4:], uint16(sample))
				binary.LittleEndian.PutUint16(x[frame*4+2:], uint16(sample))
			}
			dir := t.TempDir()
			source, sink := filepath.Join(dir, "input.pcm"), filepath.Join(dir, "output.pcm")
			if err = os.WriteFile(source, x, 0600); err != nil {
				t.Fatal(err)
			}
			hub.Audio.Codec = name
			hub.Audio.Target = "Audio Go"
			hub.Audio.SendSystem = []string{"sh", "-c", `while cat "$1"; do sleep .01; done`, "sh", source}
			hub.Audio.PlayMicrophone = []string{"sh", "-c", `exec cat > "$1"`, "sh", sink}
			logs := startRust(t, ctx, rustBinary, hub, "", true)
			address := expectLog(t, ctx, logs, "Rust input hub listening on ")
			code, err := hub.Code()
			if err != nil {
				t.Fatal(err)
			}
			node, err := config.New("node", "Audio Go")
			if err != nil {
				t.Fatal(err)
			}
			node.Input = false
			if err := node.Pair(code, address); err != nil {
				t.Fatal(err)
			}
			peer, err := transport.Dial(ctx, node)
			if err != nil {
				t.Fatal(err)
			}
			defer peer.Close()
			expectLog(t, ctx, logs, "peer connected: Audio Go")
			received := make(chan []byte, 4)
			done := make(chan struct{})
			go func() {
				defer close(done)
				_ = peer.Run(ctx, transport.Handlers{Datagram: func(datagram []byte) {
					select {
					case received <- datagram:
					case <-ctx.Done():
					}
				}})
			}()
			defer func() { cancel(); peer.Close(); <-done }()

			testSignal := func(samples []byte) bool {
				for at := 0; at+1 < len(samples); at += 2 {
					sample := int16(binary.LittleEndian.Uint16(samples[at:]))
					if sample > 2000 || sample < -2000 {
						return true
					}
				}
				return false
			}
			gotAudio := false
			for !gotAudio {
				select {
				case packet := <-received:
					channel, codec, _, payload, err := wire.ParseAudio(packet)
					if err != nil || channel != wire.SystemAudio || codec != kind {
						t.Fatalf("unexpected system audio packet: channel=%d codec=%d err=%v", channel, codec, err)
					}
					samples, err := decoder.Decode(payload)
					if err != nil {
						t.Fatal(err)
					}
					gotAudio = testSignal(samples)
				case <-ctx.Done():
					t.Fatal("Go did not receive the Rust system audio")
				}
			}

			tick := time.NewTicker(time.Duration(encoder.Frames) * time.Second / 48000)
			defer tick.Stop()
			for sequence := uint64(0); ; sequence++ {
				select {
				case <-tick.C:
				case <-ctx.Done():
					t.Fatal("Rust did not play the Go microphone audio")
				}
				payload, err := encoder.Encode(x)
				if err != nil {
					t.Fatal(err)
				}
				packet, err := wire.Audio(wire.Microphone, kind, sequence, payload)
				if err != nil {
					t.Fatal(err)
				}
				peer.SendAudio(packet)
				if samples, err := os.ReadFile(sink); err == nil && testSignal(samples) {
					break
				}
			}
		})
	}
}

func TestRustClipboardInterop(t *testing.T) {
	binary := os.Getenv("SUPERFLOW_RUST_BINARY")
	if binary == "" || os.Getenv("SUPERFLOW_RUST_CLIPBOARD_X11") != "1" {
		t.Skip("set SUPERFLOW_RUST_BINARY and run the clipboard test in isolated Xvfb")
	}
	if runtime.GOOS != "linux" || os.Getenv("DISPLAY") == "" {
		t.Fatal("the native clipboard fixture requires an isolated Linux X11 display")
	}
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	writeClipboard := func(text string) {
		cmd := exec.CommandContext(ctx, "xclip", "-selection", "clipboard", "-in")
		cmd.Stdin = strings.NewReader(text)
		if err := cmd.Run(); err != nil {
			t.Fatal(err)
		}
	}
	writeClipboard("clipboard already on this computer")
	hub, err := config.New("hub", "Clipboard Rust")
	if err != nil {
		t.Fatal(err)
	}
	hub.Listen, hub.Input, hub.Clipboard = "127.0.0.1:0", false, true
	code, err := hub.Code()
	if err != nil {
		t.Fatal(err)
	}
	logs := startRust(t, ctx, binary, hub, "Clipboard Go", true)
	address := expectLog(t, ctx, logs, "Rust input hub listening on ")
	node, err := config.New("node", "Clipboard Go")
	if err != nil {
		t.Fatal(err)
	}
	if err := node.Pair(code, address); err != nil {
		t.Fatal(err)
	}
	node.Input = false
	session, err := transport.Dial(ctx, node)
	if err != nil {
		t.Fatal(err)
	}
	defer session.Close()
	received := make(chan string, 4)
	go func() {
		_ = session.Run(ctx, transport.Handlers{Clipboard: func(text string) {
			select {
			case received <- text:
			case <-ctx.Done():
			}
		}})
	}()
	expectLog(t, ctx, logs, "peer connected: ")
	quiet := func() {
		t.Helper()
		select {
		case text := <-received:
			t.Fatalf("unexpected clipboard transmission: %q", text)
		case <-time.After(550 * time.Millisecond):
		case <-ctx.Done():
			t.Fatal(ctx.Err())
		}
	}
	quiet()
	const local = "Rust → Go\n简体中文"
	writeClipboard(local)
	select {
	case text := <-received:
		if text != local {
			t.Fatalf("clipboard transmitted %q, want %q", text, local)
		}
	case <-ctx.Done():
		t.Fatal("did not receive the Rust clipboard")
	}
	const remote = "Go → Rust\n跨平台"
	session.SendClipboard(remote)
	for {
		if text, err := exec.CommandContext(ctx, "xclip", "-selection", "clipboard", "-out").Output(); err == nil && string(text) == remote {
			break
		}
		if ctx.Err() != nil {
			t.Fatal("Go clipboard did not reach X11")
		}
		time.Sleep(25 * time.Millisecond)
	}
	quiet()
}

func TestRustLinuxWindowShare(t *testing.T) {
	binary := os.Getenv("SUPERFLOW_RUST_BINARY")
	if binary == "" || os.Getenv("SUPERFLOW_RUST_WINDOW_X11") != "1" {
		t.Skip("run the H.264 window fixture in isolated Xvfb")
	}
	if runtime.GOOS != "linux" || os.Getenv("DISPLAY") == "" {
		t.Fatal("the fixture requires an isolated Linux X11 display")
	}
	x, err := xgb.NewConn()
	if err != nil {
		t.Fatal(err)
	}
	defer x.Close()
	setup := xproto.Setup(x).DefaultScreen(x)
	window, err := xproto.NewWindowId(x)
	if err != nil {
		t.Fatal(err)
	}
	if err := xproto.CreateWindowChecked(x, setup.RootDepth, window, setup.Root,
		50, 60, 320, 240, 0, xproto.WindowClassInputOutput, setup.RootVisual,
		xproto.CwBackPixel, []uint32{0xde3926}).Check(); err != nil {
		t.Fatal(err)
	}
	title := "Rust Shared Test Window"
	if err := xproto.ChangePropertyChecked(x, xproto.PropModeReplace, window, xproto.AtomWmName,
		xproto.AtomString, 8, uint32(len(title)), []byte(title)).Check(); err != nil {
		t.Fatal(err)
	}
	name := "_NET_CLIENT_LIST"
	atom, err := xproto.InternAtom(x, false, uint16(len(name)), name).Reply()
	if err != nil {
		t.Fatal(err)
	}
	var listed [4]byte
	xgb.Put32(listed[:], uint32(window))
	if err := xproto.ChangePropertyChecked(x, xproto.PropModeReplace, setup.Root, atom.Atom,
		xproto.AtomWindow, 32, 1, listed[:]).Check(); err != nil {
		t.Fatal(err)
	}
	if err := xproto.MapWindowChecked(x, window).Check(); err != nil {
		t.Fatal(err)
	}
	activeName := "_NET_ACTIVE_WINDOW"
	active, err := xproto.InternAtom(x, false, uint16(len(activeName)), activeName).Reply()
	if err != nil {
		t.Fatal(err)
	}
	if err := xproto.ChangePropertyChecked(x, xproto.PropModeReplace, setup.Root, active.Atom,
		xproto.AtomWindow, 32, 1, listed[:]).Check(); err != nil {
		t.Fatal(err)
	}
	if err := xproto.SetInputFocusChecked(x, xproto.InputFocusParent, window, xproto.TimeCurrentTime).Check(); err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), 12*time.Second)
	defer cancel()
	hub, err := config.New("hub", "Window Rust")
	if err != nil {
		t.Fatal(err)
	}
	hub.Listen = "127.0.0.1:0"
	_, descriptor, parent, logs := startRustRelay(t, ctx, binary, hub)
	address := expectLog(t, ctx, logs, "Rust input hub listening on ")
	code, err := hub.Code()
	if err != nil {
		t.Fatal(err)
	}
	node, err := config.New("node", "Viewer Go")
	if err != nil {
		t.Fatal(err)
	}
	node.Input = false
	if err := node.Pair(code, address); err != nil {
		t.Fatal(err)
	}
	peer, err := transport.Dial(ctx, node, true, false)
	if err != nil {
		t.Fatal(err)
	}
	defer peer.Close()
	expectLog(t, ctx, logs, "peer connected: Viewer Go")
	if !peer.Peer.WindowBrowser || !peer.Peer.WindowScopes {
		t.Fatal("Rust did not advertise window and display capture")
	}
	stream, err := peer.OpenWindow(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer windowshare.Stop(stream)
	targets, err := windowshare.Browse(stream, windowshare.ApplicationWindows)
	if err != nil || len(targets) != 1 || targets[0].ID != uint32(window) || targets[0].Title != title {
		t.Fatalf("Rust returned invalid X11 targets %+v: %v", targets, err)
	}
	offer, err := windowshare.RequestTarget(stream, windowshare.TargetRequest{
		ID: uint32(window), Control: true, Resize: true,
	}, windowshare.ApplicationWindows)
	if err != nil || offer.Title != title || !offer.Control || !offer.Resize {
		t.Fatalf("Rust did not offer the selected window: %v", err)
	}
	if err := windowshare.SendCommand(stream, windowshare.Command{Kind: "view", Viewport: windowshare.Viewport{
		Width: 160, Height: 120, PixelWidth: 160, PixelHeight: 120,
	}}); err != nil {
		t.Fatal(err)
	}
	type picture struct {
		layout windowshare.Layout
		frame  *image.RGBA
	}
	pictures := make(chan picture, 1)
	done := make(chan error, 1)
	go func() {
		done <- windowshare.Receive(ctx, stream, windowshare.Callbacks{
			Frame: func(layout windowshare.Layout, frame *image.RGBA) {
				select {
				case pictures <- picture{layout, frame}:
				default:
				}
			},
		})
	}()
	var decoded picture
	select {
	case decoded = <-pictures:
	case err := <-done:
		select {
		case line := <-logs:
			t.Log(line)
		case <-time.After(150 * time.Millisecond):
		}
		t.Fatalf("Go did not decode a Rust H.264 frame: %v", err)
	case <-ctx.Done():
		t.Fatal("Go did not receive the Rust H.264 frame")
	}
	received := decoded.frame
	if received.Bounds().Dx() != 160 || received.Bounds().Dy() != 120 {
		t.Fatalf("the encoded frame does not fit the viewport: %v", received.Bounds())
	}
	pixel := received.RGBAAt(80, 60)
	if pixel.R < 150 || pixel.G > 130 || pixel.B > 110 {
		t.Fatalf("decoded image does not contain the selected X11 window: %v", pixel)
	}
	geometry, err := xproto.GetGeometry(x, xproto.Drawable(window)).Reply()
	if err != nil || geometry.Width != 160 || geometry.Height != 120 {
		t.Fatalf("Rust did not match the X11 window size: %v", err)
	}
	input := windowshare.Command{Kind: "input", Epoch: decoded.layout.Epoch, Input: wire.Event{
		Type: "key", Key: 229, Down: true, X: .5, Y: .5,
	}}
	if err := windowshare.SendCommand(stream, input); err != nil {
		t.Fatal(err)
	}
	awaitShift := func(down bool) {
		t.Helper()
		deadline := time.Now().Add(time.Second)
		for time.Now().Before(deadline) {
			keys, err := xproto.QueryKeymap(x).Reply()
			if err != nil {
				t.Fatal(err)
			}
			if (keys.Keys[62/8]&(1<<(62%8)) != 0) == down {
				return
			}
			time.Sleep(10 * time.Millisecond)
		}
		t.Fatalf("X11 Right Shift did not reach expected state %t", down)
	}
	awaitShift(true)
	windowshare.Stop(stream)
	awaitShift(false)

	// An explicitly shared window reaches the Go viewer on the same connection.
	pushed, stopped := make(chan *image.RGBA, 1), make(chan error, 1)
	go func() {
		_ = peer.Run(ctx, transport.Handlers{Window: func(peerContext context.Context, _ transport.Hello, incoming *quic.Stream) {
			defer windowshare.Stop(incoming)
			offer, err := windowshare.ReadOffer(incoming)
			if err != nil || offer.Title != title || offer.Control {
				stopped <- fmt.Errorf("invalid pushed window offer: %+v %v", offer, err)
				return
			}
			if err := windowshare.SendCommand(incoming, windowshare.Command{Kind: "view", Viewport: windowshare.Viewport{
				Width: 160, Height: 120, PixelWidth: 160, PixelHeight: 120,
			}}); err != nil {
				stopped <- err
				return
			}
			stopped <- windowshare.Receive(peerContext, incoming, windowshare.Callbacks{
				Frame: func(_ windowshare.Layout, frame *image.RGBA) {
					select {
					case pushed <- frame:
					default:
					}
				},
			})
		}})
	}()
	local, err := json.Marshal(map[string]any{"access": descriptor, "peer": node.Name})
	if err != nil {
		t.Fatal("invalid local sharing descriptor")
	}
	push := exec.CommandContext(ctx, binary, "window-share", "--id", strconv.FormatUint(uint64(window), 10))
	push.Env = append(os.Environ(), "SUPERFLOW_LOCAL_WINDOW="+string(local))
	pushExited := make(chan error, 1)
	go func() { pushExited <- push.Run() }()
	select {
	case frame := <-pushed:
		pixel := frame.RGBAAt(80, 60)
		if pixel.R < 150 || pixel.G > 130 || pixel.B > 110 {
			t.Fatalf("the pushed frame does not contain the selected window: %v", pixel)
		}
	case err := <-stopped:
		t.Fatalf("the Go viewer stopped before receiving the pushed window: %v", err)
	case err := <-pushExited:
		t.Fatalf("Rust stopped the explicit window share before the first frame: %v", err)
	case <-ctx.Done():
		t.Fatal("no pushed frame arrived on the connected Go peer")
	}
	if _, err := io.WriteString(parent, "{\"stop_screen\":true}\n"); err != nil {
		t.Fatal(err)
	}
	select {
	case err := <-pushExited:
		if err != nil {
			t.Fatalf("stopping the active share failed: %v", err)
		}
	case <-ctx.Done():
		t.Fatal("stopping the active share did not release the sender")
	}

	desktop, err := peer.OpenWindow(ctx)
	if err != nil {
		t.Fatal(err)
	}
	displays, err := windowshare.Browse(desktop, windowshare.Displays)
	if err != nil || len(displays) != 1 || !displays[0].Whole {
		windowshare.Stop(desktop)
		t.Fatalf("Rust did not list the X11 desktop: %+v %v", displays, err)
	}
	full, err := windowshare.RequestTarget(desktop, windowshare.TargetRequest{ID: displays[0].ID}, windowshare.Displays)
	if err != nil || !full.Desktop || full.Resize {
		windowshare.Stop(desktop)
		t.Fatalf("invalid desktop share: %+v %v", full, err)
	}
	target := windowshare.Viewport{Width: 160, Height: 120, PixelWidth: 160, PixelHeight: 120}
	if err := windowshare.SendCommand(desktop, windowshare.Command{Kind: "view", Viewport: target}); err != nil {
		windowshare.Stop(desktop)
		t.Fatal(err)
	}
	frame := make(chan *image.RGBA, 1)
	go func() {
		_ = windowshare.Receive(ctx, desktop, windowshare.Callbacks{Frame: func(_ windowshare.Layout, image *image.RGBA) {
			select {
			case frame <- image:
			default:
			}
		}})
	}()
	select {
	case image := <-frame:
		w, h := float64(setup.WidthInPixels), float64(setup.HeightInPixels)
		scale := min(1, 160/w, 120/h)
		if image.Bounds().Dx() != max(2, int(w*scale)&^1) || image.Bounds().Dy() != max(2, int(h*scale)&^1) {
			t.Fatalf("desktop capture did not keep the display's aspect ratio: %v", image.Bounds())
		}
	case <-ctx.Done():
		t.Fatal("no frame arrived for the X11 desktop")
	}
	windowshare.Stop(desktop)

	// Confirm that the Rust viewer can also decode the Go sender's frames.
	cert, err := transport.ServerTLS(hub)
	if err != nil {
		t.Fatal(err)
	}
	listener, err := quic.ListenAddr(hub.Listen, cert, transport.Settings())
	if err != nil {
		t.Fatal(err)
	}
	defer listener.Close()
	go serveGoWindowFixture(ctx, listener, hub, uint32(window))
	if err := node.Pair(code, listener.Addr().String()); err != nil {
		t.Fatal(err)
	}
	profile := filepath.Join(t.TempDir(), "viewer.json")
	if err := config.Save(profile, node); err != nil {
		t.Fatal(err)
	}
	listedWindows, err := exec.CommandContext(ctx, binary, "window-list", "--config", profile).Output()
	if err != nil || !strings.Contains(string(listedWindows), title) {
		t.Fatalf("Rust viewer did not list the Go window: %v", err)
	}
	viewer := exec.CommandContext(ctx, binary, "window-view", "--id", strconv.FormatUint(uint64(window), 10), "--config", profile)
	var viewerLogs bytes.Buffer
	viewer.Stderr = &viewerLogs
	if err := viewer.Start(); err != nil {
		t.Fatal(err)
	}
	exited := make(chan error, 1)
	go func() { exited <- viewer.Wait() }()
	defer viewer.Process.Kill()
	tick := time.NewTicker(25 * time.Millisecond)
	defer tick.Stop()
	for {
		select {
		case err := <-exited:
			t.Fatalf("Rust viewer closed before painting the shared window: %v %s", err, viewerLogs.String())
		case <-ctx.Done():
			t.Fatal("Rust viewer did not paint the Go frame")
		case <-tick.C:
			tree, err := xproto.QueryTree(x, setup.Root).Reply()
			if err != nil {
				t.Fatal(err)
			}
			for _, child := range tree.Children {
				if child == window {
					continue
				}
				info, err := xproto.GetProperty(x, false, child, xproto.AtomWmName, xproto.GetPropertyTypeAny, 0, 128).Reply()
				if err != nil || !bytes.Contains(info.Value, []byte(title)) {
					continue
				}
				pixels, err := xproto.GetImage(x, xproto.ImageFormatZPixmap, xproto.Drawable(child), 480, 320, 1, 1, ^uint32(0)).Reply()
				if err == nil && len(pixels.Data) >= 4 && pixels.Data[2] > 150 && pixels.Data[1] < 130 && pixels.Data[0] < 110 {
					return
				}
			}
		}
	}
}

func startRustRelay(t *testing.T, ctx context.Context, binary string, hub *config.Config, args ...string) (*bufio.Reader, json.RawMessage, io.WriteCloser, <-chan string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "v2.json")
	if err := config.Save(path, hub); err != nil {
		t.Fatal(err)
	}
	process := exec.CommandContext(ctx, binary, append([]string{"--config", path, "--parent-watch"}, args...)...)
	lifetime, err := process.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	access, err := process.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	stderr, err := process.StderrPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := process.Start(); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = lifetime.Close(); _ = process.Wait() })
	logs := make(chan string, 32)
	go func() {
		defer close(logs)
		scanner := bufio.NewScanner(stderr)
		for scanner.Scan() {
			select {
			case logs <- scanner.Text():
			case <-ctx.Done():
				return
			}
		}
	}()
	reader := bufio.NewReader(access)
	line, err := reader.ReadString('\n')
	if err != nil || !strings.HasPrefix(line, "viewer ") {
		t.Fatal("Rust did not start the local viewer relay")
	}
	return reader, json.RawMessage(strings.TrimSpace(strings.TrimPrefix(line, "viewer "))), lifetime, logs
}

func serveGoWindowFixture(ctx context.Context, listener *quic.Listener, hub *config.Config, targetID uint32) {
	for {
		connection, err := listener.Accept(ctx)
		if err != nil {
			return
		}
		peer, err := transport.Accept(ctx, connection, hub.Clone(), true, true)
		if err != nil {
			continue
		}
		go func() {
			defer peer.Close()
			_ = peer.Run(ctx, transport.Handlers{Window: func(ctx context.Context, _ transport.Hello, stream *quic.Stream) {
				_, kind, err := windowshare.ReadOpening(stream)
				if err != nil || kind != windowshare.ApplicationWindows {
					return
				}
				targets, err := windowshare.Targets(ctx)
				if err != nil {
					return
				}
				targets = windowshare.OfferedTargets(targets, kind)
				if err := windowshare.SendTargets(stream, targets); err != nil {
					return
				}
				request, err := windowshare.ReadTargetRequest(stream)
				if err != nil || request.ID != targetID {
					return
				}
				for _, target := range targets {
					if target.ID == targetID {
						if source, err := windowshare.Open(ctx, target, false); err == nil {
							_ = windowshare.Serve(ctx, stream, source, windowshare.Offer{Title: target.Title}, nil)
						}
						return
					}
				}
			}})
		}()
	}
}

func expectRejected(t *testing.T, ctx context.Context, profile *config.Config) {
	t.Helper()
	peer, err := transport.Dial(ctx, profile)
	if err == nil {
		peer.Close()
		t.Fatal("the Rust hub accepted an invalid pairing")
	}
}

func checkX11Shift(t *testing.T, left, right bool) {
	t.Helper()
	conn, err := xgb.NewConn()
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	state, err := xproto.QueryKeymap(conn).Reply()
	if err != nil {
		t.Fatal(err)
	}
	pressed := func(code int) bool { return state.Keys[code/8]&(1<<uint(code%8)) != 0 }
	if pressed(50) != left || pressed(62) != right {
		t.Fatalf("X11 left/right Shift = %t/%t, want %t/%t", pressed(50), pressed(62), left, right)
	}
}

func startRust(t *testing.T, ctx context.Context, binary string, cfg *config.Config, peer string, nativeX11 bool) <-chan string {
	t.Helper()
	path := filepath.Join(t.TempDir(), "v2.json")
	if err := config.Save(path, cfg); err != nil {
		t.Fatal(err)
	}
	return startRustProfile(t, ctx, binary, path, peer, nativeX11)
}

func startRustProfile(t *testing.T, ctx context.Context, binary, path, peer string, native bool, extra ...string) <-chan string {
	t.Helper()
	args := []string{"--config", path, "--diagnostics"}
	if peer != "" {
		args = append(args, "--peer", peer)
	}
	if !native {
		args = append(args, "--probe")
	}
	command := exec.CommandContext(ctx, binary, append(args, extra...)...)
	output, err := command.StderrPipe()
	if err != nil {
		t.Fatal(err)
	}
	if err := command.Start(); err != nil {
		t.Fatal(err)
	}
	logs := make(chan string, 32)
	done := make(chan struct{})
	go func() {
		defer close(done)
		defer close(logs)
		scanner := bufio.NewScanner(output)
		for scanner.Scan() {
			select {
			case logs <- scanner.Text():
			case <-ctx.Done():
				return
			}
		}
	}()
	t.Cleanup(func() {
		_ = command.Process.Signal(os.Interrupt)
		<-done
		_ = command.Wait()
	})
	return logs
}

func expectLog(t *testing.T, ctx context.Context, logs <-chan string, prefix string) string {
	t.Helper()
	for {
		select {
		case line, open := <-logs:
			if !open {
				t.Fatalf("Rust exited before %q", prefix)
			}
			t.Log(line)
			if strings.HasPrefix(line, prefix) {
				return strings.TrimPrefix(line, prefix)
			}
		case <-ctx.Done():
			t.Fatalf("Rust did not report %q: %v", prefix, ctx.Err())
		}
	}
}
