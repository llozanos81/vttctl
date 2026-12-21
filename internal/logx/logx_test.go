package logx

import (
	"bytes"
	"testing"
	"time"
)

func TestLines(t *testing.T) {
	var b bytes.Buffer
	l := New(&b, false, false)
	l.Now = func() time.Time { return time.Date(2026, 1, 2, 3, 4, 5, 0, time.UTC) }
	l.Debugf("hidden")
	l.Infof("hello %d", 1)
	l.Warnf("careful")
	l.Errorf("broken")
	l.OKf("done")
	want := "[2026-01-02 03:04:05] [INFO] * hello 1\n" +
		"[2026-01-02 03:04:05] [WARN] * careful\n" +
		"[2026-01-02 03:04:05] [ERROR] * broken\n" +
		"[2026-01-02 03:04:05] [INFO] * done [OK]\n"
	if b.String() != want {
		t.Errorf("got:\n%s\nwant:\n%s", b.String(), want)
	}
}

func TestDebugAndColor(t *testing.T) {
	var b bytes.Buffer
	l := New(&b, true, true)
	l.Debugf("shown")
	if got := b.String(); !bytes.Contains([]byte(got), []byte("[DEBUG] "+cyan+"*"+reset+" shown")) {
		t.Errorf("unexpected debug line %q", got)
	}
}
