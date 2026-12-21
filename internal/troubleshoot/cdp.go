package troubleshoot

import (
	"bufio"
	"context"
	"crypto/rand"
	"crypto/sha1" //nolint:gosec // required by the WebSocket handshake (RFC 6455), not for security
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"strings"
	"time"
)

// Viewport is the screenshot's size in CSS pixels.
const (
	ViewportWidth  = 1366
	ViewportHeight = 768
)

// Capture renders pageURL in the Chromium whose DevTools endpoint is base
// (http://127.0.0.1:<port>) and returns a PNG. It waits for the endpoint,
// opens a tab, loads the page, gives its scripts settle to draw, and
// captures the viewport. Navigation errors (DNS, refused, certificate) are
// returned as Chromium reports them.
func Capture(ctx context.Context, client *http.Client, base, pageURL string, settle time.Duration) ([]byte, error) {
	ws, err := newTab(ctx, client, base)
	if err != nil {
		return nil, err
	}
	c, err := dialCDP(ctx, ws)
	if err != nil {
		return nil, err
	}
	defer c.close()
	if _, err := c.call(ctx, "Emulation.setDeviceMetricsOverride", map[string]any{
		"width": ViewportWidth, "height": ViewportHeight, "deviceScaleFactor": 1, "mobile": false,
	}); err != nil {
		return nil, err
	}
	if _, err := c.call(ctx, "Page.enable", nil); err != nil {
		return nil, err
	}
	res, err := c.call(ctx, "Page.navigate", map[string]any{"url": pageURL})
	if err != nil {
		return nil, err
	}
	var nav struct {
		ErrorText string `json:"errorText"`
	}
	_ = json.Unmarshal(res, &nav)
	if nav.ErrorText != "" {
		return nil, fmt.Errorf("chromium could not open %s: %s", pageURL, nav.ErrorText)
	}
	lctx, cancel := context.WithTimeout(ctx, 30*time.Second)
	err = c.waitEvent(lctx, "Page.loadEventFired")
	cancel()
	if err != nil && ctx.Err() != nil {
		return nil, err
	}
	// The page draws with JavaScript after the load event.
	select {
	case <-ctx.Done():
		return nil, ctx.Err()
	case <-time.After(settle):
	}
	res, err = c.call(ctx, "Page.captureScreenshot", map[string]any{"format": "png"})
	if err != nil {
		return nil, err
	}
	var shot struct {
		Data string `json:"data"`
	}
	if err := json.Unmarshal(res, &shot); err != nil {
		return nil, fmt.Errorf("screenshot reply: %w", err)
	}
	return base64.StdEncoding.DecodeString(shot.Data)
}

// newTab waits for the DevTools endpoint and opens a blank tab, returning
// its WebSocket URL.
func newTab(ctx context.Context, client *http.Client, base string) (string, error) {
	var last error
	for {
		req, err := http.NewRequestWithContext(ctx, http.MethodPut, base+"/json/new?about:blank", nil)
		if err != nil {
			return "", err
		}
		resp, err := client.Do(req)
		if err == nil {
			var t struct {
				WS string `json:"webSocketDebuggerUrl"`
			}
			err = json.NewDecoder(io.LimitReader(resp.Body, 1<<20)).Decode(&t)
			_ = resp.Body.Close()
			if err == nil && t.WS != "" {
				return t.WS, nil
			}
			if err == nil {
				err = fmt.Errorf("DevTools answered %s without a tab", resp.Status)
			}
		}
		last = err
		select {
		case <-ctx.Done():
			return "", fmt.Errorf("chromium's DevTools endpoint did not answer: %w", last)
		case <-time.After(300 * time.Millisecond):
		}
	}
}

// cdpConn is a minimal DevTools protocol client over a WebSocket.
type cdpConn struct {
	conn   net.Conn
	r      *bufio.Reader
	nextID int
	events []string
}

func dialCDP(ctx context.Context, wsURL string) (*cdpConn, error) {
	u, err := url.Parse(wsURL)
	if err != nil || u.Scheme != "ws" {
		return nil, fmt.Errorf("unexpected DevTools URL %q", wsURL)
	}
	var d net.Dialer
	conn, err := d.DialContext(ctx, "tcp", u.Host)
	if err != nil {
		return nil, err
	}
	if dl, ok := ctx.Deadline(); ok {
		_ = conn.SetDeadline(dl)
	}
	keyBytes := make([]byte, 16)
	_, _ = rand.Read(keyBytes)
	key := base64.StdEncoding.EncodeToString(keyBytes)
	req := "GET " + u.RequestURI() + " HTTP/1.1\r\nHost: " + u.Host +
		"\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: " + key +
		"\r\nSec-WebSocket-Version: 13\r\n\r\n"
	if _, err := io.WriteString(conn, req); err != nil {
		_ = conn.Close()
		return nil, err
	}
	r := bufio.NewReader(conn)
	resp, err := http.ReadResponse(r, nil)
	if err != nil {
		_ = conn.Close()
		return nil, fmt.Errorf("DevTools handshake: %w", err)
	}
	_ = resp.Body.Close()
	sum := sha1.Sum([]byte(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")) //nolint:gosec // RFC 6455
	if resp.StatusCode != http.StatusSwitchingProtocols || resp.Header.Get("Sec-WebSocket-Accept") != base64.StdEncoding.EncodeToString(sum[:]) {
		_ = conn.Close()
		return nil, fmt.Errorf("DevTools handshake: %s", resp.Status)
	}
	return &cdpConn{conn: conn, r: r}, nil
}

func (c *cdpConn) close() { _ = c.conn.Close() }

// call sends a command and returns its result, skipping events meanwhile
// (remembering their names for waitEvent).
func (c *cdpConn) call(ctx context.Context, method string, params any) (json.RawMessage, error) {
	c.nextID++
	id := c.nextID
	msg := map[string]any{"id": id, "method": method}
	if params != nil {
		msg["params"] = params
	}
	b, err := json.Marshal(msg)
	if err != nil {
		return nil, err
	}
	if err := c.writeFrame(b); err != nil {
		return nil, fmt.Errorf("%s: %w", method, err)
	}
	for {
		var m struct {
			ID     int             `json:"id"`
			Method string          `json:"method"`
			Result json.RawMessage `json:"result"`
			Error  *struct {
				Message string `json:"message"`
			} `json:"error"`
		}
		if err := c.readMessage(ctx, &m); err != nil {
			return nil, fmt.Errorf("%s: %w", method, err)
		}
		if m.Method != "" {
			c.events = append(c.events, m.Method)
			continue
		}
		if m.ID != id {
			continue
		}
		if m.Error != nil {
			return nil, fmt.Errorf("%s: %s", method, m.Error.Message)
		}
		return m.Result, nil
	}
}

// waitEvent returns when the named event arrived, possibly already.
func (c *cdpConn) waitEvent(ctx context.Context, name string) error {
	for _, e := range c.events {
		if e == name {
			return nil
		}
	}
	for {
		var m struct {
			Method string `json:"method"`
		}
		if err := c.readMessage(ctx, &m); err != nil {
			return err
		}
		if m.Method == name {
			return nil
		}
	}
}

// readMessage reads one complete text message into v. A context deadline
// interrupts the read.
func (c *cdpConn) readMessage(ctx context.Context, v any) error {
	if dl, ok := ctx.Deadline(); ok {
		_ = c.conn.SetReadDeadline(dl)
		defer func() { _ = c.conn.SetReadDeadline(time.Time{}) }()
	}
	var msg []byte
	for {
		fin, op, payload, err := c.readFrame()
		if err != nil {
			if ctx.Err() != nil {
				return ctx.Err()
			}
			return err
		}
		switch op {
		case 0x8:
			return errors.New("chromium closed the DevTools connection")
		case 0x9:
			if err := c.writeControl(0xA, payload); err != nil {
				return err
			}
			continue
		case 0xA:
			continue
		}
		msg = append(msg, payload...)
		if len(msg) > 64<<20 {
			return errors.New("DevTools message too large")
		}
		if fin {
			return json.Unmarshal(msg, v)
		}
	}
}

func (c *cdpConn) readFrame() (fin bool, op byte, payload []byte, err error) {
	var h [2]byte
	if _, err = io.ReadFull(c.r, h[:]); err != nil {
		return
	}
	fin, op = h[0]&0x80 != 0, h[0]&0x0F
	n := uint64(h[1] & 0x7F)
	switch n {
	case 126:
		var b [2]byte
		if _, err = io.ReadFull(c.r, b[:]); err != nil {
			return
		}
		n = uint64(binary.BigEndian.Uint16(b[:]))
	case 127:
		var b [8]byte
		if _, err = io.ReadFull(c.r, b[:]); err != nil {
			return
		}
		n = binary.BigEndian.Uint64(b[:])
	}
	if n > 64<<20 {
		return false, 0, nil, errors.New("DevTools frame too large")
	}
	var mask [4]byte
	masked := h[1]&0x80 != 0
	if masked {
		if _, err = io.ReadFull(c.r, mask[:]); err != nil {
			return
		}
	}
	payload = make([]byte, n)
	if _, err = io.ReadFull(c.r, payload); err != nil {
		return
	}
	if masked {
		for i := range payload {
			payload[i] ^= mask[i%4]
		}
	}
	return fin, op, payload, nil
}

func (c *cdpConn) writeFrame(p []byte) error { return c.write(0x1, p) }

func (c *cdpConn) writeControl(op byte, p []byte) error { return c.write(op, p) }

// write sends one final, masked frame (clients must mask).
func (c *cdpConn) write(op byte, p []byte) error {
	var b strings.Builder
	b.WriteByte(0x80 | op)
	switch n := len(p); {
	case n < 126:
		b.WriteByte(0x80 | byte(n))
	case n <= 0xFFFF:
		b.WriteByte(0x80 | 126)
		var l [2]byte
		binary.BigEndian.PutUint16(l[:], uint16(n))
		b.Write(l[:])
	default:
		b.WriteByte(0x80 | 127)
		var l [8]byte
		binary.BigEndian.PutUint64(l[:], uint64(n))
		b.Write(l[:])
	}
	var mask [4]byte
	_, _ = rand.Read(mask[:])
	b.Write(mask[:])
	masked := make([]byte, len(p))
	for i := range p {
		masked[i] = p[i] ^ mask[i%4]
	}
	b.Write(masked)
	_, err := io.WriteString(c.conn, b.String())
	return err
}
