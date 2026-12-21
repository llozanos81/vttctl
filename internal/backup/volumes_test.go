package backup

import "testing"

func TestDiff(t *testing.T) {
	dev := Contents{
		Worlds:  []World{{ID: "w1", CoreVersion: "14.360"}, {ID: "new"}},
		Systems: []Package{{ID: "dnd5e", Version: "5.1"}},
		Modules: []Package{{ID: "same", Version: "1"}},
	}
	prod := Contents{
		Worlds:  []World{{ID: "w1", CoreVersion: "13.351"}, {ID: "gone", CoreVersion: "13.351"}},
		Systems: []Package{{ID: "dnd5e", Version: "4.4"}},
		Modules: []Package{{ID: "same", Version: "1"}},
	}
	got := Diff(dev, prod)
	want := []Change{
		{"world", "gone", "", "13.351"}, {"world", "new", "?", ""}, {"world", "w1", "14.360", "13.351"},
		{"system", "dnd5e", "5.1", "4.4"},
	}
	if len(got) != len(want) {
		t.Fatalf("%+v", got)
	}
	for i := range want {
		if got[i] != want[i] {
			t.Errorf("%d: %+v want %+v", i, got[i], want[i])
		}
	}
}
