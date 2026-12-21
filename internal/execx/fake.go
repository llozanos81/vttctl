package execx

import (
	"context"
	"fmt"
	"io"
	"sort"
	"strings"
	"sync"
)

// Response is what a Fake returns for a matching command.
type Response struct {
	Stdout string
	Err    error
}

// Call is one command recorded by a Fake.
type Call struct {
	Cmd   Cmd
	Stdin []byte
}

// Fake is a Runner for tests. It records every command and answers with the
// Response whose key is the longest prefix of the command line. Commands
// without a matching key succeed with empty output.
type Fake struct {
	mu        sync.Mutex
	Calls     []Call
	Responses map[string]Response
	// Missing lists executables LookPath must not find.
	Missing map[string]bool
}

// NewFake returns an empty Fake.
func NewFake() *Fake {
	return &Fake{Responses: map[string]Response{}, Missing: map[string]bool{}}
}

// On registers the response for commands starting with prefix.
func (f *Fake) On(prefix string, r Response) *Fake {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.Responses[prefix] = r
	return f
}

func (f *Fake) record(c Cmd) Response {
	call := Call{Cmd: c}
	if c.Stdin != nil {
		call.Stdin, _ = io.ReadAll(c.Stdin)
	}
	f.mu.Lock()
	defer f.mu.Unlock()
	f.Calls = append(f.Calls, call)
	line := c.String()
	keys := make([]string, 0, len(f.Responses))
	for k := range f.Responses {
		keys = append(keys, k)
	}
	sort.Slice(keys, func(i, j int) bool { return len(keys[i]) > len(keys[j]) })
	for _, k := range keys {
		if strings.HasPrefix(line, k) {
			return f.Responses[k]
		}
	}
	return Response{}
}

// Run implements Runner.
func (f *Fake) Run(_ context.Context, c Cmd) error {
	r := f.record(c)
	if c.Stdout != nil && r.Stdout != "" {
		if _, err := io.WriteString(c.Stdout, r.Stdout); err != nil {
			return err
		}
	}
	return r.Err
}

// Output implements Runner.
func (f *Fake) Output(_ context.Context, c Cmd) ([]byte, error) {
	r := f.record(c)
	return []byte(r.Stdout), r.Err
}

// LookPath implements Runner.
func (f *Fake) LookPath(name string) (string, error) {
	if f.Missing[name] {
		return "", fmt.Errorf("%s: not found", name)
	}
	return "/usr/bin/" + name, nil
}

// Commands returns the recorded command lines.
func (f *Fake) Commands() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	out := make([]string, len(f.Calls))
	for i, c := range f.Calls {
		out[i] = c.Cmd.String()
	}
	return out
}

// Find returns the first recorded call whose command line starts with
// prefix.
func (f *Fake) Find(prefix string) (Call, bool) {
	f.mu.Lock()
	defer f.mu.Unlock()
	for _, c := range f.Calls {
		if strings.HasPrefix(c.Cmd.String(), prefix) {
			return c, true
		}
	}
	return Call{}, false
}
