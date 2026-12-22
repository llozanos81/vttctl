package backup

import (
	"context"
	"fmt"
	"strconv"
	"strings"

	"github.com/llozanos81/vttctl/internal/docker"
)

// Reserve is the free space a backup must leave on the disk, so that
// Docker, FoundryVTT and the host keep working while it is written.
const Reserve = 1 << 30

// VolumeSize returns the bytes used by the files in a volume (du -sk in a
// busybox container), which is about the size of an uncompressed backup.
func VolumeSize(ctx context.Context, d *docker.Client, volume string) (int64, error) {
	var out strings.Builder
	if err := d.RunBusybox(ctx, []string{volume + ":/source:ro"}, nil, &out, "du", "-sk", "/source"); err != nil {
		return 0, fmt.Errorf("measure volume %s: %w", volume, err)
	}
	kib, err := strconv.ParseInt(strings.Fields(out.String() + " x")[0], 10, 64)
	if err != nil {
		return 0, fmt.Errorf("measure volume %s: unexpected du output %q", volume, out.String())
	}
	return kib * 1024, nil
}

// CheckSpace refuses a backup of size bytes when free cannot hold it and
// still keep Reserve: a full disk can stop Docker and FoundryVTT.
func CheckSpace(size int64, free uint64) error {
	if size < 0 || uint64(size)+Reserve > free { //nolint:gosec // size checked non-negative
		return fmt.Errorf("not enough disk space for the backup: the data takes %s and %s is free (%s must stay free); delete old backups or versions first",
			HumanSize(size), HumanSize(int64(min(free, 1<<62))), HumanSize(Reserve)) //nolint:gosec // capped
	}
	return nil
}
