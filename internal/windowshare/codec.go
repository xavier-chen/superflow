package windowshare

import (
	"context"
	"image"
)

const (
	MaxPixels = 3840 * 2160
	MaxSide   = 4096
	frameRate = 30
)

type frameEncoder interface {
	Encode(context.Context, capturedFrame) ([]byte, error)
	Close()
}

type frameDecoder interface {
	Decode(context.Context, []byte) (*image.RGBA, error)
	Close()
}
