// Package autostart manages the one-shot login task for a production installation.
// The caller holds its lifecycle lease while changing the registration.
package autostart

import (
	"bytes"
	"context"
	"errors"
	"io"
	"os"
	"path/filepath"

	"github.com/swqa7697/data-mate/internal/config"
	"golang.org/x/sys/unix"
)

var (
	ErrConflict    = errors.New("login task conflicts with existing user configuration")
	ErrUnavailable = errors.New("cannot inspect the user login manager")
)

// Registration binds all native artifacts to the production installation.
type Registration struct {
	root  config.Root
	check func(context.Context, string, taskFiles) error
}

func New(root config.Root) *Registration {
	return &Registration{root: root, check: checkManager}
}

type taskFiles struct {
	path, link string
	definition []byte
}

// Directory resolves the per-user registration directory for a new login task.
func (r *Registration) Directory(ctx context.Context) (string, error) {
	home := r.home()
	expected, err := config.ProductionRoot(home)
	if err != nil || expected != r.root {
		return "", ErrConflict
	}
	return registrationDirectory(ctx, home)
}

func (r *Registration) home() string {
	return filepath.Clean(filepath.Join(r.root.Path, "../../.."))
}

func (r *Registration) task(id config.Identity, dir string) (taskFiles, error) {
	home := r.home()
	expected, err := config.ProductionRoot(home)
	if err != nil || expected != r.root || id.Environment != config.Production || id.RootDigest != r.root.Digest || !config.ValidUUID(id.ID) {
		return taskFiles{}, ErrConflict
	}
	exe := config.ExecutablePath(r.root)
	if id.Executable != "" && id.Executable != exe {
		return taskFiles{}, ErrConflict
	}
	if !validDirectory(home, dir) {
		return taskFiles{}, ErrConflict
	}
	return loginTask(dir, exe, id.ID)
}

// present accepts only this installation's complete descriptor. Never read a
// symlink, device or FIFO in a user-managed launch directory.
func (t taskFiles) present() (bool, error) {
	fd, err := unix.Open(t.path, unix.O_RDONLY|unix.O_NOFOLLOW|unix.O_CLOEXEC|unix.O_NONBLOCK, 0)
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	if errors.Is(err, unix.ELOOP) {
		return false, ErrConflict
	}
	if err != nil {
		return false, err
	}
	f := os.NewFile(uintptr(fd), t.path)
	defer f.Close()
	var stat unix.Stat_t
	if unix.Fstat(fd, &stat) != nil || stat.Mode&unix.S_IFMT != unix.S_IFREG || stat.Uid != uint32(os.Geteuid()) {
		return false, ErrConflict
	}
	raw, err := io.ReadAll(io.LimitReader(f, int64(len(t.definition))+1))
	if err != nil {
		return false, err
	}
	if !bytes.Equal(raw, t.definition) {
		return false, ErrConflict
	}
	return true, nil
}

func (t taskFiles) linked() (bool, error) {
	if t.link == "" {
		return false, nil
	}
	target, err := os.Readlink(t.link)
	if errors.Is(err, os.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, ErrConflict
	}
	if filepath.Base(target) != filepath.Base(t.path) {
		return false, ErrConflict
	}
	// systemctl may use a relative target, and users can symlink their
	// configuration or wants directories. Verify where systemd will resolve
	// the dependency before reusing it or removing it.
	actual, err := filepath.EvalSymlinks(t.link)
	if err != nil {
		return false, ErrConflict
	}
	expected, err := filepath.EvalSymlinks(t.path)
	if err != nil || actual != expected {
		return false, ErrConflict
	}
	return true, nil
}

func (t taskFiles) inspect() (present, linked bool, err error) {
	present, err = t.present()
	if err != nil {
		return
	}
	linked, err = t.linked()
	if linked && !present {
		err = ErrConflict
	}
	return
}

// Enabled checks the installed registration without creating files.
func (r *Registration) Enabled(ctx context.Context, id config.Identity, dir string) (bool, error) {
	t, err := r.task(id, dir)
	if err != nil {
		return false, err
	}
	present, linked, err := t.inspect()
	if err != nil || !present || (t.link != "" && !linked) {
		return false, err
	}
	if err := r.check(ctx, r.home(), t); err != nil {
		return false, err
	}
	return true, nil
}

// Enable publishes a complete descriptor without replacing existing files.
// The manager will discover it at its next login startup.
func (r *Registration) Enable(ctx context.Context, id config.Identity, dir string) error {
	t, err := r.task(id, dir)
	if err != nil {
		return err
	}
	if id.Executable == "" || id.Purging || id.Pending {
		return ErrConflict
	}
	present, linked, err := t.inspect()
	if err != nil {
		return err
	}
	if err = r.check(ctx, r.home(), t); err != nil {
		return err
	}
	if !present {
		if err = publish(t.path, t.definition); err != nil {
			return err
		}
	}
	if t.link != "" && !linked {
		if err := os.MkdirAll(filepath.Dir(t.link), 0700); err != nil {
			return err
		}
		return os.Symlink(t.path, t.link)
	}
	return nil
}

// Disable removes only the checked user task. It does not stop the MCP service.
func (r *Registration) Disable(ctx context.Context, id config.Identity, dir string) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	t, err := r.task(id, dir)
	if err != nil {
		return err
	}
	present, linked, err := t.inspect()
	if err != nil {
		return err
	}
	if linked {
		if err := os.Remove(t.link); err != nil {
			return err
		}
	}
	if present {
		return os.Remove(t.path)
	}
	return nil
}

func publish(path string, data []byte) error {
	dir := filepath.Dir(path)
	if err := os.MkdirAll(dir, 0700); err != nil {
		return err
	}
	f, err := os.CreateTemp(dir, ".data-mate-*")
	if err != nil {
		return err
	}
	defer os.Remove(f.Name())
	if _, err = f.Write(data); err == nil {
		err = f.Sync()
	}
	if closeErr := f.Close(); err == nil {
		err = closeErr
	}
	if err != nil {
		return err
	}
	// Atomic publication with no replacement even if an unrelated file appeared.
	return os.Link(f.Name(), path)
}
