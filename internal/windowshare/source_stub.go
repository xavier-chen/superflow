//go:build !linux && (!darwin || !desktop || ci)

package windowshare

import "context"

func CanShare() bool                                     { return false }
func Targets(context.Context) ([]Target, error)          { return nil, ErrUnavailable }
func Open(context.Context, Target, bool) (Source, error) { return nil, ErrUnavailable }
