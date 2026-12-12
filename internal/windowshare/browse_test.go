package windowshare

import (
	"slices"
	"testing"
)

func TestOfferedTargetsKeepWindowsAndDisplaysSeparate(t *testing.T) {
	display := Target{ID: 1, Whole: true}
	window := Target{ID: 2, Title: "Notes", PID: 7}
	all := make([]Target, maxTargets, maxTargets+2)
	for i := range all {
		all[i] = Target{ID: uint32(i + 10), Whole: true}
	}
	all = append(all, window, Target{ID: 3, Title: "\n"})
	if got := OfferedTargets(all, ApplicationWindows); !slices.Equal(got, []Target{window}) {
		t.Fatalf("window picker offered unexpected sources: %+v", got)
	}
	if got := OfferedTargets([]Target{window, display}, Displays); !slices.Equal(got, []Target{display}) {
		t.Fatalf("desktop picker offered unexpected sources: %+v", got)
	}
	if ApplicationWindows.matches(true) || Displays.matches(false) {
		t.Fatal("a viewer would accept the other source type")
	}
}

func TestBrowseKindPreservesEarlierPreviews(t *testing.T) {
	for _, item := range []struct {
		request string
		want    TargetKind
	}{{"true", AllTargets}, {`"window"`, ApplicationWindows}, {`"display"`, Displays}} {
		got, err := parseBrowseKind([]byte(item.request))
		if err != nil || got != item.want {
			t.Fatalf("browse request %s returned %q, %v", item.request, got, err)
		}
	}
	if _, err := parseBrowseKind([]byte(`"invalid"`)); err == nil {
		t.Fatal("accepted unknown source scope")
	}
}
