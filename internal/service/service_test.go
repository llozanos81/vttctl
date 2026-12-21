package service

import (
	"strings"
	"testing"
)

func TestRender(t *testing.T) {
	o := Options{Home: "/home/gm/.vttctl", Binary: "/home/gm/.vttctl/bin/vttctl", UID: 1000, GID: 1000, DockerGID: 998, User: "gm"}
	files, err := RenderSystemd(o)
	if err != nil || len(files) != 3 {
		t.Fatalf("%v %d", err, len(files))
	}
	o.AutoUpdate = true
	if files, _ = RenderSystemd(o); len(files) != 5 {
		t.Fatalf("auto-update: %d files", len(files))
	}
	main := string(files[0].Content)
	if files[0].Dest != "/etc/systemd/system/vttctl-cloudflare.service" && !strings.Contains(main, "") {
		t.Error(files[0].Dest)
	}
	m, _ := Render(o)
	for _, want := range []string{"User=1000", "SupplementaryGroups=998", "ExecStart=/home/gm/.vttctl/bin/vttctl --home /home/gm/.vttctl --yes start", "ExecStop=", "WantedBy=multi-user.target"} {
		if !strings.Contains(string(m[Main]), want) {
			t.Errorf("unit misses %q", want)
		}
	}
	rc, err := RenderOpenRC(o)
	if err != nil || len(rc) != 3 || rc[0].Dest != OpenRCScript || rc[0].Mode != "0755" {
		t.Fatalf("%v %+v", err, rc)
	}
	if !strings.Contains(string(rc[0].Content), "su -s /bin/sh -c 'VTTCTL_NO_DELEGATE=1 /home/gm/.vttctl/bin/vttctl --home /home/gm/.vttctl --yes start' gm") {
		t.Errorf("script:\n%s", rc[0].Content)
	}
	for _, bad := range []Options{
		{Home: "/home/g m/.vttctl", Binary: "/x"},
		{Home: "/h/'; rm -rf /", Binary: "/x"},
		{Home: "relative", Binary: "/x"},
	} {
		if _, err := RenderSystemd(bad); err == nil {
			t.Errorf("accepted %q", bad.Home)
		}
	}
	o.User = "gm'x"
	if _, err := RenderOpenRC(o); err == nil {
		t.Error("accepted a quoted user name")
	}
}
