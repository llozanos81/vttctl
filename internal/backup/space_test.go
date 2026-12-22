package backup

import (
	"context"
	"strings"
	"testing"

	"github.com/llozanos81/vttctl/internal/execx"
)

func TestVolumeSize(t *testing.T) {
	f := execx.NewFake().On("docker run --rm -v vol:/source:ro", execx.Response{Stdout: "2048\t/source\n"})
	n, err := VolumeSize(context.Background(), fakeClient(f), "vol")
	if err != nil || n != 2048*1024 {
		t.Fatalf("size = %d, %v", n, err)
	}
	if c := f.Commands(); len(c) != 1 || !strings.HasSuffix(c[0], "du -sk /source") {
		t.Errorf("commands: %v", c)
	}
}

func TestCheckSpace(t *testing.T) {
	const gib = 1 << 30
	if err := CheckSpace(10*gib, 11*gib+1); err != nil {
		t.Errorf("10 GiB of data, 11 GiB free: %v", err)
	}
	err := CheckSpace(10*gib, 10*gib+gib/2)
	if err == nil || !strings.Contains(err.Error(), HumanSize(10*gib)) || !strings.Contains(err.Error(), "free") {
		t.Errorf("not enough room for the reserve: %v", err)
	}
}
