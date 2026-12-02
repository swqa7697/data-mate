package autostart

import (
	"bytes"
	"context"
	"encoding/xml"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"

	"golang.org/x/sys/unix"
)

const loginLabel = "com.data-mate.autostart"

func defaultDirectory(home string) string {
	return filepath.Join(home, "Library", "LaunchAgents")
}

func registrationDirectory(ctx context.Context, home string) (string, error) {
	return defaultDirectory(home), ctx.Err()
}

func validDirectory(home, dir string) bool {
	return dir == defaultDirectory(home)
}

func loginTask(dir, exe, installation string) (taskFiles, error) {
	// XML 1.0 cannot round-trip these filesystem names.
	if !utf8.ValidString(exe) || strings.IndexFunc(exe, func(ch rune) bool { return ch < ' ' || ch == 0xfffe || ch == 0xffff }) >= 0 {
		return taskFiles{}, ErrConflict
	}
	var escaped bytes.Buffer
	if err := xml.EscapeText(&escaped, []byte(exe)); err != nil {
		return taskFiles{}, err
	}
	def := `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>Label</key><string>` + loginLabel + `</string>
<key>ProgramArguments</key><array><string>` + escaped.String() + `</string><string>__autostart</string><string>--installation</string><string>` + installation + `</string></array>
<key>LimitLoadToSessionType</key><string>Aqua</string>
<key>RunAtLoad</key><true/>
<key>KeepAlive</key><false/>
<key>Umask</key><integer>63</integer>
</dict></plist>
`
	return taskFiles{path: filepath.Join(dir, loginLabel+".plist"), definition: []byte(def)}, nil
}

type launchOutput struct {
	bytes.Buffer
	truncated bool
}

func (b *launchOutput) Write(data []byte) (int, error) {
	n := len(data)
	if left := (128 << 10) - b.Len(); left < n {
		b.truncated = true
		data = data[:left]
	}
	b.Buffer.Write(data)
	return n, nil
}

func printGUI(parent context.Context, operation string) (*launchOutput, error) {
	ctx, cancel := context.WithTimeout(parent, 3*time.Second)
	defer cancel()
	uid := strconv.Itoa(os.Geteuid())
	cmd := exec.CommandContext(ctx, "/bin/launchctl", operation, "gui/"+uid)
	cmd.Env = []string{"LC_ALL=C", "PATH=/usr/bin:/bin:/usr/sbin:/sbin"}
	var out launchOutput
	cmd.Stdout, cmd.Stderr = &out, &out
	if err := cmd.Run(); err != nil {
		// SSH can have a user domain without an Aqua login domain. In that
		// case there is no pending GUI login launch to suppress.
		if ctx.Err() == nil && strings.TrimSpace(out.String()) == "Could not find domain for user gui: "+uid {
			return nil, nil
		}
		return nil, ErrUnavailable
	}
	return &out, nil
}

func checkManager(ctx context.Context, _ string, _ taskFiles) error {
	out, err := printGUI(ctx, "print-disabled")
	if out == nil || err != nil {
		return err
	}
	if out.truncated || !strings.Contains(out.String(), "disabled services = {") {
		return ErrUnavailable
	}
	for line := range strings.SplitSeq(out.String(), "\n") {
		state, found := strings.CutPrefix(strings.TrimSpace(line), `"`+loginLabel+`" => `)
		if found && state != "enabled" && state != "false" {
			return ErrConflict
		}
	}
	return nil
}

// Session identifies the GUI audit session independently of the calling shell's
// bootstrap domain. Its numeric handle may be reused after a reboot.
func (*Registration) Session(ctx context.Context) (string, error) {
	out, err := printGUI(ctx, "print")
	if out == nil || err != nil {
		return "", err
	}
	if !strings.HasPrefix(out.String(), "gui/"+strconv.Itoa(os.Geteuid())+" = {\n") {
		return "", ErrUnavailable
	}
	for line := range strings.SplitSeq(out.String(), "\n") {
		value, found := strings.CutPrefix(line, "\thandle = ")
		if !found {
			continue
		}
		n, err := strconv.ParseUint(value, 10, 32)
		if err != nil || n == 0 {
			break
		}
		boot, err := unix.Sysctl("kern.bootsessionuuid")
		if err != nil || boot == "" {
			break
		}
		return boot + "-" + value, nil
	}
	return "", ErrUnavailable
}
