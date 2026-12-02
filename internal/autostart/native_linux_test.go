package autostart

import (
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"testing"

	"github.com/swqa7697/data-mate/internal/config"
)

// Load a uniquely named one-shot unit in the real user manager. The user's
// persistent unit files and default.target dependencies are never changed.
func launchFixture(t *testing.T, ctx context.Context, task taskFiles) {
	t.Helper()
	runtime := filepath.Join("/run/user", strconv.Itoa(os.Geteuid()))
	dir := filepath.Join(runtime, "systemd", "user")
	if err := os.Mkdir(dir, 0700); err == nil {
		t.Cleanup(func() { _ = os.Remove(dir) }) // only while still empty
	} else if !os.IsExist(err) {
		t.Fatal(err)
	}
	f, err := os.CreateTemp(dir, "data-mate-autostart-test-*.service")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := os.Remove(f.Name()); err != nil {
			t.Error(err)
		}
	})
	if _, err := f.Write(task.definition); err != nil {
		f.Close()
		t.Fatal(err)
	}
	if err := f.Close(); err != nil {
		t.Fatal(err)
	}
	cmd := exec.CommandContext(ctx, "/usr/bin/systemctl", "--user", "start", filepath.Base(f.Name()))
	cmd.Env = []string{"XDG_RUNTIME_DIR=" + runtime, "DBUS_SESSION_BUS_ADDRESS=unix:path=" + filepath.Join(runtime, "bus")}
	if out, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("start login fixture: %s: %v", out, err)
	}
}

// Extend the registration lifecycle with a manager whose configuration home
// differs from the shell's. The persistent directory does not exist at first.
func checkRegistrationDirectory(t *testing.T, r *Registration, id config.Identity) {
	t.Helper()
	ctx := t.Context()
	realHome := t.TempDir()
	configLink := filepath.Join(t.TempDir(), "config")
	if err := os.Symlink(realHome, configLink); err != nil {
		t.Fatal(err)
	}
	shellHome := t.TempDir()
	t.Setenv("XDG_CONFIG_HOME", shellHome)
	liveDir := filepath.Join(configLink, "systemd", "user")
	runtimeDir := filepath.Join(t.TempDir(), "systemd")
	paths := []string{
		liveDir + ".control",
		filepath.Join(runtimeDir, "user.control"),
		filepath.Join(runtimeDir, "transient"),
		filepath.Join(realHome, "systemd", "user"),
	}
	r.check = func(_ context.Context, home string, task taskFiles) error {
		return checkUnitPaths(home, paths, task)
	}
	dir, err := userUnitDirectory(r.home(), paths)
	if err != nil || dir != liveDir {
		t.Fatal("manager configuration through directory link", dir, err)
	}
	if err := os.MkdirAll(dir, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(t.TempDir(), filepath.Join(dir, "default.target.wants")); err != nil {
		t.Fatal(err)
	}
	if err := r.Enable(ctx, id, dir); err != nil {
		t.Fatal(err)
	}
	if ok, err := r.Enabled(ctx, id, dir); !ok || err != nil {
		t.Fatal("enabled through directory link", ok, err)
	}
	shellDir := filepath.Join(shellHome, "systemd", "user")
	if offline, err := userUnitDirectory(r.home(), nil); offline != shellDir || err != nil {
		t.Fatal("offline config home", offline, err)
	}
	paths = []string{shellDir + ".control", shellDir}
	if ok, err := r.Enabled(ctx, id, dir); ok || !errors.Is(err, ErrConflict) {
		t.Fatal("obsolete manager directory still enabled", ok, err)
	}
	if err := r.Disable(ctx, id, dir); err != nil {
		t.Fatal("cleanup from the recorded directory", err)
	}
	if _, err := os.Lstat(filepath.Join(realHome, "systemd", "user", unit)); !os.IsNotExist(err) {
		t.Fatal("old unit still present", err)
	}
	t.Setenv("XDG_CONFIG_HOME", "/etc")
	if _, err := userUnitDirectory(r.home(), []string{"/etc/systemd/user.control", "/etc/systemd/user"}); !errors.Is(err, ErrConflict) {
		t.Fatal("system directory accepted for user registration", err)
	}
}
