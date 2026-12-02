package autostart

import (
	"bytes"
	"context"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"testing"
	"time"

	"github.com/swqa7697/data-mate/internal/config"
)

// The real GUI domain loads the same plist under a unique label from a
// temporary directory. It never installs it in the account's LaunchAgents.
func launchFixture(t *testing.T, ctx context.Context, task taskFiles) {
	t.Helper()
	uuid, err := config.NewID()
	if err != nil {
		t.Fatal(err)
	}
	label := loginLabel + ".fixture." + uuid
	path := filepath.Join(t.TempDir(), label+".plist")
	raw := bytes.Replace(task.definition, []byte("<string>"+loginLabel+"</string>"), []byte("<string>"+label+"</string>"), 1)
	if err := os.WriteFile(path, raw, 0600); err != nil {
		t.Fatal(err)
	}
	domain := "gui/" + strconv.Itoa(os.Geteuid())
	if out, err := exec.CommandContext(ctx, "/bin/launchctl", "bootstrap", domain, path).CombinedOutput(); err != nil {
		t.Fatalf("bootstrap fixture: %s: %v", out, err)
	}
	t.Cleanup(func() {
		cleanup, done := context.WithTimeout(context.Background(), 5*time.Second)
		defer done()
		if out, err := exec.CommandContext(cleanup, "/bin/launchctl", "bootout", domain, path).CombinedOutput(); err != nil {
			t.Errorf("bootout fixture: %s: %v", out, err)
		}
	})
}

func checkRegistrationDirectory(t *testing.T, r *Registration, id config.Identity) {
	t.Helper()
	ctx := t.Context()
	dir, err := r.Directory(ctx)
	if err != nil || dir != filepath.Join(r.home(), "Library", "LaunchAgents") {
		t.Fatal("user LaunchAgents directory", dir, err)
	}
	if err := r.Disable(ctx, id, filepath.Join(t.TempDir(), "LaunchAgents")); !errors.Is(err, ErrConflict) {
		t.Fatal("accepted unrecordable LaunchAgents directory", err)
	}
}
