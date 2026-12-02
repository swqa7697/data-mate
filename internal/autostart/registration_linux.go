package autostart

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/godbus/dbus/v5"
	"github.com/swqa7697/data-mate/internal/config"
	"github.com/swqa7697/data-mate/internal/nativebus"
)

const unit = "com.data-mate.autostart.service"

func loginTask(dir, exe, installation string) (taskFiles, error) {
	// The colon prefix disables environment expansion. systemd still expands
	// specifiers, including those in the executable, so double literal percents.
	// systemd also rejects legal filesystem characters (e.g. quotes) in
	// the executable word itself. Pass the installed path as a literal
	// positional argument to a fixed exec command, never as shell source.
	command := `:/bin/sh -c 'exec "$0" "$@"' ` + strconv.Quote(strings.ReplaceAll(exe, "%", "%%")) + " __autostart --installation " + installation
	def := "[Unit]\nDescription=Start Data Mate MCP at user login\nAfter=default.target\n\n[Service]\nType=oneshot\nExecStart=" + command + "\nRestart=no\nUMask=0077\n\n[Install]\nWantedBy=default.target\n"
	return taskFiles{filepath.Join(dir, unit), filepath.Join(dir, "default.target.wants", unit), []byte(def)}, nil
}

// managerProperty returns no property when the user manager has no socket yet.
// No D-Bus request is permitted to activate the manager.
func managerProperty(ctx context.Context, property string) (dbus.Variant, bool, error) {
	var value dbus.Variant
	if err := ctx.Err(); err != nil {
		return value, false, err
	}
	socket := filepath.Join("/run/user", strconv.Itoa(os.Geteuid()), "systemd/private")
	if _, err := os.Lstat(socket); errors.Is(err, os.ErrNotExist) {
		return value, false, nil
	} else if err != nil {
		return value, false, ErrUnavailable
	}
	ctx, cancel := context.WithTimeout(ctx, 3*time.Second)
	defer cancel()
	conn, err := nativebus.Connect(ctx)
	if err != nil {
		return value, false, ErrUnavailable
	}
	defer conn.Close()
	manager := conn.Object("org.freedesktop.systemd1", "/org/freedesktop/systemd1")
	err = manager.CallWithContext(ctx, "org.freedesktop.DBus.Properties.Get", dbus.FlagNoAutoStart, "org.freedesktop.systemd1.Manager", property).Store(&value)
	if err != nil {
		return value, false, ErrUnavailable
	}
	return value, true, nil
}

func defaultDirectory(home string) string {
	return filepath.Join(home, ".config", "systemd", "user")
}

// A receipt may outlive the manager's XDG configuration. Accept only the user
// unit suffix, never a runtime, system-wide configuration or vendor directory.
func validDirectory(_ string, dir string) bool {
	if filepath.Clean(dir) != dir || config.CheckPath(dir) != nil || !strings.HasSuffix(dir, "/systemd/user") {
		return false
	}
	base := filepath.Dir(filepath.Dir(dir))
	switch base {
	case "/", "/etc", "/etc/xdg", "/run", "/lib", "/usr/lib", "/usr/local/lib", "/usr/share", "/usr/local/share":
		return false
	}
	return filepath.Dir(base) != "/run/user"
}

func sameDirectory(a, b string) bool {
	// Unit directories need not exist until the first enable. A manager can
	// report a resolved ancestor while the user's configuration uses a link.
	for a != b {
		ai, err := os.Stat(a)
		if err == nil {
			bi, err := os.Stat(b)
			return err == nil && ai.IsDir() && os.SameFile(ai, bi)
		}
		if !os.IsNotExist(err) || filepath.Base(a) != filepath.Base(b) {
			return false
		}
		if _, err := os.Stat(b); !os.IsNotExist(err) {
			return false
		}
		a, b = filepath.Dir(a), filepath.Dir(b)
	}
	return true
}

func managerUnitPaths(ctx context.Context) ([]string, error) {
	value, running, err := managerProperty(ctx, "UnitPath")
	if !running || err != nil {
		return nil, err
	}
	paths, ok := value.Value().([]string)
	if !ok || len(paths) == 0 {
		return nil, ErrUnavailable
	}
	return paths, nil
}

func registrationDirectory(ctx context.Context, home string) (string, error) {
	paths, err := managerUnitPaths(ctx)
	if err != nil {
		return "", err
	}
	return userUnitDirectory(home, paths)
}

func userUnitDirectory(home string, paths []string) (string, error) {
	configDir := defaultDirectory(home)
	if xdg := os.Getenv("XDG_CONFIG_HOME"); filepath.IsAbs(xdg) {
		configDir = filepath.Join(xdg, "systemd", "user")
	}

	// systemd pairs XDG_CONFIG_HOME/systemd/user.control with its persistent
	// user configuration directory. The other control path belongs to the
	// runtime directory. A system or vendor unit path alone is never a choice.
	var managerDir string
	for _, path := range paths {
		if !strings.HasSuffix(path, "/systemd/user.control") {
			continue
		}
		candidate := strings.TrimSuffix(path, ".control")
		if !validDirectory(home, candidate) || slices.Contains(paths, filepath.Join(filepath.Dir(path), "transient")) {
			continue
		}
		if managerDir != "" && !sameDirectory(candidate, managerDir) {
			return "", ErrConflict
		}
		managerDir = candidate
	}
	if managerDir != "" {
		configDir = managerDir
	}
	if !validDirectory(home, configDir) {
		return "", ErrConflict
	}
	// An offline manager will read this directory at its next startup.
	if paths == nil || slices.ContainsFunc(paths, func(path string) bool { return sameDirectory(path, configDir) }) {
		return configDir, nil
	}
	return "", ErrConflict
}

// Check the manager's actual unit search order, including masks and
// overrides, before claiming that it will load the recorded definition.
func checkManager(ctx context.Context, home string, task taskFiles) error {
	paths, err := managerUnitPaths(ctx)
	if err != nil {
		return err
	}
	return checkUnitPaths(home, paths, task)
}

func checkUnitPaths(home string, paths []string, task taskFiles) error {
	dir, err := userUnitDirectory(home, paths)
	if err != nil {
		return err
	}
	if !sameDirectory(dir, filepath.Dir(task.path)) {
		return ErrConflict
	}
	for _, path := range paths {
		// A per-unit drop-in can change ExecStart at any precedence.
		if err := rejectExisting(filepath.Join(path, unit+".d")); err != nil {
			return err
		}
		if !sameDirectory(path, dir) {
			if err := rejectExisting(filepath.Join(path, unit)); err != nil {
				return err
			}
		}
	}
	return nil
}

func rejectExisting(path string) error {
	_, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err == nil {
		return ErrConflict
	}
	return err
}

// Session identifies this systemd user manager lifetime, including time spent
// lingering between logins. All shells and the login task see the same value.
func (*Registration) Session(ctx context.Context) (string, error) {
	value, running, err := managerProperty(ctx, "UserspaceTimestamp")
	if !running || err != nil {
		return "", err
	}
	stamp, ok := value.Value().(uint64)
	if !ok || stamp == 0 {
		return "", ErrUnavailable
	}
	return strconv.FormatUint(stamp, 10), nil
}
