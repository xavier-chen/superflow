package windowshare

import (
	"encoding/json"
	"errors"
	"slices"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/quic-go/quic-go"
)

const maxTargets = 64

type TargetKind string

const (
	ApplicationWindows TargetKind = "window"
	Displays           TargetKind = "display"
	AllTargets         TargetKind = "all"
)

func (kind TargetKind) matches(whole bool) bool {
	return kind == AllTargets || kind == Displays && whole || kind == ApplicationWindows && !whole
}

func (kind TargetKind) Filter(targets []Target) []Target {
	result := make([]Target, 0, len(targets))
	for _, target := range targets {
		if kind.matches(target.Whole) {
			result = append(result, target)
		}
	}
	return result
}

type TargetRequest struct {
	ID      uint32
	Control bool
	Resize  bool
}

func boundedTitle(title string) string {
	clean := make([]rune, 0, min(len(title), 96))
	for _, r := range title {
		if unicode.IsControl(r) || unicode.In(r, unicode.Cf) {
			continue
		}
		clean = append(clean, r)
		if len(clean) >= 96 {
			break
		}
	}
	return string(clean)
}

func ReadOpening(stream *quic.Stream) (Offer, TargetKind, error) {
	_ = stream.SetReadDeadline(time.Now().Add(4 * time.Second))
	part, body, err := readPart(stream)
	if err != nil {
		return Offer{}, "", err
	}
	if part == partBrowse {
		kind, err := parseBrowseKind(body)
		return Offer{}, kind, err
	}
	offer, err := parseOffer(part, body)
	return offer, "", err
}

func parseBrowseKind(body []byte) (TargetKind, error) {
	if string(body) == "true" {
		return AllTargets, nil
	}
	var kind TargetKind
	if json.Unmarshal(body, &kind) != nil || (kind != ApplicationWindows && kind != Displays) {
		return "", errors.New("invalid screen sharing source type")
	}
	return kind, nil
}

func Browse(stream *quic.Stream, kind TargetKind) ([]Target, error) {
	var request any = kind
	if kind == AllTargets {
		request = true // Earlier previews expect this form.
	}
	if err := writeJSON(stream, partBrowse, request); err != nil {
		return nil, err
	}
	timeout := 12 * time.Second
	if kind == AllTargets {
		timeout = 45 * time.Second
	}
	_ = stream.SetReadDeadline(time.Now().Add(timeout))
	part, body, err := readPart(stream)
	if err != nil {
		return nil, err
	}
	if part == partStatus {
		return nil, sourceError(body)
	}
	var targets []Target
	if part != partTargets || json.Unmarshal(body, &targets) != nil || len(targets) > maxTargets {
		return nil, errors.New("invalid remote window list")
	}
	if targets == nil {
		return nil, ErrRejected
	}
	ids := make(map[uint32]struct{}, len(targets))
	for _, target := range targets {
		if _, found := ids[target.ID]; found || target.ID == 0 || len(target.Title) > 384 ||
			!utf8.ValidString(target.Title) || !target.Whole && target.Title == "" {
			return nil, errors.New("invalid remote window information")
		}
		ids[target.ID] = struct{}{}
	}
	return targets, nil
}

func SendSourceError(stream *quic.Stream, err error) error {
	code := "declined"
	switch {
	case errors.Is(err, ErrPermission):
		code = "permission"
	case errors.Is(err, ErrBusy):
		code = "busy"
	case errors.Is(err, ErrClosed):
		code = "closed"
	case errors.Is(err, ErrUnavailable):
		code = "unavailable"
	}
	return writeJSON(stream, partStatus, code)
}

func sourceError(body []byte) error {
	var code string
	_ = json.Unmarshal(body, &code)
	switch code {
	case "permission":
		return ErrPermission
	case "busy":
		return ErrBusy
	case "closed":
		return ErrClosed
	case "unavailable":
		return ErrUnavailable
	default:
		return ErrRejected
	}
}

// OfferedTargets returns the exact entries the peer can select. Keep local
// metadata such as the window's owner PID to validate the target at capture.
func OfferedTargets(targets []Target, kind TargetKind) []Target {
	selected := kind.Filter(targets)
	selected = slices.DeleteFunc(selected, func(target Target) bool {
		return target.ID == 0 || (!target.Whole && boundedTitle(target.Title) == "")
	})
	return selected[:min(len(selected), maxTargets)]
}

func SendTargets(stream *quic.Stream, targets []Target) error {
	if targets == nil {
		return writeJSON(stream, partTargets, nil)
	}
	list := slices.Clone(targets)
	for i := range list {
		list[i].PID = 0
		list[i].Title = boundedTitle(list[i].Title)
	}
	return writeJSON(stream, partTargets, list)
}

func RequestTarget(stream *quic.Stream, request TargetRequest, kind TargetKind) (Offer, error) {
	if err := writeJSON(stream, partTarget, request); err != nil {
		return Offer{}, err
	}
	offer, err := ReadOffer(stream)
	if err != nil {
		return Offer{}, err
	}
	if !kind.matches(offer.Desktop) {
		return Offer{}, errors.New("received the wrong screen sharing source type")
	}
	return offer, nil
}

func ReadTargetRequest(stream *quic.Stream) (TargetRequest, error) {
	_ = stream.SetReadDeadline(time.Now().Add(75 * time.Second))
	kind, body, err := readPart(stream)
	if err != nil {
		return TargetRequest{}, err
	}
	var request TargetRequest
	if kind != partTarget || json.Unmarshal(body, &request) != nil || request.ID == 0 || request.Resize && !request.Control {
		return TargetRequest{}, errors.New("invalid remote window selection")
	}
	return request, nil
}
