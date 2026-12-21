// Package cloudflare keeps the list of Cloudflare's proxy addresses and
// renders the nginx and Traefik rules that accept connections only from
// them (CLOUDFLARE_ONLY).
//
// With a DNS record proxied by Cloudflare, Cloudflare terminates HTTPS and
// connects to this server over HTTP. Restricting the published port to its
// addresses keeps scanners and attackers from bypassing Cloudflare (its WAF,
// rate limits and DDoS protection) by connecting to the server directly.
package cloudflare

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/netip"
	"os"
	"strings"
	"time"
)

// APIURL lists Cloudflare's IPv4 and IPv6 ranges.
// https://developers.cloudflare.com/fundamentals/concepts/cloudflare-ip-addresses/
const APIURL = "https://api.cloudflare.com/client/v4/ips"

// Default is Cloudflare's published list when this vttctl was released. It
// is used until `vttctl cloudflare update` saves a newer one.
var Default = []string{
	"173.245.48.0/20", "103.21.244.0/22", "103.22.200.0/22", "103.31.4.0/22",
	"141.101.64.0/18", "108.162.192.0/18", "190.93.240.0/20", "188.114.96.0/20",
	"197.234.240.0/22", "198.41.128.0/17", "162.158.0.0/15", "104.16.0.0/13",
	"104.24.0.0/14", "172.64.0.0/13", "131.0.72.0/22",
	"2400:cb00::/32", "2606:4700::/32", "2803:f800::/32", "2405:b500::/32",
	"2405:8100::/32", "2a06:98c0::/29", "2c0f:f248::/32",
}

// Local are always accepted with CLOUDFLARE_ONLY: this server (the CLI and
// admin jobs reach nginx through Docker's port proxy, whose address is on
// a private bridge network), the LAN or VPN, and CGNAT ranges such as
// Tailscale's. None of them is routable from the internet.
var Local = []string{
	"127.0.0.0/8", "10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "100.64.0.0/10",
	"::1/128", "fc00::/7", "fe80::/10",
}

// Limits on a list, so that a broken download or a typo cannot open the
// server to the whole internet or produce a huge config.
const (
	maxRanges = 200
	minBitsV4 = 8
	minBitsV6 = 16
)

// Parse validates a list of CIDR ranges. Blank lines and '#' comments are
// ignored; ranges may also be separated by commas or spaces.
func Parse(text string) ([]netip.Prefix, error) {
	var out []netip.Prefix
	seen := map[netip.Prefix]bool{}
	sc := bufio.NewScanner(strings.NewReader(text))
	for sc.Scan() {
		line, _, _ := strings.Cut(sc.Text(), "#")
		for _, f := range strings.FieldsFunc(line, func(r rune) bool { return r == ',' || r == ' ' || r == '\t' }) {
			p, err := netip.ParsePrefix(f)
			if err != nil {
				return nil, fmt.Errorf("%q is not a CIDR range such as 173.245.48.0/20", f)
			}
			p = p.Masked()
			if p.Addr().Is4() && p.Bits() < minBitsV4 || p.Addr().Is6() && p.Bits() < minBitsV6 {
				return nil, fmt.Errorf("%s is too wide (at least /%d for IPv4, /%d for IPv6)", p, minBitsV4, minBitsV6)
			}
			if !seen[p] {
				seen[p] = true
				out = append(out, p)
			}
		}
	}
	if err := sc.Err(); err != nil {
		return nil, err
	}
	if len(out) == 0 {
		return nil, errors.New("the list is empty")
	}
	if len(out) > maxRanges {
		return nil, fmt.Errorf("the list has %d ranges (at most %d)", len(out), maxRanges)
	}
	return out, nil
}

// List is the address list in use and where it came from.
type List struct {
	Ranges []netip.Prefix
	// Source is "built-in", "cloudflare" or "custom".
	Source string
	// Updated is when the list was saved; zero for the built-in list.
	Updated time.Time
}

// Strings returns the ranges as strings.
func (l List) Strings() []string {
	out := make([]string, len(l.Ranges))
	for i, p := range l.Ranges {
		out[i] = p.String()
	}
	return out
}

const headerPrefix = "# vttctl: "

// Load reads the saved list at path, or returns the built-in list if
// there is none.
func Load(path string) (List, error) {
	data, err := os.ReadFile(path) //nolint:gosec // vttctl's own file
	if errors.Is(err, os.ErrNotExist) {
		return builtin(), nil
	}
	if err != nil {
		return List{}, err
	}
	ranges, err := Parse(string(data))
	if err != nil {
		return List{}, fmt.Errorf("%s: %w", path, err)
	}
	l := List{Ranges: ranges, Source: "custom"}
	first, _, _ := strings.Cut(string(data), "\n")
	if rest, ok := strings.CutPrefix(first, headerPrefix); ok {
		src, when, _ := strings.Cut(rest, " ")
		l.Source = src
		if t, err := time.Parse(time.RFC3339, strings.TrimSpace(when)); err == nil {
			l.Updated = t
		}
	}
	return l, nil
}

func builtin() List {
	ranges, err := Parse(strings.Join(Default, "\n"))
	if err != nil {
		panic(err) // the built-in list is tested
	}
	return List{Ranges: ranges, Source: "built-in"}
}

// Format is the file content for a list saved from source at now.
func Format(ranges []netip.Prefix, source string, now time.Time) []byte {
	var b bytes.Buffer
	fmt.Fprintf(&b, "%s%s %s\n", headerPrefix, source, now.UTC().Format(time.RFC3339))
	b.WriteString("# Addresses allowed with CLOUDFLARE_ONLY=true. Edit with `vttctl cloudflare set`\n")
	b.WriteString("# or the /admin Settings tab; `vttctl cloudflare update` downloads Cloudflare's list.\n")
	for _, p := range ranges {
		b.WriteString(p.String() + "\n")
	}
	return b.Bytes()
}

// Fetch downloads Cloudflare's current list from url (APIURL).
func Fetch(ctx context.Context, client *http.Client, url string) ([]netip.Prefix, error) {
	ctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	defer cancel()
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, url, nil)
	if err != nil {
		return nil, err
	}
	req.Header.Set("Accept", "application/json")
	resp, err := client.Do(req)
	if err != nil {
		return nil, fmt.Errorf("download Cloudflare's address list: %w", err)
	}
	defer resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		return nil, fmt.Errorf("download Cloudflare's address list: %s", resp.Status)
	}
	var body struct {
		Success bool `json:"success"`
		Result  struct {
			IPv4 []string `json:"ipv4_cidrs"`
			IPv6 []string `json:"ipv6_cidrs"`
		} `json:"result"`
	}
	if err := json.NewDecoder(io.LimitReader(resp.Body, 1<<20)).Decode(&body); err != nil {
		return nil, fmt.Errorf("parse Cloudflare's address list: %w", err)
	}
	if !body.Success || len(body.Result.IPv4) == 0 {
		return nil, errors.New("cloudflare's API returned no IPv4 ranges")
	}
	return Parse(strings.Join(append(body.Result.IPv4, body.Result.IPv6...), "\n"))
}

// NginxHTTP is included in nginx's http context. It sets
// $vttctl_source_ok to 1 for connections nginx should serve, judged by the
// address that connected (not a forwarded header).
func NginxHTTP(enabled bool, ranges []netip.Prefix) []byte {
	var b bytes.Buffer
	b.WriteString("# Managed by vttctl (CLOUDFLARE_ONLY): rewritten by `vttctl start` and `vttctl cloudflare`.\n")
	b.WriteString("geo $realip_remote_addr $vttctl_source_ok {\n")
	if !enabled {
		b.WriteString("    default 1;\n}\n")
		return b.Bytes()
	}
	b.WriteString("    default 0;\n")
	for _, p := range Local {
		fmt.Fprintf(&b, "    %s 1;\n", p)
	}
	for _, p := range ranges {
		fmt.Fprintf(&b, "    %s 1;\n", p)
	}
	b.WriteString("}\n")
	return b.Bytes()
}

// NginxServer is included in the nginx server block. With CLOUDFLARE_ONLY
// it refuses other sources and takes the client address from
// CF-Connecting-IP, but only on connections from Cloudflare, so logs and
// the login lockout see the player's address.
func NginxServer(enabled bool, ranges []netip.Prefix) []byte {
	var b bytes.Buffer
	b.WriteString("# Managed by vttctl (CLOUDFLARE_ONLY): rewritten by `vttctl start` and `vttctl cloudflare`.\n")
	if !enabled {
		return b.Bytes()
	}
	for _, p := range ranges {
		fmt.Fprintf(&b, "set_real_ip_from %s;\n", p)
	}
	b.WriteString("real_ip_header CF-Connecting-IP;\n")
	b.WriteString("if ($vttctl_source_ok = 0) {\n    return 403 \"This server only accepts connections through Cloudflare.\\n\";\n}\n")
	return b.Bytes()
}
