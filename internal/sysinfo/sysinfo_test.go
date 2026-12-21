package sysinfo

import (
	"context"
	"fmt"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestSupportLevel(t *testing.T) {
	cases := []struct {
		id, version, arch, want string
	}{
		{"ubuntu", "26.04", "x86_64", Supported},
		{"ubuntu", "26.04", "aarch64", Supported},
		{"ubuntu", "24.04", "x86_64", Supported},
		{"ubuntu", "18.04", "x86_64", Unsupported},
		{"ubuntu", "28.04", "x86_64", NotTested},
		{"debian", "12", "x86_64", Supported},
		{"debian", "9", "x86_64", Unsupported},
		{"rocky", "9.2", "x86_64", Supported},
		{"centos", "7", "x86_64", Supported},
		{"arch", "", "x86_64", Supported},
		{"debian", "13", "aarch64", Supported},
		{"almalinux", "10.0", "x86_64", Supported},
		{"amzn", "2023", "aarch64", Supported},
		{"amzn", "2", "x86_64", Unsupported},
		{"fedora", "43", "x86_64", Supported},
		{"opensuse-leap", "15.6", "x86_64", Supported},
		{"alpine", "3.22.1", "aarch64", Supported},
		{"alpine", "3.18.0", "x86_64", Unsupported},
		{"gentoo", "2.17", "x86_64", NotTested},
		{"ubuntu", "26.04", "armv7l", Unsupported},
	}
	for _, tc := range cases {
		got := SupportLevel(OS{ID: tc.id, VersionID: tc.version}, tc.arch)
		if got != tc.want {
			t.Errorf("%s %s %s: got %s want %s", tc.id, tc.version, tc.arch, got, tc.want)
		}
	}
}

func TestParseOSRelease(t *testing.T) {
	o := ParseOSRelease(strings.NewReader(`PRETTY_NAME="Ubuntu 26.04 LTS"
NAME="Ubuntu"
VERSION_ID="26.04"
ID=ubuntu
`))
	if o.ID != "ubuntu" || o.VersionID != "26.04" || o.Name != "Ubuntu" || o.PrettyName != "Ubuntu 26.04 LTS" {
		t.Errorf("%+v", o)
	}
}

func TestProcParsers(t *testing.T) {
	if got := MemTotal(strings.NewReader("MemTotal:       16252928 kB\nMemFree: 1 kB\n")); got != "15.5 GiB" {
		t.Errorf("MemTotal=%s", got)
	}
	route := "Iface\tDestination\tGateway\nbr0\t0000A8C0\t00000000\neth0\t00000000\t0100A8C0\n"
	if got := DefaultRouteIface(strings.NewReader(route)); got != "eth0" {
		t.Errorf("iface=%s", got)
	}
}

func TestPublicIP(t *testing.T) {
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		fmt.Fprintln(w, "203.0.113.7")
	}))
	defer srv.Close()
	if got := PublicIP(context.Background(), srv.Client(), srv.URL); got != "203.0.113.7" {
		t.Errorf("got %s", got)
	}
	bad := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, _ *http.Request) {
		fmt.Fprintln(w, "<html>")
	}))
	defer bad.Close()
	if got := PublicIP(context.Background(), bad.Client(), bad.URL); got != "N/A" {
		t.Errorf("got %s", got)
	}
}
