//go:build !darwin

package windowshare

import (
	"context"
	"image"
	"image/color"
	"testing"
)

func TestPortableH264TransmitsFrames(t *testing.T) {
	ctx := context.Background()
	const w, h = 318, 198
	encoder, err := newEncoder(w, h)
	if err != nil {
		t.Fatal(err)
	}
	defer encoder.Close()
	decoder, err := newDecoder(w, h)
	if err != nil {
		t.Fatal(err)
	}
	defer decoder.Close()
	frame := image.NewRGBA(image.Rect(0, 0, w, h))
	for y := 0; y < h; y++ {
		for x := 0; x < w; x++ {
			frame.SetRGBA(x, y, color.RGBA{R: uint8(x), G: uint8(y), B: 80, A: 255})
		}
	}
	received := 0
	for i := range 4 {
		frame.SetRGBA(i, 4, color.RGBA{R: 252, A: 255})
		packet, err := encoder.Encode(ctx, capturedFrame{rgba: frame})
		if err != nil {
			t.Fatal(err)
		}
		decoded, err := decoder.Decode(ctx, packet)
		if err != nil {
			t.Fatal(err)
		}
		if decoded != nil {
			received++
			if decoded.Bounds() != frame.Bounds() {
				t.Fatalf("unexpected frame size: %v", decoded.Bounds())
			}
		}
	}
	if received < 2 {
		t.Fatalf("expected a continuing stream, received %d frames", received)
	}
}
