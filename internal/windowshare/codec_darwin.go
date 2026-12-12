//go:build darwin

package windowshare

import (
	"bytes"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"image"
	"runtime"
	"sync"
	"sync/atomic"
	"unsafe"

	"github.com/ebitengine/purego"
	"github.com/ebitengine/purego/objc"
)

const (
	codecAVC   = 0x61766331 // avc1
	pixelBGRA  = 0x42475241 // BGRA
	readPixels = 1
)

type mediaTime struct {
	value int64
	scale int32
	flags uint32
	epoch int64
}

type videoSize struct{ width, height int32 }

type videoAPI struct {
	release      func(uintptr)
	string       func(uintptr, string, uint32) uintptr
	createPixel  func(uintptr, uint, uint, uint32, uintptr, *uintptr) int32
	pixelLock    func(uintptr, uint64) int32
	pixelUnlock  func(uintptr, uint64) int32
	pixelData    func(uintptr) unsafe.Pointer
	pixelStride  func(uintptr) uint
	pixelWidth   func(uintptr) uint
	pixelHeight  func(uintptr) uint
	pixelFormat  func(uintptr) uint32
	createEnc    func(uintptr, int32, int32, uint32, uintptr, uintptr, uintptr, uintptr, uintptr, *uintptr) int32
	property     func(uintptr, uintptr, uintptr) int32
	prepare      func(uintptr) int32
	encode       func(uintptr, uintptr, mediaTime, mediaTime, uintptr, uintptr, *uint32) int32
	complete     func(uintptr, mediaTime) int32
	closeEnc     func(uintptr)
	sampleFormat func(uintptr) uintptr
	sampleData   func(uintptr) uintptr
	parameterSet func(uintptr, uint, **byte, *uint, *uint, *int32) int32
	blockLen     func(uintptr) uint
	blockRead    func(uintptr, uint, uint, *byte) int32
	blockCreate  func(uintptr, uintptr, uint, uintptr, uintptr, uint, uint, uint32, *uintptr) int32
	blockWrite   func(*byte, uintptr, uint, uint) int32
	sampleCreate func(uintptr, uintptr, uintptr, int, int, uintptr, int, *uint, *uintptr) int32
	createFormat func(uintptr, uint, *[2]*byte, *[2]uint, int32, *uintptr) int32
	dimensions   func(uintptr) videoSize
	createDec    func(uintptr, uintptr, uintptr, uintptr, *videoCallback, *uintptr) int32
	decode       func(uintptr, uintptr, uint32, uintptr, *uint32) int32
	wait         func(uintptr) int32
	closeDec     func(uintptr)
}

type videoCallback struct{ fn, ref uintptr }

var (
	vt             videoAPI
	videoOnce      sync.Once
	videoErr       error
	encodeCallback uintptr
	decodeCallback uintptr
	videoJobs      sync.Map
	nextVideoJob   atomic.Uintptr
)

func loadVideo() error {
	videoOnce.Do(func() {
		defer func() {
			if value := recover(); value != nil {
				videoErr = fmt.Errorf("VideoToolbox APIs: %v", value)
			}
		}()
		for _, name := range []string{"Foundation", "CoreVideo", "CoreMedia", "VideoToolbox"} {
			if _, err := purego.Dlopen("/System/Library/Frameworks/"+name+".framework/"+name, purego.RTLD_NOW|purego.RTLD_GLOBAL); err != nil {
				videoErr = err
				return
			}
		}
		for _, symbol := range []struct {
			fn   any
			name string
		}{
			{&vt.release, "CFRelease"},
			{&vt.string, "CFStringCreateWithCString"},
			{&vt.createPixel, "CVPixelBufferCreate"},
			{&vt.pixelLock, "CVPixelBufferLockBaseAddress"},
			{&vt.pixelUnlock, "CVPixelBufferUnlockBaseAddress"},
			{&vt.pixelData, "CVPixelBufferGetBaseAddress"},
			{&vt.pixelStride, "CVPixelBufferGetBytesPerRow"},
			{&vt.pixelWidth, "CVPixelBufferGetWidth"},
			{&vt.pixelHeight, "CVPixelBufferGetHeight"},
			{&vt.pixelFormat, "CVPixelBufferGetPixelFormatType"},
			{&vt.createEnc, "VTCompressionSessionCreate"},
			{&vt.property, "VTSessionSetProperty"},
			{&vt.prepare, "VTCompressionSessionPrepareToEncodeFrames"},
			{&vt.encode, "VTCompressionSessionEncodeFrame"},
			{&vt.complete, "VTCompressionSessionCompleteFrames"},
			{&vt.closeEnc, "VTCompressionSessionInvalidate"},
			{&vt.sampleFormat, "CMSampleBufferGetFormatDescription"},
			{&vt.sampleData, "CMSampleBufferGetDataBuffer"},
			{&vt.parameterSet, "CMVideoFormatDescriptionGetH264ParameterSetAtIndex"},
			{&vt.blockLen, "CMBlockBufferGetDataLength"},
			{&vt.blockRead, "CMBlockBufferCopyDataBytes"},
			{&vt.blockCreate, "CMBlockBufferCreateWithMemoryBlock"},
			{&vt.blockWrite, "CMBlockBufferReplaceDataBytes"},
			{&vt.sampleCreate, "CMSampleBufferCreateReady"},
			{&vt.createFormat, "CMVideoFormatDescriptionCreateFromH264ParameterSets"},
			{&vt.dimensions, "CMVideoFormatDescriptionGetDimensions"},
			{&vt.createDec, "VTDecompressionSessionCreate"},
			{&vt.decode, "VTDecompressionSessionDecodeFrame"},
			{&vt.wait, "VTDecompressionSessionWaitForAsynchronousFrames"},
			{&vt.closeDec, "VTDecompressionSessionInvalidate"},
		} {
			purego.RegisterLibFunc(symbol.fn, purego.RTLD_DEFAULT, symbol.name)
		}
		encodeCallback = purego.NewCallback(acceptEncoded)
		decodeCallback = purego.NewCallback(acceptDecoded)
	})
	return videoErr
}

func CodecAvailable() bool { return loadVideo() == nil }

func videoStatus(operation string, status int32) error {
	if status == 0 {
		return nil
	}
	return fmt.Errorf("VideoToolbox %s (OSStatus %d)", operation, status)
}

func videoPool() func() {
	pool := objc.ID(objc.GetClass("NSAutoreleasePool")).Send(objc.RegisterName("new"))
	return func() { pool.Send(objc.RegisterName("drain")) }
}

type vtEncoder struct {
	session, pixel uintptr
	width, height  int
	pts            int64
}

func newEncoder(width, height int) (frameEncoder, error) {
	if err := loadVideo(); err != nil {
		return nil, err
	}
	e := &vtEncoder{width: width, height: height}
	if err := videoStatus("create encoder", vt.createEnc(0, int32(width), int32(height), codecAVC, 0, 0, 0, encodeCallback, 0, &e.session)); err != nil {
		return nil, err
	}
	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	defer videoPool()()
	number := objc.ID(objc.GetClass("NSNumber"))
	properties := []struct {
		key   string
		value objc.ID
	}{
		{"RealTime", number.Send(objc.RegisterName("numberWithBool:"), true)},
		{"AllowFrameReordering", number.Send(objc.RegisterName("numberWithBool:"), false)},
		{"ExpectedFrameRate", number.Send(objc.RegisterName("numberWithInt:"), int32(frameRate))},
		{"MaxKeyFrameInterval", number.Send(objc.RegisterName("numberWithInt:"), int32(2*frameRate))},
		{"AverageBitRate", number.Send(objc.RegisterName("numberWithInt:"), int32(min(12_000_000, max(450_000, width*height*3))))},
	}
	for _, property := range properties {
		key := vt.string(0, property.key, 0x08000100)
		status := vt.property(e.session, key, uintptr(property.value))
		vt.release(key)
		if err := videoStatus("set "+property.key, status); err != nil {
			e.Close()
			return nil, err
		}
	}
	if err := videoStatus("prepare encoder", vt.prepare(e.session)); err != nil {
		e.Close()
		return nil, err
	}
	return e, nil
}

func (e *vtEncoder) Close() {
	if e.session != 0 {
		vt.closeEnc(e.session)
		vt.release(e.session)
		e.session = 0
	}
	if e.pixel != 0 {
		vt.release(e.pixel)
		e.pixel = 0
	}
}

func (e *vtEncoder) Encode(ctx context.Context, frame capturedFrame) ([]byte, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	pixel := frame.pixel
	if pixel == 0 {
		var err error
		pixel, err = e.copyFrame(frame.rgba)
		if err != nil {
			return nil, err
		}
	}
	job := &encodedFrame{}
	id := nextVideoJob.Add(1)
	videoJobs.Store(id, job)
	defer videoJobs.Delete(id)
	pts := mediaTime{value: e.pts, scale: frameRate, flags: 1}
	e.pts++
	duration := mediaTime{value: 1, scale: frameRate, flags: 1}
	var flags uint32
	if err := videoStatus("encode frame", vt.encode(e.session, pixel, pts, duration, 0, id, &flags)); err != nil {
		return nil, err
	}
	if err := videoStatus("complete frame", vt.complete(e.session, pts)); err != nil {
		return nil, err
	}
	return job.result()
}

func (e *vtEncoder) copyFrame(frame *image.RGBA) (uintptr, error) {
	if frame == nil || frame.Rect.Dx() != e.width || frame.Rect.Dy() != e.height ||
		frame.Stride != e.width*4 || len(frame.Pix) != e.width*e.height*4 {
		return 0, errors.New("screen capture returned an invalid frame size")
	}
	if e.pixel == 0 {
		if err := videoStatus("allocate input pixels", vt.createPixel(0, uint(e.width), uint(e.height), pixelBGRA, 0, &e.pixel)); err != nil {
			return 0, err
		}
	}
	pixels, stride, err := lockVideoPixels(e.pixel, e.width, e.height, 0)
	if err != nil {
		return 0, err
	}
	swapVideoChannels(pixels, stride, frame.Pix, frame.Stride, e.width, e.height)
	vt.pixelUnlock(e.pixel, 0)
	return e.pixel, nil
}

type encodedFrame struct {
	mu   sync.Mutex
	data []byte
	err  error
}

func (f *encodedFrame) result() ([]byte, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.data, f.err
}

func acceptEncoded(_ uintptr, id uintptr, status int32, _ uint32, sample uintptr) {
	value, ok := videoJobs.Load(id)
	if !ok {
		return
	}
	f := value.(*encodedFrame)
	f.mu.Lock()
	defer f.mu.Unlock()
	f.err = videoStatus("produce compressed frame", status)
	if f.err == nil && sample != 0 {
		f.data, f.err = packSample(sample)
	}
}

// A video message holds one AVCC access unit preceded by its length-prefixed SPS and PPS.
func packSample(sample uintptr) ([]byte, error) {
	format := vt.sampleFormat(sample)
	var sps, pps *byte
	var spsSize, ppsSize uint
	var nalWidth int32
	if err := videoStatus("read H.264 SPS", vt.parameterSet(format, 0, &sps, &spsSize, nil, &nalWidth)); err != nil {
		return nil, err
	}
	if err := videoStatus("read H.264 PPS", vt.parameterSet(format, 1, &pps, &ppsSize, nil, nil)); err != nil {
		return nil, err
	}
	if sps == nil || pps == nil || spsSize == 0 || ppsSize == 0 || spsSize > 65535 || ppsSize > 65535 || nalWidth != 4 {
		return nil, errors.New("invalid VideoToolbox H.264 parameter sets")
	}
	block := vt.sampleData(sample)
	if block == 0 {
		return nil, errors.New("VideoToolbox produced an empty H.264 frame")
	}
	size := vt.blockLen(block)
	header := 4 + spsSize + ppsSize
	if size == 0 || size > maxVideoPart-header {
		return nil, errors.New("VideoToolbox H.264 frame exceeds the size limit")
	}
	data := make([]byte, header+size)
	binary.BigEndian.PutUint16(data[:2], uint16(spsSize))
	binary.BigEndian.PutUint16(data[2:4], uint16(ppsSize))
	copy(data[4:], unsafe.Slice(sps, spsSize))
	copy(data[4+spsSize:], unsafe.Slice(pps, ppsSize))
	if err := videoStatus("read H.264 frame", vt.blockRead(block, 0, size, &data[header])); err != nil {
		return nil, err
	}
	return data, nil
}

type vtDecoder struct {
	session, format uintptr
	parameters      []byte
	width, height   int
}

func newDecoder(width, height int) (frameDecoder, error) {
	if err := loadVideo(); err != nil {
		return nil, err
	}
	return &vtDecoder{width: width, height: height}, nil
}

func (d *vtDecoder) configure(header, sps, pps []byte) error {
	if bytes.Equal(d.parameters, header) {
		return nil
	}
	d.Close()
	pointers := [2]*byte{&sps[0], &pps[0]}
	lengths := [2]uint{uint(len(sps)), uint(len(pps))}
	status := vt.createFormat(0, 2, &pointers, &lengths, 4, &d.format)
	runtime.KeepAlive(header)
	if err := videoStatus("interpret H.264 format", status); err != nil {
		return err
	}
	if vt.dimensions(d.format) != (videoSize{int32(d.width), int32(d.height)}) {
		return errors.New("H.264 dimensions differ from the announced layout")
	}

	runtime.LockOSThread()
	defer runtime.UnlockOSThread()
	defer videoPool()()
	key := vt.string(0, "PixelFormatType", 0x08000100)
	defer vt.release(key)
	value := objc.ID(objc.GetClass("NSNumber")).Send(objc.RegisterName("numberWithUnsignedInt:"), uint32(pixelBGRA))
	attrs := objc.ID(objc.GetClass("NSDictionary")).Send(objc.RegisterName("dictionaryWithObject:forKey:"), value, objc.ID(key))
	callback := videoCallback{fn: decodeCallback}
	if err := videoStatus("create decoder", vt.createDec(0, d.format, 0, uintptr(attrs), &callback, &d.session)); err != nil {
		return err
	}
	d.parameters = bytes.Clone(header)
	return nil
}

func (d *vtDecoder) Close() {
	if d.session != 0 {
		vt.closeDec(d.session)
		vt.release(d.session)
		d.session = 0
	}
	if d.format != 0 {
		vt.release(d.format)
		d.format = 0
	}
	d.parameters = nil
}

func (d *vtDecoder) Decode(ctx context.Context, packet []byte) (*image.RGBA, error) {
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
	if err := d.configure(packet[:ppsEnd], packet[4:spsEnd], packet[spsEnd:ppsEnd]); err != nil {
		return nil, err
	}
	data := packet[ppsEnd:]
	length := uint(len(data))
	var block, sample uintptr
	if err := videoStatus("allocate H.264 frame", vt.blockCreate(0, 0, length, 0, 0, 0, length, 0, &block)); err != nil {
		return nil, err
	}
	defer vt.release(block)
	if err := videoStatus("copy H.264 frame", vt.blockWrite(&data[0], block, 0, length)); err != nil {
		return nil, err
	}
	if err := videoStatus("prepare H.264 frame", vt.sampleCreate(0, block, d.format, 1, 0, 0, 1, &length, &sample)); err != nil {
		return nil, err
	}
	defer vt.release(sample)
	job := &decodedFrame{width: d.width, height: d.height}
	id := nextVideoJob.Add(1)
	videoJobs.Store(id, job)
	defer videoJobs.Delete(id)
	var flags uint32
	if err := videoStatus("decode frame", vt.decode(d.session, sample, 0, id, &flags)); err != nil {
		return nil, err
	}
	if err := videoStatus("complete decode", vt.wait(d.session)); err != nil {
		return nil, err
	}
	job.mu.Lock()
	defer job.mu.Unlock()
	return job.image, job.err
}

type decodedFrame struct {
	mu            sync.Mutex
	width, height int
	image         *image.RGBA
	err           error
}

func acceptDecoded(_ uintptr, id uintptr, status int32, _ uint32, pixel uintptr) {
	value, ok := videoJobs.Load(id)
	if !ok {
		return
	}
	f := value.(*decodedFrame)
	f.mu.Lock()
	defer f.mu.Unlock()
	f.err = videoStatus("produce decoded frame", status)
	if f.err != nil || pixel == 0 {
		return
	}
	pixels, stride, err := lockVideoPixels(pixel, f.width, f.height, readPixels)
	if err != nil {
		f.err = err
		return
	}
	defer vt.pixelUnlock(pixel, readPixels)
	f.image = image.NewRGBA(image.Rect(0, 0, f.width, f.height))
	swapVideoChannels(f.image.Pix, f.image.Stride, pixels, stride, f.width, f.height)
}

func lockVideoPixels(pixel uintptr, width, height int, mode uint64) ([]byte, int, error) {
	if vt.pixelWidth(pixel) != uint(width) || vt.pixelHeight(pixel) != uint(height) || vt.pixelFormat(pixel) != pixelBGRA {
		return nil, 0, errors.New("unexpected VideoToolbox pixel format or dimensions")
	}
	if err := videoStatus("lock pixel buffer", vt.pixelLock(pixel, mode)); err != nil {
		return nil, 0, err
	}
	data := vt.pixelData(pixel)
	stride := vt.pixelStride(pixel)
	if data == nil || stride < uint(4*width) || stride > uint(8*MaxSide) {
		vt.pixelUnlock(pixel, mode)
		return nil, 0, errors.New("invalid VideoToolbox pixel buffer")
	}
	return unsafe.Slice((*byte)(data), stride*uint(height)), int(stride), nil
}

func swapVideoChannels(dst []byte, dstStride int, src []byte, srcStride, width, height int) {
	for y := 0; y < height; y++ {
		row := dst[y*dstStride : y*dstStride+width*4]
		input := src[y*srcStride : y*srcStride+width*4]
		for x := 0; x < len(row); x += 4 {
			row[x], row[x+1], row[x+2], row[x+3] = input[x+2], input[x+1], input[x], input[x+3]
		}
	}
}
