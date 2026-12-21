package troubleshoot

import (
	"bufio"
	"context"
	"crypto/sha1" //nolint:gosec // RFC 6455 handshake in a test
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"io"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"
)

// fakeDevTools speaks just enough of the DevTools protocol: it answers
// every command, sends Page.loadEventFired after Page.navigate, and
// returns navErr as the navigation's errorText.
func fakeDevTools(t *testing.T, navErr string, got *[]string) *httptest.Server {
	t.Helper()
	var srv *httptest.Server
	srv = httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		if r.URL.Path == "/json/new" {
			if r.Method != http.MethodPut {
				http.Error(w, "use PUT", http.StatusMethodNotAllowed)
				return
			}
			_, _ = io.WriteString(w, `{"webSocketDebuggerUrl":"ws://`+strings.TrimPrefix(srv.URL, "http://")+`/devtools/page/1"}`)
			return
		}
		key := r.Header.Get("Sec-WebSocket-Key")
		sum := sha1.Sum([]byte(key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11")) //nolint:gosec // test
		conn, rw, err := w.(http.Hijacker).Hijack()
		if err != nil {
			t.Error(err)
			return
		}
		defer conn.Close()
		_, _ = rw.WriteString("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: " + base64.StdEncoding.EncodeToString(sum[:]) + "\r\n\r\n")
		_ = rw.Flush()
		send := func(op byte, fin bool, p []byte) {
			b0 := op
			if fin {
				b0 |= 0x80
			}
			h := []byte{b0}
			if len(p) < 126 {
				h = append(h, byte(len(p)))
			} else {
				h = append(h, 126, 0, 0)
				binary.BigEndian.PutUint16(h[2:], uint16(len(p)))
			}
			_, _ = rw.Write(append(h, p...))
			_ = rw.Flush()
		}
		for {
			msg, err := readClientFrame(rw.Reader)
			if err != nil {
				return
			}
			var m struct {
				ID     int    `json:"id"`
				Method string `json:"method"`
			}
			_ = json.Unmarshal(msg, &m)
			*got = append(*got, m.Method)
			switch m.Method {
			case "Page.navigate":
				send(0x9, true, []byte("ping"))
				reply, _ := json.Marshal(map[string]any{"id": m.ID, "result": map[string]any{"frameId": "1", "errorText": navErr}})
				send(0x1, true, reply)
				send(0x1, true, []byte(`{"method":"Page.loadEventFired","params":{}}`))
			case "Page.captureScreenshot":
				reply, _ := json.Marshal(map[string]any{"id": m.ID, "result": map[string]any{"data": base64.StdEncoding.EncodeToString([]byte("\x89PNG fake image " + strings.Repeat("x", 300)))}})
				// Fragmented on purpose.
				send(0x1, false, reply[:10])
				send(0x0, true, reply[10:])
			default:
				send(0x1, true, []byte(`{"method":"Some.event"}`))
				reply, _ := json.Marshal(map[string]any{"id": m.ID, "result": map[string]any{}})
				send(0x1, true, reply)
			}
		}
	}))
	t.Cleanup(srv.Close)
	return srv
}

func readClientFrame(r *bufio.Reader) ([]byte, error) {
	var h [2]byte
	if _, err := io.ReadFull(r, h[:]); err != nil {
		return nil, err
	}
	n := int(h[1] & 0x7F)
	switch n {
	case 126:
		var b [2]byte
		if _, err := io.ReadFull(r, b[:]); err != nil {
			return nil, err
		}
		n = int(binary.BigEndian.Uint16(b[:]))
	case 127:
		var b [8]byte
		if _, err := io.ReadFull(r, b[:]); err != nil {
			return nil, err
		}
		n = int(binary.BigEndian.Uint64(b[:]))
	}
	if h[1]&0x80 == 0 {
		return nil, io.ErrUnexpectedEOF // clients must mask
	}
	var mask [4]byte
	if _, err := io.ReadFull(r, mask[:]); err != nil {
		return nil, err
	}
	p := make([]byte, n)
	if _, err := io.ReadFull(r, p); err != nil {
		return nil, err
	}
	for i := range p {
		p[i] ^= mask[i%4]
	}
	if h[0]&0x0F == 0xA { // pong: read the next frame
		return readClientFrame(r)
	}
	return p, nil
}

func TestCapture(t *testing.T) {
	var got []string
	srv := fakeDevTools(t, "", &got)
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	png, err := Capture(ctx, srv.Client(), srv.URL, "https://vtt.example.com/", 10*time.Millisecond)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.HasPrefix(string(png), "\x89PNG") {
		t.Errorf("png: %q", png)
	}
	want := "Emulation.setDeviceMetricsOverride Page.enable Page.navigate Page.captureScreenshot"
	if strings.Join(got, " ") != want {
		t.Errorf("commands: %v", got)
	}
}

func TestCaptureNavigationError(t *testing.T) {
	var got []string
	srv := fakeDevTools(t, "net::ERR_NAME_NOT_RESOLVED", &got)
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	_, err := Capture(ctx, srv.Client(), srv.URL, "https://vtt.example.com/", time.Millisecond)
	if err == nil || !strings.Contains(err.Error(), "net::ERR_NAME_NOT_RESOLVED") {
		t.Errorf("err = %v", err)
	}
}

func TestCaptureNoEndpoint(t *testing.T) {
	ctx, cancel := context.WithTimeout(context.Background(), 700*time.Millisecond)
	defer cancel()
	_, err := Capture(ctx, http.DefaultClient, "http://127.0.0.1:1", "https://vtt.example.com/", time.Millisecond)
	if err == nil || !strings.Contains(err.Error(), "DevTools endpoint did not answer") {
		t.Errorf("err = %v", err)
	}
}
