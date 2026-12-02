package autostart

import (
	"context"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/swqa7697/data-mate/internal/config"
)

func fixture(t *testing.T) (*Registration, config.Identity) {
	t.Helper()
	home := filepath.Join(t.TempDir(), `user dir & "quotes" %n ${USER}`)
	root, err := config.ProductionRoot(home)
	if err != nil {
		t.Fatal(err)
	}
	id := config.Identity{ID: "ff0f7000-0000-4000-8000-000000000001", Environment: config.Production, RootDigest: root.Digest, Executable: config.ExecutablePath(root)}
	r := New(root)
	r.check = func(context.Context, string, taskFiles) error { return nil }
	return r, id
}

// Existing service fixtures own transient job lifecycles. This scenario owns
// persistent login registration, its partial states and foreign-file recovery.
func TestLoginRegistration(t *testing.T) {
	ctx := t.Context()
	r, id := fixture(t)
	dir := defaultDirectory(r.home())
	task, err := r.task(id, dir)
	if err != nil {
		t.Fatal(err)
	}
	check := func(want bool) {
		t.Helper()
		if got, err := r.Enabled(ctx, id, dir); got != want || err != nil {
			t.Fatalf("registered = %t, want %t (error %v)", got, want, err)
		}
	}
	check(false)
	if err := r.Disable(ctx, id, dir); err != nil {
		t.Fatal("already disabled", err)
	}
	if _, err := os.Stat(filepath.Dir(task.path)); !os.IsNotExist(err) {
		t.Fatal("empty inspection created registration directory", err)
	}
	for range 2 {
		if err := r.Enable(ctx, id, dir); err != nil {
			t.Fatal(err)
		}
		check(true)
	}
	foreign := id
	foreign.ID = "ff0f7000-0000-4000-8000-000000000002"
	if err := r.Disable(ctx, foreign, dir); !errors.Is(err, ErrConflict) {
		t.Fatal("foreign installation removed login task", err)
	}
	check(true)
	if task.link != "" {
		// An operator's disable removes the wants link only. Reconcile that
		// on the next explicit enable without overwriting an unrelated link.
		if err := os.Remove(task.link); err != nil {
			t.Fatal(err)
		}
		check(false)
		if err := os.Symlink("/foreign", task.link); err != nil {
			t.Fatal(err)
		}
		if err := r.Enable(ctx, id, dir); !errors.Is(err, ErrConflict) {
			t.Fatal("foreign dependency replaced", err)
		}
		if err := os.Remove(task.link); err != nil {
			t.Fatal(err)
		}
		if err := r.Enable(ctx, id, dir); err != nil {
			t.Fatal("repair partial registration", err)
		}
	}
	if err := os.WriteFile(task.path, []byte("user-edited job"), 0600); err != nil {
		t.Fatal(err)
	}
	if err := r.Disable(ctx, id, dir); !errors.Is(err, ErrConflict) {
		t.Fatal("changed job removed", err)
	}
	if err := os.WriteFile(task.path, task.definition, 0600); err != nil {
		t.Fatal(err)
	}
	if err := r.Disable(ctx, id, dir); err != nil {
		t.Fatal(err)
	}
	check(false)
	checkRegistrationDirectory(t, r, id)
}

// No existing native suite loads a persistent login task. Bootstrap the
// generated OS descriptor under an isolated fixture name, then verify the
// arguments actually delivered to an executable with a nontrivial home path.
func TestNativeLoginTask(t *testing.T) {
	if os.Getenv("DATA_MATE_NATIVE_TEST") != "1" {
		t.Skip("requires DATA_MATE_NATIVE_TEST=1 and a running native user login manager")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 15*time.Second)
	defer cancel()
	r, id := fixture(t)
	session, err := r.Session(ctx)
	if err != nil || session == "" {
		t.Fatalf("user login manager unavailable: %q %v", session, err)
	}
	dir, err := r.Directory(ctx)
	if err != nil {
		t.Fatal("resolve the user's login task directory", err)
	}
	task, err := r.task(id, dir)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Dir(id.Executable), 0700); err != nil {
		t.Fatal(err)
	}
	script := "#!/bin/sh\nprintf '%s\\n' \"$@\" > \"$0.out\" && /bin/mv \"$0.out\" \"$0.args\"\n"
	if err := os.WriteFile(id.Executable, []byte(script), 0700); err != nil {
		t.Fatal(err)
	}
	launchFixture(t, ctx, task)
	tick := time.NewTicker(10 * time.Millisecond)
	defer tick.Stop()
	for {
		data, err := os.ReadFile(id.Executable + ".args")
		if err == nil {
			if string(data) != strings.Join([]string{"__autostart", "--installation", id.ID, ""}, "\n") {
				t.Fatalf("unexpected login invocation %q", data)
			}
			break
		}
		if !os.IsNotExist(err) {
			t.Fatal(err)
		}
		select {
		case <-ctx.Done():
			t.Fatal("timed out waiting for native login fixture", ctx.Err())
		case <-tick.C:
		}
	}
	if later, err := r.Session(ctx); err != nil || later != session {
		t.Fatalf("changed manager lifetime: %q -> %q: %v", session, later, err)
	}
}
