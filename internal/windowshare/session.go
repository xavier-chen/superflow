package windowshare

import (
	"context"
	"encoding/binary"
	"encoding/json"
	"errors"
	"image"
	"io"
	"math"
	"time"
	"unicode/utf8"

	"github.com/quic-go/quic-go"
	"superflow.local/superflow/internal/wire"
)

type Offer struct {
	Title   string `json:"title"`
	Desktop bool   `json:"desktop,omitempty"`
	Control bool   `json:"control,omitempty"`
	Resize  bool   `json:"resize,omitempty"`
}

func (o Offer) Validate() error {
	if len(o.Title) == 0 || len(o.Title) > 512 || !utf8.ValidString(o.Title) || o.Resize && (!o.Control || o.Desktop) {
		return errors.New("invalid screen sharing offer")
	}
	return nil
}

type Viewport struct {
	Width, Height           int
	PixelWidth, PixelHeight int
	Native                  bool
}

func (v Viewport) valid() bool {
	return v.Width >= 64 && v.Height >= 64 && v.Width <= 8192 && v.Height <= 8192 &&
		v.PixelWidth >= 64 && v.PixelHeight >= 64 && v.PixelWidth <= 16384 && v.PixelHeight <= 16384
}

func (v Viewport) pixels(b Bounds) (int, int) {
	scale := b.Scale
	if !v.Native {
		scale = min(scale, float64(v.PixelWidth)/b.Width, float64(v.PixelHeight)/b.Height)
	}
	scale = min(scale, float64(MaxSide)/b.Width, float64(MaxSide)/b.Height, math.Sqrt(float64(MaxPixels)/(b.Width*b.Height)))
	return max(2, int(b.Width*scale)&^1), max(2, int(b.Height*scale)&^1)
}

type Layout struct {
	Epoch         uint64
	Width, Height int
}

func (l Layout) valid() bool {
	return l.Epoch != 0 && l.Width >= 2 && l.Height >= 2 && l.Width <= MaxSide && l.Height <= MaxSide &&
		l.Width%2 == 0 && l.Height%2 == 0 && l.Width*l.Height <= MaxPixels
}

type Command struct {
	Kind     string
	Viewport Viewport
	Epoch    uint64
	Input    wire.Event
}

func (c Command) valid() bool {
	switch c.Kind {
	case "view":
		return c.Viewport.valid()
	case "ping", "release", "decline":
		return true
	case "input":
		switch c.Input.Type {
		case "move", "button", "scroll", "key":
			return c.Epoch != 0 && c.Input.Validate() == nil
		}
	}
	return false
}

const (
	partOffer   = 1
	partCommand = 2
	partLayout  = 3
	partVideo   = 4
	partStatus  = 5
	partBrowse  = 6
	partTargets = 7
	partTarget  = 8
)

const (
	maxControlPart = 4096
	maxVideoPart   = 4 * 1024 * 1024
)

func writePart(w io.Writer, kind byte, body []byte) error {
	if len(body) < 1 || len(body) > partLimit(kind) {
		return errors.New("invalid screen sharing message size")
	}
	// Each endpoint serializes complete parts before sending the next part.
	var header [5]byte
	header[0] = kind
	binary.BigEndian.PutUint32(header[1:], uint32(len(body)))
	if n, err := w.Write(header[:]); err != nil {
		return err
	} else if n != len(header) {
		return io.ErrShortWrite
	}
	n, err := w.Write(body)
	if err == nil && n != len(body) {
		err = io.ErrShortWrite
	}
	return err
}

func partLimit(kind byte) int {
	switch kind {
	case partVideo:
		return maxVideoPart
	case partTargets:
		return 64 * 1024
	}
	return maxControlPart
}

func readPart(r io.Reader) (byte, []byte, error) {
	var header [5]byte
	if _, err := io.ReadFull(r, header[:]); err != nil {
		return 0, nil, err
	}
	n := binary.BigEndian.Uint32(header[1:])
	if n == 0 || n > uint32(partLimit(header[0])) {
		return 0, nil, errors.New("invalid screen sharing message size")
	}
	payload := make([]byte, n)
	_, err := io.ReadFull(r, payload)
	return header[0], payload, err
}

func writeJSON(stream *quic.Stream, kind byte, content any) error {
	data, err := json.Marshal(content)
	if err != nil {
		return err
	}
	_ = stream.SetWriteDeadline(time.Now().Add(2 * time.Second))
	return writePart(stream, kind, data)
}

func ReadOffer(stream *quic.Stream) (Offer, error) {
	return readOffer(stream, 45*time.Second)
}

func readOffer(stream *quic.Stream, timeout time.Duration) (Offer, error) {
	_ = stream.SetReadDeadline(time.Now().Add(timeout))
	kind, body, err := readPart(stream)
	if err != nil {
		return Offer{}, err
	}
	return parseOffer(kind, body)
}

func parseOffer(kind byte, body []byte) (Offer, error) {
	if kind == partStatus {
		return Offer{}, sourceError(body)
	}
	var offer Offer
	if kind != partOffer || json.Unmarshal(body, &offer) != nil {
		return Offer{}, errors.New("expected a screen sharing offer")
	}
	return offer, offer.Validate()
}

func SendCommand(stream *quic.Stream, command Command) error {
	if !command.valid() {
		return errors.New("invalid screen sharing command")
	}
	return writeJSON(stream, partCommand, command)
}

func readCommand(stream *quic.Stream, timeout time.Duration) (Command, error) {
	_ = stream.SetReadDeadline(time.Now().Add(timeout))
	kind, body, err := readPart(stream)
	if err != nil {
		return Command{}, err
	}
	var c Command
	if kind != partCommand || json.Unmarshal(body, &c) != nil || !c.valid() {
		return Command{}, errors.New("invalid screen sharing command")
	}
	return c, nil
}

func Stop(stream *quic.Stream) {
	stream.CancelRead(0)
	stream.CancelWrite(0)
}

// Serve opens video once the receiver is ready to render. Source actions are
// ordered on this goroutine. One outstanding encode and write can run alongside
// input handling, with no queue of stale frames.
func Serve(parent context.Context, stream *quic.Stream, source Source, offer Offer, onAccept func()) error {
	ctx, cancel := context.WithCancel(parent)
	defer cancel()
	defer Stop(stream)
	defer source.Close()
	interrupted := context.AfterFunc(ctx, func() { Stop(stream) })
	defer interrupted()
	if err := offer.Validate(); err != nil {
		return err
	}
	if err := writeJSON(stream, partOffer, offer); err != nil {
		return err
	}
	first, err := readCommand(stream, 50*time.Second)
	if err != nil {
		return err
	}
	if first.Kind != "view" {
		return ErrRejected
	}
	if onAccept != nil {
		onAccept()
	}
	if offer.Control {
		source.Activate()
	}
	commands := make(chan Command, 128)
	go func() {
		defer cancel()
		for {
			c, err := readCommand(stream, 5*time.Second)
			if err != nil {
				return
			}
			select {
			case commands <- c:
			case <-ctx.Done():
				return
			default:
				return
			}
		}
	}()

	var codec frameEncoder
	defer func() {
		if codec != nil {
			codec.Close()
		}
	}()
	jobs := make(chan frameJob)
	sent := make(chan frameResult)
	done := make(chan struct{})
	go func() {
		defer close(done)
		writeFrames(ctx, stream, jobs, sent)
	}()
	defer func() {
		cancel()
		Stop(stream)
		<-done
	}()
	pending := false
	var layout Layout
	var shown Bounds
	var haveFrame, resizePending bool
	var status string
	setStatus := func(next string) error {
		if next == status {
			return nil
		}
		status = next
		return writeJSON(stream, partStatus, next)
	}
	view := first.Viewport
	resizePending = true
	tick := time.NewTicker(time.Second / frameRate)
	defer tick.Stop()
	lastMessage := time.Now()
	for {
		select {
		case <-ctx.Done():
			return ctx.Err()
		case command := <-commands:
			switch command.Kind {
			case "view":
				if view != command.Viewport {
					view, resizePending, haveFrame = command.Viewport, true, false
					source.Release()
				}
			case "release":
				source.Release()
			case "input":
				if !offer.Control || !haveFrame || command.Epoch != layout.Epoch {
					continue
				}
				current, err := source.Bounds()
				if err != nil || current != shown || !source.AllowsInput(current, command.Input) {
					source.Release()
					continue
				}
				if err := source.Inject(current, command.Input); err != nil {
					return err
				}
			}
		case result := <-sent:
			pending = false
			if result.err != nil {
				return result.err
			}
			if result.wrote {
				haveFrame = !resizePending
				lastMessage = time.Now()
			}
		case <-tick.C:
			if pending {
				continue
			}
			if resizePending {
				resizePending = false
				if offer.Resize && !view.Native {
					// A refused resize leaves the source at its actual size;
					// that size is used for both the picture and the pointer.
					source.Release()
					source.Resize(view.Width, view.Height)
				}
			}
			bounds, err := source.Bounds()
			if errors.Is(err, ErrHidden) {
				haveFrame = false
				source.Release()
				if codec != nil {
					codec.Close()
					codec = nil
				}
				// Keep the receiver informed even while the window is hidden.
				if time.Since(lastMessage) >= time.Second || status != "hidden" {
					if err := writeJSON(stream, partStatus, "hidden"); err != nil {
						return err
					}
					status, lastMessage = "hidden", time.Now()
				}
				continue
			}
			if err != nil {
				return err
			}
			if !bounds.valid() {
				return errors.New("invalid source window bounds")
			}
			width, height := view.pixels(bounds)
			sizeChanged := bounds.Width != shown.Width || bounds.Height != shown.Height || bounds.Scale != shown.Scale
			shown = bounds
			if codec == nil || sizeChanged || width != layout.Width || height != layout.Height {
				if codec != nil {
					codec.Close()
				}
				source.Release()
				haveFrame = false
				layout = Layout{layout.Epoch + 1, width, height}
				codec, err = newEncoder(width, height)
				if err != nil {
					return err
				}
				if err := writeJSON(stream, partLayout, layout); err != nil {
					return err
				}
			}
			focus := !offer.Control || source.AllowsInput(bounds, wire.Event{Type: "key"})
			if !focus {
				source.Release()
			}
			state := "active"
			if !focus {
				state = "focus"
			}
			if err := setStatus(state); err != nil {
				return err
			}
			captureContext, stop := context.WithTimeout(ctx, 2*time.Second)
			frame, err := source.Capture(captureContext, width, height)
			stop()
			if err != nil {
				return err
			}
			if current, err := source.Bounds(); err != nil || current != bounds {
				frame.close()
				haveFrame = false
				source.Release()
				continue
			}
			select {
			case jobs <- frameJob{codec, frame}:
				pending = true
			case <-ctx.Done():
				frame.close()
				return ctx.Err()
			}
		}
	}
}

type frameJob struct {
	encoder frameEncoder
	frame   capturedFrame
}

type frameResult struct {
	wrote bool
	err   error
}

func writeFrames(ctx context.Context, stream *quic.Stream, jobs <-chan frameJob, results chan<- frameResult) {
	for {
		select {
		case <-ctx.Done():
			return
		case job := <-jobs:
			data, err := job.encoder.Encode(ctx, job.frame)
			job.frame.close()
			wrote := err == nil && len(data) > 0
			if wrote {
				_ = stream.SetWriteDeadline(time.Now().Add(2 * time.Second))
				err = writePart(stream, partVideo, data)
			}
			select {
			case results <- frameResult{wrote, err}:
			case <-ctx.Done():
				return
			}
		}
	}
}

type Callbacks struct {
	Layout func(Layout)
	Frame  func(Layout, *image.RGBA)
	Status func(string)
}

// Receive decodes the negotiated media, restarting cleanly when its dimensions
// change. Decoded frames from a previous epoch retain that previous layout.
func Receive(parent context.Context, stream *quic.Stream, callbacks Callbacks) error {
	ctx, cancel := context.WithCancel(parent)
	defer cancel()
	interrupted := context.AfterFunc(ctx, func() { Stop(stream) })
	defer interrupted()
	var codec frameDecoder
	var layout Layout
	defer func() {
		if codec != nil {
			codec.Close()
		}
	}()
	for {
		_ = stream.SetReadDeadline(time.Now().Add(8 * time.Second))
		kind, payload, err := readPart(stream)
		if err != nil {
			return err
		}
		switch kind {
		case partLayout:
			var next Layout
			if json.Unmarshal(payload, &next) != nil || !next.valid() || next.Epoch <= layout.Epoch {
				return errors.New("invalid video layout")
			}
			if codec != nil {
				codec.Close()
			}
			layout = next
			if callbacks.Layout != nil {
				callbacks.Layout(next)
			}
			codec, err = newDecoder(next.Width, next.Height)
			if err != nil {
				return err
			}
		case partVideo:
			if codec == nil {
				return errors.New("video data without a layout")
			}
			frame, err := codec.Decode(ctx, payload)
			if err != nil {
				return err
			}
			if frame != nil && callbacks.Frame != nil {
				callbacks.Frame(layout, frame)
			}
		case partStatus:
			var state string
			if json.Unmarshal(payload, &state) != nil {
				return errors.New("invalid screen sharing status")
			}
			if callbacks.Status != nil {
				callbacks.Status(state)
			}
		default:
			return errors.New("unexpected screen sharing message")
		}
	}
}
