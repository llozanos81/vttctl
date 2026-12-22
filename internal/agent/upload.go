package agent

import (
	"crypto/md5" //nolint:gosec // MD5 is the checksum users verify with md5sum, not a security control
	"encoding"
	"encoding/binary"
	"encoding/hex"
	"errors"
	"fmt"
	"hash"
	"io"
	"io/fs"
	"net/http"
	"os"
	"path/filepath"
	"strconv"

	"github.com/llozanos81/vttctl/internal/backup"
	"github.com/llozanos81/vttctl/internal/config"
)

// Uploads are written to Uploads/<name>. After each chunk the MD5 state is
// saved to Uploads/<name>.md5state (8-byte size + marshalled digest), so an
// interrupted upload resumes from the last complete chunk and the checksum
// never needs a second pass over tens of GiB.

func (s *Server) partialPath(name string) string { return filepath.Join(s.Uploads, name) }
func (s *Server) statePath(name string) string   { return filepath.Join(s.Uploads, name+".md5state") }

func (s *Server) uploadName(w http.ResponseWriter, r *http.Request) (string, bool) {
	name := r.PathValue("name")
	if err := ValidName(name); err != nil {
		writeError(w, http.StatusBadRequest, err)
		return "", false
	}
	return name, true
}

func fileSize(path string) (int64, error) {
	info, err := os.Stat(path)
	if errors.Is(err, os.ErrNotExist) {
		return 0, nil
	}
	if err != nil {
		return 0, err
	}
	return info.Size(), nil
}

func exists(path string) bool {
	_, err := os.Stat(path) //nolint:gosec // paths are built from ValidName-checked base names
	return err == nil
}

func (s *Server) uploadStatus(w http.ResponseWriter, r *http.Request) {
	name, ok := s.uploadName(w, r)
	if !ok {
		return
	}
	s.upload.Lock()
	defer s.upload.Unlock()
	size, err := fileSize(s.partialPath(name))
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"size": size, "exists": exists(filepath.Join(s.Dir, name))})
}

// loadState returns the digest of the first size bytes of an upload.
func (s *Server) loadState(name string, size int64) (hash.Hash, error) {
	h := md5.New() //nolint:gosec // see import
	if size == 0 {
		return h, nil
	}
	b, err := os.ReadFile(s.statePath(name))
	if err != nil {
		return nil, fmt.Errorf("checksum state missing; restart the upload: %w", err)
	}
	if len(b) < 8 || int64(binary.BigEndian.Uint64(b[:8])) != size { //nolint:gosec // sizes are far below 2^63
		return nil, errors.New("checksum state does not match the partial file; restart the upload")
	}
	if err := h.(encoding.BinaryUnmarshaler).UnmarshalBinary(b[8:]); err != nil {
		return nil, err
	}
	return h, nil
}

func (s *Server) saveState(name string, size int64, h hash.Hash) error {
	state, err := h.(encoding.BinaryMarshaler).MarshalBinary()
	if err != nil {
		return err
	}
	b := binary.BigEndian.AppendUint64(nil, uint64(size)) //nolint:gosec // size is never negative
	return config.WriteFileAtomic(s.statePath(name), append(b, state...), 0o600)
}

func queryInt(r *http.Request, key string) (int64, error) {
	v := r.URL.Query().Get(key)
	if v == "" {
		return 0, fmt.Errorf("missing %s", key)
	}
	n, err := strconv.ParseInt(v, 10, 64)
	if err != nil || n < 0 {
		return 0, fmt.Errorf("invalid %s %q", key, v)
	}
	return n, nil
}

// uploadChunk appends the request body at ?offset=N of an upload of
// ?total=T bytes. A wrong offset answers 409 with the current size.
func (s *Server) uploadChunk(w http.ResponseWriter, r *http.Request) {
	name, ok := s.uploadName(w, r)
	if !ok {
		return
	}
	offset, err := queryInt(r, "offset")
	if err != nil {
		writeError(w, http.StatusBadRequest, err)
		return
	}
	total, err := queryInt(r, "total")
	if err != nil || total == 0 {
		writeError(w, http.StatusBadRequest, errors.New("total must be the file size in bytes"))
		return
	}
	s.upload.Lock()
	defer s.upload.Unlock()

	if exists(filepath.Join(s.Dir, name)) {
		writeError(w, http.StatusConflict, fmt.Errorf("%s already exists; rename the file or delete the old backup first", name))
		return
	}
	if err := os.MkdirAll(s.Uploads, 0o750); err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	partial := s.partialPath(name)
	cur, err := fileSize(partial)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	if offset != cur {
		writeJSON(w, http.StatusConflict, map[string]any{"error": "offset does not match the uploaded size", "size": cur})
		return
	}
	if r.ContentLength > s.maxChunk() {
		writeError(w, http.StatusRequestEntityTooLarge, fmt.Errorf("chunks are limited to %d bytes", s.maxChunk()))
		return
	}
	if offset == 0 {
		free, err := s.free(s.Uploads)
		if err != nil {
			writeError(w, http.StatusInternalServerError, fmt.Errorf("check free space: %w", err))
			return
		}
		if uint64(total) > free { //nolint:gosec // total is positive
			writeError(w, http.StatusInsufficientStorage, fmt.Errorf("not enough disk space: the file needs %s, %s is free",
				backup.HumanSize(total), backup.HumanSize(int64(free)))) //nolint:gosec // free fits
			return
		}
	}
	h, err := s.loadState(name, cur)
	if err != nil {
		writeError(w, http.StatusConflict, err)
		return
	}
	f, err := os.OpenFile(partial, os.O_CREATE|os.O_WRONLY|os.O_APPEND, 0o640)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	body := http.MaxBytesReader(w, r.Body, min(s.maxChunk(), total-offset))
	n, err := io.Copy(io.MultiWriter(f, h), body)
	if err == nil {
		err = f.Sync()
	}
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err == nil {
		err = s.saveState(name, offset+n, h)
	}
	if err != nil {
		// Drop the incomplete chunk so the client can resend it.
		_ = os.Truncate(partial, offset)
		writeError(w, http.StatusBadRequest, fmt.Errorf("chunk at %d not stored: %w", offset, err))
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"size": offset + n})
}

// uploadComplete checks the finished upload, moves it into the backups
// directory with an .md5 sidecar and refreshes the listing.
func (s *Server) uploadComplete(w http.ResponseWriter, r *http.Request) {
	name, ok := s.uploadName(w, r)
	if !ok {
		return
	}
	total, err := queryInt(r, "total")
	if err != nil {
		writeError(w, http.StatusBadRequest, err)
		return
	}
	s.upload.Lock()
	defer s.upload.Unlock()
	partial, final := s.partialPath(name), filepath.Join(s.Dir, name)
	cur, err := fileSize(partial)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	if cur != total {
		writeJSON(w, http.StatusConflict, map[string]any{"error": "upload is incomplete", "size": cur})
		return
	}
	if exists(final) {
		writeError(w, http.StatusConflict, fmt.Errorf("%s already exists", name))
		return
	}
	h, err := s.loadState(name, cur)
	if err != nil {
		writeError(w, http.StatusConflict, err)
		return
	}
	if _, err := backup.DetectStrip(partial); err != nil {
		s.discard(name)
		writeError(w, http.StatusUnprocessableEntity, fmt.Errorf("upload discarded: %w", err))
		return
	}
	if err := os.Chmod(partial, 0o644); err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	// Link, unlike Rename, fails if another upload or a backup created the
	// name meanwhile: an existing backup is never replaced.
	// File systems without hard links (CIFS, some FUSE) fall back to
	// Rename after the exists check above.
	switch err := os.Link(partial, final); { //nolint:gosec // ValidName-checked base names
	case err == nil:
		_ = os.Remove(partial)
	case errors.Is(err, fs.ErrExist):
		writeError(w, http.StatusConflict, fmt.Errorf("%s already exists", name))
		return
	default:
		if err := os.Rename(partial, final); err != nil { //nolint:gosec // ValidName-checked base names
			writeError(w, http.StatusInternalServerError, err)
			return
		}
	}
	_ = os.Remove(s.statePath(name))
	sum := hex.EncodeToString(h.Sum(nil))
	if err := config.WriteFileAtomic(final+".md5", []byte(sum+"  "+name+"\n"), 0o644); err != nil {
		writeError(w, http.StatusInternalServerError, err)
		return
	}
	if s.Refresh != nil {
		if err := s.Refresh(); err != nil {
			writeError(w, http.StatusInternalServerError, fmt.Errorf("uploaded, but the listing was not updated: %w", err))
			return
		}
	}
	writeJSON(w, http.StatusOK, map[string]any{"file": name, "size": total, "md5": sum})
}

func (s *Server) discard(name string) {
	_ = os.Remove(s.partialPath(name))
	_ = os.Remove(s.statePath(name))
}

func (s *Server) uploadAbort(w http.ResponseWriter, r *http.Request) {
	name, ok := s.uploadName(w, r)
	if !ok {
		return
	}
	s.upload.Lock()
	defer s.upload.Unlock()
	s.discard(name)
	writeJSON(w, http.StatusOK, map[string]any{"size": 0})
}
