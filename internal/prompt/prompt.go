// Package prompt asks the user questions on the terminal. Every question
// has a non-interactive path (--yes or an explicit argument) so commands
// can run from scripts and cron.
package prompt

import (
	"bufio"
	"errors"
	"fmt"
	"io"
	"os"
	"strconv"
	"strings"

	"golang.org/x/term"
)

// ErrCancelled is returned when the user cancels a selection.
var ErrCancelled = errors.New("cancelled")

// ErrNotInteractive is returned when input is needed but stdin is not a
// terminal.
var ErrNotInteractive = errors.New("input required but stdin is not a terminal; pass the value as an argument or use --yes")

// Prompter reads answers from In and writes questions to Out.
type Prompter struct {
	in          *bufio.Reader
	Out         io.Writer
	Interactive bool
	// Yes answers every confirmation with yes.
	Yes bool
	// fd is the terminal file descriptor for password input, or -1.
	fd int
}

// New returns a Prompter. Interactive is true when in is a terminal.
func New(in io.Reader, out io.Writer, yes bool) *Prompter {
	p := &Prompter{in: bufio.NewReader(in), Out: out, Yes: yes, fd: -1}
	if f, ok := in.(*os.File); ok && term.IsTerminal(int(f.Fd())) {
		p.Interactive = true
		p.fd = int(f.Fd())
	}
	return p
}

func (p *Prompter) readLine() (string, error) {
	line, err := p.in.ReadString('\n')
	// A last line without a newline is still an answer.
	if err != nil && (!errors.Is(err, io.EOF) || line == "") {
		return "", err
	}
	return strings.TrimSpace(line), nil
}

// Confirm asks a yes/no question. --yes answers yes without asking.
func (p *Prompter) Confirm(question string) (bool, error) {
	if p.Yes {
		return true, nil
	}
	if !p.Interactive {
		return false, ErrNotInteractive
	}
	for {
		fmt.Fprintf(p.Out, "%s (y/N): ", question)
		ans, err := p.readLine()
		if err != nil {
			return false, err
		}
		switch strings.ToLower(ans) {
		case "y", "yes":
			return true, nil
		case "", "n", "no":
			return false, nil
		}
		fmt.Fprintln(p.Out, "Please answer y or n.")
	}
}

// Choose shows a numbered menu and returns the chosen index. The item equal
// to highlight is marked. 0 cancels.
func (p *Prompter) Choose(title string, items []string, highlight string) (int, error) {
	if !p.Interactive {
		return -1, ErrNotInteractive
	}
	if len(items) == 0 {
		return -1, errors.New("nothing to choose from")
	}
	fmt.Fprintln(p.Out, title)
	for i, it := range items {
		mark := ""
		if it == highlight {
			mark = " (current)"
		}
		fmt.Fprintf(p.Out, " %2d) %s%s\n", i+1, it, mark)
	}
	fmt.Fprintf(p.Out, " %2d) Cancel\n", 0)
	for {
		fmt.Fprintf(p.Out, "Choice [0-%d]: ", len(items))
		ans, err := p.readLine()
		if err != nil {
			return -1, err
		}
		n, err := strconv.Atoi(ans)
		if err == nil && n >= 0 && n <= len(items) {
			if n == 0 {
				return -1, ErrCancelled
			}
			return n - 1, nil
		}
		fmt.Fprintf(p.Out, "Enter a number between 0 and %d.\n", len(items))
	}
}

// ChooseMany lets the user pick several items by number.
func (p *Prompter) ChooseMany(title string, items []string) ([]int, error) {
	if !p.Interactive {
		return nil, ErrNotInteractive
	}
	fmt.Fprintln(p.Out, title)
	for i, it := range items {
		fmt.Fprintf(p.Out, " %2d) %s\n", i+1, it)
	}
	fmt.Fprintf(p.Out, " %2d) Cancel\n", 0)
	for {
		fmt.Fprint(p.Out, "Numbers separated by spaces: ")
		ans, err := p.readLine()
		if err != nil {
			return nil, err
		}
		var picked []int
		valid := ans != ""
		for _, f := range strings.Fields(ans) {
			n, err := strconv.Atoi(f)
			if err != nil || n < 0 || n > len(items) {
				valid = false
				break
			}
			if n == 0 {
				return nil, ErrCancelled
			}
			picked = append(picked, n-1)
		}
		if valid {
			return picked, nil
		}
		fmt.Fprintf(p.Out, "Enter numbers between 1 and %d, or 0 to cancel.\n", len(items))
	}
}

// Ask reads a free-text answer, returning def for an empty answer.
func (p *Prompter) Ask(question, def string) (string, error) {
	if !p.Interactive {
		return "", ErrNotInteractive
	}
	fmt.Fprintf(p.Out, "%s [%s]: ", question, def)
	ans, err := p.readLine()
	if err != nil {
		return "", err
	}
	if ans == "" {
		return def, nil
	}
	return ans, nil
}

// Password reads a secret without echo.
func (p *Prompter) Password(question string) (string, error) {
	if !p.Interactive || p.fd < 0 {
		return "", ErrNotInteractive
	}
	fmt.Fprintf(p.Out, "%s: ", question)
	b, err := term.ReadPassword(p.fd)
	fmt.Fprintln(p.Out)
	return string(b), err
}
