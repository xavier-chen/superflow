//go:build linux

package windowshare

import (
	"errors"

	"github.com/jezek/xgb"
	"github.com/jezek/xgb/shm"
	"github.com/jezek/xgb/xproto"
	"golang.org/x/sys/unix"
)

type xSharedImage struct {
	segment shm.Seg
	pixels  []byte
}

func openSharedImage(conn *xgb.Conn, size int) (*xSharedImage, error) {
	id, err := unix.SysvShmGet(unix.IPC_PRIVATE, size, unix.IPC_CREAT|0o600)
	if err != nil {
		return nil, err
	}
	// Once the local X server attaches, mark the segment for automatic
	// removal when the last attachment ends, including on process exit.
	defer func() { _, _ = unix.SysvShmCtl(id, unix.IPC_RMID, nil) }()
	pixels, err := unix.SysvShmAttach(id, 0, 0)
	if err != nil {
		return nil, err
	}
	segment, err := shm.NewSegId(conn)
	if err == nil {
		err = shm.AttachChecked(conn, segment, uint32(id), false).Check()
	}
	if err != nil {
		_ = unix.SysvShmDetach(pixels)
		return nil, err
	}
	return &xSharedImage{segment: segment, pixels: pixels}, nil
}

func (s *xSharedImage) close(conn *xgb.Conn) {
	shm.Detach(conn, s.segment)
	_ = unix.SysvShmDetach(s.pixels)
}

func (s *xSource) readPixels(drawable xproto.Drawable, w, h int) ([]byte, error) {
	size := w * h * 4
	if s.useSharedImage {
		if s.sharedImage != nil && len(s.sharedImage.pixels) < size {
			s.sharedImage.close(s.conn)
			s.sharedImage = nil
		}
		var err error
		if s.sharedImage == nil {
			s.sharedImage, err = openSharedImage(s.conn, size)
		}
		if err == nil {
			reply, err := shm.GetImage(s.conn, drawable, 0, 0, uint16(w), uint16(h),
				^uint32(0), xproto.ImageFormatZPixmap, s.sharedImage.segment, 0).Reply()
			if err == nil && reply != nil && int(reply.Size) == size && (reply.Depth == 24 || reply.Depth == 32) {
				return s.sharedImage.pixels[:size], nil
			}
			s.sharedImage.close(s.conn)
			s.sharedImage = nil
		}
		s.useSharedImage = false
	}
	image, err := xproto.GetImage(s.conn, xproto.ImageFormatZPixmap, drawable, 0, 0, uint16(w), uint16(h), ^uint32(0)).Reply()
	if err != nil {
		return nil, err
	}
	if image == nil || len(image.Data) != size || (image.Depth != 24 && image.Depth != 32) {
		return nil, errors.New("unsupported X11 pixel format")
	}
	return image.Data, nil
}
