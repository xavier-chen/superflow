//go:build !darwin

package windowshare

import (
	"bytes"
	"context"
	"encoding/binary"
	"errors"
	"image"
	"image/color"
	"runtime"
	"sync"

	go264 "github.com/oops1/go.264"
	"golang.org/x/image/draw"
)

func CodecAvailable() bool { return true }

type goEncoder struct {
	codec    *go264.Encoder
	config   go264.EncoderConfig
	i420     []byte
	sps, pps []byte
}

func newEncoder(width, height int) (frameEncoder, error) {
	config := go264.EncoderConfig{
		Width: width, Height: height, FPSNum: frameRate, FPSDen: 1, GOPSize: frameRate * 2,
		QP: 23, MotionSearch: go264.MotionSearchZero, ModeDecision: go264.ModeDecisionFast, Slices: -1,
	}
	codec, err := go264.NewEncoder(config)
	if err != nil {
		return nil, err
	}
	return &goEncoder{codec: codec, config: config, i420: make([]byte, width*height*3/2)}, nil
}

func (e *goEncoder) Close() { _ = e.codec.Close() }

func (e *goEncoder) Encode(ctx context.Context, frame capturedFrame) ([]byte, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if frame.rgba == nil || frame.rgba.Rect != image.Rect(0, 0, e.config.Width, e.config.Height) {
		return nil, errors.New("unexpected H.264 source dimensions")
	}
	convertToI420(frame.rgba, e.i420)
	packet, err := e.codec.Encode(e.i420)
	if err != nil && e.codec.Backend() != "cpu" && ctx.Err() == nil {
		config := e.config
		config.ForceSoftware = true
		fallback, fallbackErr := go264.NewEncoder(config)
		if fallbackErr != nil {
			return nil, errors.Join(err, fallbackErr)
		}
		_ = e.codec.Close()
		e.codec = fallback
		packet, err = fallback.Encode(e.i420)
	}
	if err != nil || len(packet) == 0 {
		return nil, err
	}
	return e.pack(packet)
}

func convertToI420(src *image.RGBA, out []byte) {
	w, h := src.Rect.Dx(), src.Rect.Dy()
	yPlane := out[:w*h]
	cbPlane := out[w*h : w*h+w*h/4]
	crPlane := out[w*h+w*h/4:]

	convertRows := func(first, last int) {
		for y := first; y < last; y += 2 {
			top := src.Pix[y*src.Stride : y*src.Stride+w*4]
			bottom := src.Pix[(y+1)*src.Stride : (y+1)*src.Stride+w*4]
			yTop, yBottom := yPlane[y*w:(y+1)*w], yPlane[(y+1)*w:(y+2)*w]
			chroma := (y / 2) * (w / 2)
			for x := 0; x < w; x += 2 {
				i := x * 4
				a, b := top[i:i+4], top[i+4:i+8]
				c, d := bottom[i:i+4], bottom[i+4:i+8]
				yTop[x], yTop[x+1] = luma(a), luma(b)
				yBottom[x], yBottom[x+1] = luma(c), luma(d)
				r := byte((uint16(a[0]) + uint16(b[0]) + uint16(c[0]) + uint16(d[0])) / 4)
				g := byte((uint16(a[1]) + uint16(b[1]) + uint16(c[1]) + uint16(d[1])) / 4)
				bb := byte((uint16(a[2]) + uint16(b[2]) + uint16(c[2]) + uint16(d[2])) / 4)
				_, cbPlane[chroma+x/2], crPlane[chroma+x/2] = color.RGBToYCbCr(r, g, bb)
			}
		}
	}

	workers := min(8, runtime.GOMAXPROCS(0), max(1, w*h/(320*360)))
	if workers == 1 {
		convertRows(0, h)
		return
	}
	var wg sync.WaitGroup
	for worker := range workers {
		first, last := 2*(h/2*worker/workers), 2*(h/2*(worker+1)/workers)
		wg.Go(func() { convertRows(first, last) })
	}
	wg.Wait()
}

func luma(rgb []byte) byte {
	// These are the rounded full-range coefficients used by image/color.
	return byte((19595*uint32(rgb[0]) + 38470*uint32(rgb[1]) + 7471*uint32(rgb[2]) + 1<<15) >> 16)
}

// Match the VideoToolbox wire format so that both implementations can share
// one decoder and encoder protocol, including already-paired Macs.
func (e *goEncoder) pack(packet []byte) ([]byte, error) {
	startCode := []byte{0, 0, 1}
	var payload []byte
	for start := bytes.Index(packet, startCode); start >= 0; {
		packet = packet[start+len(startCode):]
		start = bytes.Index(packet, startCode)
		unit := packet
		if start >= 0 {
			unit = bytes.TrimRight(packet[:start], "\x00")
		}
		if len(unit) == 0 {
			continue
		}
		switch unit[0] & 31 {
		case 7:
			e.sps = append(e.sps[:0], unit...)
		case 8:
			e.pps = append(e.pps[:0], unit...)
		default:
			payload = binary.BigEndian.AppendUint32(payload, uint32(len(unit)))
			payload = append(payload, unit...)
		}
	}
	if len(e.sps) == 0 || len(e.pps) == 0 || len(e.sps) > 65535 || len(e.pps) > 65535 || len(payload) == 0 ||
		4+len(e.sps)+len(e.pps)+len(payload) > maxVideoPart {
		return nil, errors.New("invalid or oversized software H.264 access unit")
	}
	result := make([]byte, 0, 4+len(e.sps)+len(e.pps)+len(payload))
	result = binary.BigEndian.AppendUint16(result, uint16(len(e.sps)))
	result = binary.BigEndian.AppendUint16(result, uint16(len(e.pps)))
	result = append(result, e.sps...)
	result = append(result, e.pps...)
	return append(result, payload...), nil
}

type goDecoder struct {
	codec      *go264.Decoder
	width      int
	height     int
	parameters []byte
}

func newDecoder(width, height int) (frameDecoder, error) {
	decoder := go264.NewDecoderWithConfig(go264.DecoderConfig{ForceSoftware: true, Width: width, Height: height,
		Limits: go264.DecoderLimits{MaxFrameMBs: ((width + 15) / 16) * ((height + 15) / 16), MaxNALBytes: maxVideoPart}})
	return &goDecoder{codec: decoder, width: width, height: height}, nil
}

func (d *goDecoder) Close() { _ = d.codec.Close() }

func (d *goDecoder) Decode(ctx context.Context, packet []byte) (*image.RGBA, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	if len(packet) < 4 {
		return nil, errors.New("invalid H.264 access unit")
	}
	spsEnd := 4 + int(binary.BigEndian.Uint16(packet[:2]))
	ppsEnd := spsEnd + int(binary.BigEndian.Uint16(packet[2:4]))
	if spsEnd == 4 || ppsEnd == spsEnd || ppsEnd >= len(packet) {
		return nil, errors.New("invalid H.264 parameter set sizes")
	}
	const start = "\x00\x00\x00\x01"
	var data []byte
	if !bytes.Equal(packet[:ppsEnd], d.parameters) {
		data = append(data, start...)
		data = append(data, packet[4:spsEnd]...)
		data = append(data, start...)
		data = append(data, packet[spsEnd:ppsEnd]...)
		d.parameters = append(d.parameters[:0], packet[:ppsEnd]...)
	}
	for unit := packet[ppsEnd:]; len(unit) > 0; {
		if len(unit) < 4 {
			return nil, errors.New("truncated H.264 unit header")
		}
		size := int(binary.BigEndian.Uint32(unit))
		if size < 1 || size > len(unit)-4 {
			return nil, errors.New("truncated H.264 access unit")
		}
		data = append(data, start...)
		data = append(data, unit[4:4+size]...)
		unit = unit[4+size:]
	}
	frames, err := d.codec.Decode(data)
	if err != nil {
		return nil, err
	}
	// SuperFlow delivers complete access units in display order. Drain this
	// picture without discarding reference frames needed by later packets.
	tail, err := d.codec.Flush()
	if err != nil {
		return nil, err
	}
	frames = append(frames, tail...)
	if len(frames) == 0 {
		return nil, nil
	}
	frame := frames[len(frames)-1]
	if frame.Width != d.width || frame.Height != d.height {
		return nil, errors.New("unexpected decoded H.264 dimensions")
	}
	rect := image.Rect(0, 0, d.width, d.height)
	yuv := &image.YCbCr{Y: frame.Y, Cb: frame.Cb, Cr: frame.Cr, YStride: frame.StrideY, CStride: frame.StrideC,
		SubsampleRatio: image.YCbCrSubsampleRatio420, Rect: rect}
	rgba := image.NewRGBA(rect)
	draw.Copy(rgba, image.Point{}, yuv, rect, draw.Src, nil)
	return rgba, nil
}
