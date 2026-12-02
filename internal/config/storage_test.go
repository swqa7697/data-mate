package config

import (
	"bufio"
	"bytes"

	"context"
	"encoding/json"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"sync"
	"testing"
	"time"
)

func storageFixture(t *testing.T) (*Store, Root) {
	t.Helper()
	path := t.TempDir()
	if err := os.Chmod(path, 0700); err != nil {
		t.Fatal(err)
	}
	root, err := ResolveRoot(path, "")
	if err != nil {
		t.Fatal(err)
	}
	s, err := Open(context.Background(), root, nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { s.Close() })
	return s, root
}
func profileLease(t *testing.T, s *Store, write bool) *Lease {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	t.Cleanup(cancel)
	var l *Lease
	var err error
	if write {
		l, err = s.WriteLease(ctx)
	} else {
		l, err = s.ReadLease(ctx)
	}
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(l.Release)
	return l
}

// Parsing/root-resolution regressions cannot exercise durable files or leases.
// This scenario owns the filesystem safety and fresh-snapshot failure contracts.
func TestOwnedStorage(t *testing.T) {
	empty := t.TempDir()
	if err := os.Chmod(empty, 0700); err != nil {
		t.Fatal(err)
	}
	uninitialized, err := ResolveRoot(empty, "")
	if err != nil {
		t.Fatal(err)
	}
	if opened, err := OpenExisting(t.Context(), uninitialized); err == nil {
		opened.Close()
		t.Fatal("inspection initialized state")
	}
	entries, err := os.ReadDir(empty)
	if err != nil || len(entries) != 0 {
		t.Fatal("inspection created artifacts")
	}

	s, root := storageFixture(t)
	l := profileLease(t, s, true)
	p, rev, err := l.ProfileSnapshot()
	if err != nil || len(p.Connections) != 0 {
		t.Fatal("initial snapshot", err)
	}
	var fixture Profiles
	if json.Unmarshal(profileFixture(t), &fixture) != nil {
		t.Fatal("fixture")
	}
	next, err := l.SaveProfiles(fixture, rev)
	if err != nil || next == rev {
		t.Fatal("publish", err)
	}
	if _, err := l.SaveProfiles(p, rev); !errors.Is(err, ErrRevision) {
		t.Fatal("stale preview changed profiles", err)
	}
	l.Release()
	readOnly, err := OpenExisting(t.Context(), root)
	if err != nil {
		t.Fatal(err)
	}
	readLease, err := readOnly.ReadLease(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	_, observed, err := readLease.ProfileSnapshot()
	readLease.Release()
	readOnly.Close()
	if err != nil || observed != next {
		t.Fatal("existing-only snapshot", err)
	}
	// Ladder 2: extend passive snapshots/publication with a historical settings
	// record. Reading resets even custom old limits without changing SQLite;
	// the next ordinary save marks new settings and must preserve them thereafter.
	legacyWrite, err := s.WriteLease(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	db, err := legacyWrite.database()
	if err != nil {
		t.Fatal(err)
	}
	legacyRaw, _ := json.Marshal(fixture.Connections[0])
	var legacyProfile map[string]json.RawMessage
	if json.Unmarshal(legacyRaw, &legacyProfile) != nil {
		t.Fatal("legacy fixture")
	}
	legacyProfile["limits"] = json.RawMessage(`{"query_timeout_ms":750,"max_rows":12,"max_result_bytes":2048}`)
	legacyRaw, _ = json.Marshal(legacyProfile)
	if _, err = db.ExecContext(t.Context(), "UPDATE profiles SET settings=? WHERE id=?", legacyRaw, fixture.Connections[0].ID); err != nil {
		t.Fatal(err)
	}
	legacyWrite.Release()
	beforeMigration, err := os.ReadFile(filepath.Join(root.Path, "data-mate.db"))
	if err != nil {
		t.Fatal(err)
	}
	migrated, migratedRevision, err := Preview(t.Context(), root)
	if err != nil || *migrated.Connections[0].Limits != DefaultLimits() {
		t.Fatal("historical custom limits retained", err)
	}
	afterMigration, err := os.ReadFile(filepath.Join(root.Path, "data-mate.db"))
	if err != nil || !bytes.Equal(beforeMigration, afterMigration) {
		t.Fatal("passive migration wrote state", err)
	}
	customLimits := Limits{300001, 60000, 2 << 20}
	migrated.Connections[0].Limits = &customLimits
	publish, err := s.WriteLease(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	_, err = publish.SaveProfiles(migrated, migratedRevision)
	publish.Release()
	if err != nil {
		t.Fatal(err)
	}
	retained, _, err := Preview(t.Context(), root)
	if err != nil || *retained.Connections[0].Limits != customLimits {
		t.Fatal("versioned settings reset again", err)
	}
	// A null/unknown policy version is corruption, not an absent legacy marker.
	// Snapshot decoding must reject it before normalization can erase evidence.
	validRaw, _ := json.Marshal(retained.Connections[0])
	for _, invalidVersion := range []string{"null", "3"} {
		badRaw := bytes.Replace(validRaw, []byte(`"version":2`), []byte(`"version":`+invalidVersion), 1)
		writer, err := s.WriteLease(t.Context())
		if err != nil {
			t.Fatal(err)
		}
		db, err := writer.database()
		if err != nil {
			t.Fatal(err)
		}
		_, err = db.ExecContext(t.Context(), "UPDATE profiles SET settings=? WHERE id=?", badRaw, retained.Connections[0].ID)
		writer.Release()
		if err != nil {
			t.Fatal(err)
		}
		if _, _, err = Preview(t.Context(), root); err == nil {
			t.Fatal("invalid limits version accepted", invalidVersion)
		}
		writer, err = s.WriteLease(t.Context())
		if err != nil {
			t.Fatal(err)
		}
		db, err = writer.database()
		if err != nil {
			t.Fatal(err)
		}
		_, err = db.ExecContext(t.Context(), "UPDATE profiles SET settings=? WHERE id=?", validRaw, retained.Connections[0].ID)
		writer.Release()
		if err != nil {
			t.Fatal(err)
		}
	}
	// Development-only identities are rejected without upgrading their inventory.
	originalIdentity, _ := os.ReadFile(filepath.Join(root.Path, "installation.json"))
	legacy := s.identity
	legacy.Version = 1
	raw, _ := json.Marshal(legacy)
	if err = os.WriteFile(filepath.Join(root.Path, "installation.json"), raw, 0600); err != nil {
		t.Fatal(err)
	}
	if _, _, err = Preview(t.Context(), root); !errors.Is(err, ErrObsolete) {
		t.Fatal("obsolete state accepted", err)
	}
	if err = os.WriteFile(filepath.Join(root.Path, "installation.json"), originalIdentity, 0600); err != nil {
		t.Fatal(err)
	}
	// An absolute executable field cannot grant authority over arbitrary files.
	foreignExecutable := s.identity
	foreignExecutable.Executable = filepath.Join(t.TempDir(), "data-mate")
	raw, _ = json.Marshal(foreignExecutable)
	if err = os.WriteFile(filepath.Join(root.Path, "installation.json"), raw, 0600); err != nil {
		t.Fatal(err)
	}
	if _, err = OpenLifecycle(t.Context(), root); !errors.Is(err, ErrOwnership) {
		t.Fatal("foreign executable binding accepted", err)
	}
	if err = os.WriteFile(filepath.Join(root.Path, "installation.json"), originalIdentity, 0600); err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(root.Path, "data-mate.db")
	for _, kind := range []string{"mode", "symlink", "hardlink", "directory", "missing", "malformed"} {
		original, err := os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
		switch kind {
		case "mode":
			err = os.Chmod(path, 0644)
		case "symlink":
			err = os.Rename(path, path+".saved")
			if err == nil {
				err = os.Symlink(path+".saved", path)
			}
		case "hardlink":
			err = os.Link(path, path+".saved")
		case "directory":
			err = os.Rename(path, path+".saved")
			if err == nil {
				err = os.Mkdir(path, 0700)
			}
		case "missing":
			err = os.Rename(path, path+".saved")
		case "malformed":
			err = os.WriteFile(path, []byte(`{"version":1,"connections":[] ,"unknown":1}`), 0600)
		}
		if err != nil {
			t.Fatal(kind, err)
		}
		lease := profileLease(t, s, false)
		if _, _, err := lease.ProfileSnapshot(); err == nil {
			t.Fatal("unsafe snapshot accepted", kind)
		}
		lease.Release()
		switch kind {
		case "mode":
			err = os.Chmod(path, 0600)
		case "symlink", "directory":
			err = os.Remove(path)
			if err == nil {
				err = os.Rename(path+".saved", path)
			}
		case "hardlink":
			err = os.Remove(path + ".saved")
		case "missing":
			err = os.Rename(path+".saved", path)
		case "malformed":
			err = os.WriteFile(path, original, 0600)
		}
		if err != nil {
			t.Fatal(kind, err)
		}
	}
	// Interrupted initialization must not create tables in an existing foreign DB.
	isolated, foreignRoot := storageFixture(t)
	held := profileLease(t, isolated, true)
	db, e := held.database()
	if e != nil {
		t.Fatal(e)
	}
	if _, e = db.Exec("UPDATE installation SET root_digest='foreign'; DROP TABLE keyset"); e != nil {
		t.Fatal(e)
	}
	held.Release()
	identity := isolated.identity
	identity.ProfilesEstablished = false
	rawIdentity, _ := json.Marshal(identity)
	if e = os.WriteFile(filepath.Join(foreignRoot.Path, "installation.json"), rawIdentity, 0600); e != nil {
		t.Fatal(e)
	}
	databaseBefore, e := os.ReadFile(filepath.Join(foreignRoot.Path, databasePath))
	if e != nil {
		t.Fatal(e)
	}
	if retry, e := Open(t.Context(), foreignRoot, nil); e == nil {
		retry.Close()
		t.Fatal("foreign initialization resumed")
	}
	databaseAfter, e := os.ReadFile(filepath.Join(foreignRoot.Path, databasePath))
	if e != nil || !bytes.Equal(databaseBefore, databaseAfter) {
		t.Fatal("foreign database mutated", e)
	}
	// A lock removed by purge/recreation cannot silently confer authority.
	lease := profileLease(t, s, true)
	lockPath := filepath.Join(root.Path, "state.lock")
	if err := os.Rename(lockPath, lockPath+".old"); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(lockPath, nil, 0600); err != nil {
		t.Fatal(err)
	}
	if _, _, err := lease.ProfileSnapshot(); !errors.Is(err, ErrStale) {
		t.Fatal("old inode retained authority", err)
	}
	lease.Release()
}

// A crash between any publication boundaries leaves a whole old/new document.
// There are no new per-boundary subtests; each failure names its boundary.
func TestPublicationRecovery(t *testing.T) {
	t.Run("development environment migration preserves credential namespace", func(t *testing.T) {
		store, root := storageFixture(t)
		life, err := store.Lifecycle(t.Context())
		if err != nil {
			t.Fatal(err)
		}
		original := life.Identity()
		life.Release()
		raw, err := os.ReadFile(filepath.Join(root.Path, "installation.json"))
		if err != nil {
			t.Fatal(err)
		}
		var legacy map[string]any
		if err = json.Unmarshal(raw, &legacy); err != nil {
			t.Fatal(err)
		}
		legacy["version"] = 2
		legacy["owned"] = previousOwnedPaths
		delete(legacy, "environment")
		delete(legacy, "pending")
		raw, err = json.Marshal(legacy)
		if err != nil {
			t.Fatal(err)
		}
		if err = os.WriteFile(filepath.Join(root.Path, "installation.json"), raw, 0600); err != nil {
			t.Fatal(err)
		}
		reopened, err := Open(t.Context(), root, nil)
		if err != nil {
			t.Fatal(err)
		}
		defer reopened.Close()
		migrated, err := reopened.Lifecycle(t.Context())
		if err != nil {
			t.Fatal(err)
		}
		defer migrated.Release()
		id := migrated.Identity()
		if id.Version != 3 || id.Environment != Development || id.ID != original.ID || id.KeyAccount != original.KeyAccount {
			t.Fatal("migration changed namespace", id)
		}
		production := root
		production.Environment = Production
		if foreign, err := OpenExisting(t.Context(), production); err == nil {
			foreign.Close()
			t.Fatal("development identity adopted as production")
		}
	})

	for _, point := range []string{"before-commit", "after-commit"} {
		s, root := storageFixture(t)
		l := profileLease(t, s, true)
		_, rev, err := l.ProfileSnapshot()
		if err != nil {
			t.Fatal(err)
		}
		p, _, err := DecodeProfiles(bytes.NewReader(profileFixture(t)))
		if err != nil {
			t.Fatal(err)
		}
		hit := false
		s.fault = func(op, path string) error {
			if !hit && op == point && path == "data-mate.db" {
				hit = true
				return errors.New("injected boundary failure")
			}
			return nil
		}
		if _, err := l.SaveProfiles(p, rev); err == nil || !hit {
			t.Fatal(point, "boundary not reached")
		}
		l.Release()
		s.fault = nil
		reopened, err := Open(context.Background(), root, nil)
		if err != nil {
			t.Fatal(point, err)
		}
		snap := profileLease(t, reopened, false)
		got, _, err := snap.ProfileSnapshot()
		snap.Release()
		reopened.Close()
		if err != nil || len(got.Connections) > 1 {
			t.Fatal(point, "torn publication", err)
		}
	}
	// Force dirty pages out before an abrupt exit: passive reads must preserve the
	// hot journal, and an explicit writer must let SQLite roll it back.
	s, root := storageFixture(t)
	lease := profileLease(t, s, true)
	_, rev, e := lease.ProfileSnapshot()
	if e != nil {
		t.Fatal(e)
	}
	profiles, _, e := DecodeProfiles(bytes.NewReader(profileFixture(t)))
	if e != nil {
		t.Fatal(e)
	}
	if _, e = lease.SaveProfiles(profiles, rev); e != nil {
		t.Fatal(e)
	}
	lease.Release()
	ctx, cancel := context.WithTimeout(t.Context(), 5*time.Second)
	child := exec.CommandContext(ctx, os.Args[0], "-test.run=^TestStateLeases$")
	child.Env = append(os.Environ(), "DATA_MATE_LOCK_HELPER=sqlite-crash", "DATA_MATE_LOCK_ROOT="+root.Path)
	output, e := child.CombinedOutput()
	cancel()
	var exit *exec.ExitError
	if !errors.As(e, &exit) || exit.ExitCode() != 77 {
		t.Fatalf("SQLite crash fixture: %v %s", e, output)
	}
	journal := filepath.Join(root.Path, databasePath+"-journal")
	before, e := os.ReadFile(journal)
	if e != nil {
		t.Fatal(e)
	}
	if _, _, e = Preview(t.Context(), root); !errors.Is(e, ErrRecovery) {
		t.Fatal("passive hot journal recovery", e)
	}
	after, e := os.ReadFile(journal)
	if e != nil || !bytes.Equal(before, after) {
		t.Fatal("passive read changed hot journal", e)
	}
	reopened, e := Open(t.Context(), root, nil)
	if e != nil {
		t.Fatal(e)
	}
	reopened.Close()
	restored, _, e := Preview(t.Context(), root)
	if e != nil || len(restored.Connections) != 1 {
		t.Fatal("SQLite recovery", e)
	}
	// Final cleanup must reopen across identity and lock deletion, using the
	// terminal receipt when the primary identity has already disappeared.
	for _, path := range []string{"state.lock", "state-gate.lock", "installation.json", "lifecycle.lock", "purge.json"} {
		for _, point := range []string{"before-unlink", "after-unlink"} {
			if path == "purge.json" && point == "after-unlink" {
				continue
			} // receipt deletion commits terminal cleanup
			s, root := storageFixture(t)
			life, err := s.Lifecycle(t.Context())
			if err != nil {
				t.Fatal(err)
			}
			state, err := life.CleanupLease(t.Context())
			if err != nil {
				t.Fatal(err)
			}
			if err = state.BeginPurge(); err != nil {
				t.Fatal(err)
			}
			hit := false
			s.fault = func(op, name string) error {
				if !hit && op == point && name == path {
					hit = true
					return errors.New("cleanup interruption")
				}
				return nil
			}
			err = state.FinishPurge()
			state.Release()
			life.Release()
			s.fault = nil
			if err == nil || !hit {
				t.Fatal("missing cleanup boundary", path, point, err)
			}
			reopened, err := OpenLifecycle(t.Context(), root)
			if err != nil {
				t.Fatal("cleanup reopen", path, point, err)
			}
			life, err = reopened.Lifecycle(t.Context())
			if err != nil {
				t.Fatal("cleanup lifecycle", path, point, err)
			}
			state, err = life.CleanupLease(t.Context())
			if err != nil {
				t.Fatal("cleanup state", path, point, err)
			}
			if err = state.BeginPurge(); err != nil {
				t.Fatal("cleanup tombstone", err)
			}
			err = state.FinishPurge()
			state.Release()
			life.Release()
			reopened.Close()
			if err != nil {
				t.Fatal("cleanup retry", path, point, err)
			}
			if _, err = os.Lstat(root.Path); !os.IsNotExist(err) {
				t.Fatal("cleanup left root", err)
			}
		}
	}

}

// TestStateLeases exercises independent flock ownership, writer preference,
// cancellation, and cross-process stale-inode/identity rejection using pipes.
func TestStateLeases(t *testing.T) {
	if mode := os.Getenv("DATA_MATE_LOCK_HELPER"); mode != "" {
		lockHelper(t, mode)
		return
	}
	s, root := storageFixture(t)
	first := profileLease(t, s, false)
	second := profileLease(t, s, false)
	ctx, cancel := context.WithTimeout(context.Background(), 40*time.Millisecond)
	defer cancel()
	if _, err := s.WriteLease(ctx); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatal("writer bypassed readers", err)
	}
	first.Release()
	ctx2, cancel2 := context.WithTimeout(context.Background(), 40*time.Millisecond)
	defer cancel2()
	if _, err := s.WriteLease(ctx2); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatal("one release unlocked another reader", err)
	}
	second.Release()
	// Independent process holds a shared lease until stdin closes.
	child := startLockHelper(t, root, "hold")
	ctx3, cancel3 := context.WithTimeout(context.Background(), 40*time.Millisecond)
	defer cancel3()
	if _, err := s.WriteLease(ctx3); !errors.Is(err, context.DeadlineExceeded) {
		t.Fatal("process lease ignored", err)
	}
	child.finish()
	// Many goroutine writers across independent Store handles share the same queue.
	const writers = 24
	var wg sync.WaitGroup
	errs := make(chan error, writers)
	for i := 0; i < writers; i++ {
		wg.Go(func() {
			other, err := Open(context.Background(), root, nil)
			if err != nil {
				errs <- err
				return
			}
			defer other.Close()
			ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
			defer cancel()
			l, err := other.WriteLease(ctx)
			if err != nil {
				errs <- err
				return
			}
			defer l.Release()
			p, rev, err := l.ProfileSnapshot()
			if err == nil {
				_, err = l.SaveProfiles(p, rev)
			}
			errs <- err
		})
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		if err != nil {
			t.Fatal(err)
		}
	}

	// Independent processes mutate the same document, proving that flock protects
	// read-modify-write across processes rather than just goroutines.
	children := make([]lockChild, 0, 6)
	for i := 0; i < 6; i++ {
		children = append(children, startLockHelper(t, root, "write"))
	}
	for _, child := range children {
		child.finish()
	}
	inspect := profileLease(t, s, false)
	profiles, _, err := inspect.ProfileSnapshot()
	inspect.Release()
	if err != nil || len(profiles.Connections) != 6 {
		t.Fatal("cross-process updates lost", err)
	}
	// A queued writer must be admitted ahead of new in-process readers.
	reader := profileLease(t, s, false)
	acquired := make(chan *Lease, 1)
	writerErr := make(chan error, 1)
	go func() {
		l, e := s.WriteLease(context.Background())
		if e != nil {
			writerErr <- e
			return
		}
		acquired <- l
	}()
	deadline := time.Now().Add(5 * time.Second)
	for {
		s.local.state.mu.Lock()
		waiting := s.local.state.waiting
		s.local.state.mu.Unlock()
		if waiting > 0 {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("writer never queued")
		}
		runtime.Gosched()
	}
	lateContext, lateCancel := context.WithTimeout(context.Background(), 40*time.Millisecond)
	if l, e := s.ReadLease(lateContext); !errors.Is(e, context.DeadlineExceeded) {
		if l != nil {
			l.Release()
		}
		t.Fatal("late reader bypassed writer", e)
	}
	lateCancel()
	reader.Release()
	select {
	case writer := <-acquired:
		writer.Release()
	case e := <-writerErr:
		t.Fatal(e)
	case <-time.After(5 * time.Second):
		t.Fatal("writer failed to progress")
	}
	// Lifecycle initialization waits for purge and cannot recreate an active root.
	purge := profileLeaseForPurge(t, s)
	openContext, openCancel := context.WithTimeout(context.Background(), 40*time.Millisecond)
	if other, e := Open(openContext, root, nil); !errors.Is(e, context.DeadlineExceeded) {
		if other != nil {
			other.Close()
		}
		t.Fatal("initialization bypassed purge lifecycle", e)
	}
	openCancel()
	purge.Release()
	// P8 lifecycle publication and stale waiters obey the same independent OS
	// lease protocol as state writers. A tombstone cannot be bypassed by build.
	life, err := s.Lifecycle(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	timeout, done := context.WithTimeout(t.Context(), 30*time.Millisecond)
	if lease, e := s.PurgeLease(timeout); !errors.Is(e, context.DeadlineExceeded) {
		if lease != nil {
			lease.Release()
		}
		t.Fatal("purge bypassed lifecycle", e)
	}
	done()
	waiter := startLockHelper(t, root, "lifecycle-stale")
	lifePath := filepath.Join(root.Path, "lifecycle.lock")
	if err := os.Rename(lifePath, lifePath+".retired"); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(lifePath, nil, 0600); err != nil {
		t.Fatal(err)
	}
	life.Release()
	waiter.finish()
	// Waiter captured old state inode, then a simulated purge unlinks it. It must
	// fail after acquiring the old lock instead of writing into the new installation.
	held := profileLease(t, s, false)
	stale := startLockHelper(t, root, "stale")
	// Wait for child to hold admission: it has opened state.lock and is waiting.
	statePath := filepath.Join(root.Path, "state.lock")
	if err := os.Rename(statePath, statePath+".retired"); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(statePath, nil, 0600); err != nil {
		t.Fatal(err)
	}
	held.Release()
	stale.finish()
	// A cached Store opened before purge must not publish a new executable
	// after the tombstone, even when it later acquires lifecycle successfully.
	other, otherRoot := storageFixture(t)
	cached, err := OpenLifecycle(t.Context(), otherRoot)
	if err != nil {
		t.Fatal(err)
	}
	defer cached.Close()
	tombstone, err := other.PurgeLease(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	if err = tombstone.BeginPurge(); err != nil {
		t.Fatal(err)
	}
	tombstone.Release()
	staleSnapshot, err := cached.Lifecycle(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	if !staleSnapshot.Identity().Purging {
		t.Fatal("cached lifecycle hid pending purge")
	}
	staleSnapshot.Release()
	publication, err := other.Lifecycle(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	if err = publication.InstallBinary(t.Context(), ".data-mate.fixture"); !errors.Is(err, ErrPurging) {
		t.Fatal("build bypassed purge tombstone", err)
	}
	publication.Release()
	// Real final purge, not a renamed-lock simulation: both an installer and a
	// writer captured old descriptors and must refuse a recreated installation.
	cleanupStore, cleanupRoot := storageFixture(t)
	if err = os.WriteFile(filepath.Join(cleanupRoot.Path, "unrelated"), []byte("keep"), 0600); err != nil {
		t.Fatal(err)
	}
	cleanupLife, err := cleanupStore.Lifecycle(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	cleanupState, err := cleanupLife.CleanupLease(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	installer := startLockHelper(t, cleanupRoot, "install-stale")
	writer := startLockHelper(t, cleanupRoot, "purge-stale")
	if err = cleanupState.BeginPurge(); err != nil {
		t.Fatal(err)
	}
	if err = cleanupState.FinishPurge(); err != nil {
		t.Fatal(err)
	}
	cleanupState.Release()
	cleanupLife.Release()
	installer.finish()
	writer.finish()
	recreated, err := Open(t.Context(), cleanupRoot, nil)
	if err != nil {
		t.Fatal(err)
	}
	recreated.Close()
	if lease, err := cleanupStore.WriteLease(t.Context()); !errors.Is(err, ErrStale) {
		if lease != nil {
			lease.Release()
		}
		t.Fatal("old store accessed recreated root", err)
	}

}

type lockChild struct{ finish func() }

func startLockHelper(t *testing.T, root Root, mode string) lockChild {
	t.Helper()
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	t.Cleanup(cancel)
	cmd := exec.CommandContext(ctx, os.Args[0], "-test.run=^TestStateLeases$")
	cmd.Env = append(os.Environ(), "DATA_MATE_LOCK_HELPER="+mode, "DATA_MATE_LOCK_ROOT="+root.Path)
	input, err := cmd.StdinPipe()
	if err != nil {
		t.Fatal(err)
	}
	output, err := cmd.StdoutPipe()
	if err != nil {
		t.Fatal(err)
	}
	cmd.Stderr = os.Stderr
	if err := cmd.Start(); err != nil {
		t.Fatal(err)
	}
	scanner := bufio.NewScanner(output)
	if !scanner.Scan() || scanner.Text() != "ready" {
		t.Fatal("child not ready")
	}
	return lockChild{func() {
		input.Close()
		for scanner.Scan() {
		}
		if err := cmd.Wait(); err != nil {
			t.Fatal("lock child", err)
		}
	}}
}
func lockHelper(t *testing.T, mode string) {
	root, err := ResolveRoot(os.Getenv("DATA_MATE_LOCK_ROOT"), "")
	if err != nil {
		t.Fatal(err)
	}
	if mode == "install-stale" {
		opened, err := Open(t.Context(), root, func(op, path string) error {
			if op == "lock-open" && path == "lifecycle.lock" {
				fmt.Println("ready")
			}
			return nil
		})
		if opened != nil {
			opened.Close()
		}
		if !errors.Is(err, ErrStale) {
			t.Fatal("purge versus installer", err)
		}
		return
	}
	var s *Store
	if mode == "lifecycle-stale" || mode == "purge-stale" {
		s, err = OpenExisting(context.Background(), root)
	} else {
		s, err = Open(context.Background(), root, nil)
	}
	if err != nil {
		t.Fatal(err)
	}
	defer s.Close()
	if mode == "lifecycle-stale" {
		s.fault = func(op, path string) error {
			if op == "lock-open" && path == "lifecycle.lock" {
				fmt.Println("ready")
			}
			return nil
		}
		ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		l, e := s.Lifecycle(ctx)
		if l != nil {
			l.Release()
		}
		if !errors.Is(e, ErrStale) {
			t.Fatal("stale lifecycle waiter", e)
		}
		return
	}

	if mode == "sqlite-crash" {
		lease, e := s.WriteLease(t.Context())
		if e != nil {
			t.Fatal(e)
		}
		defer lease.Release()
		db, e := lease.database()
		if e != nil {
			t.Fatal(e)
		}
		if _, e = db.Exec("PRAGMA cache_size=1"); e != nil {
			t.Fatal(e)
		}
		tx, e := db.Begin()
		if e != nil {
			t.Fatal(e)
		}
		if _, e = tx.Exec("UPDATE profiles SET settings=?", bytes.Repeat([]byte("x"), 900000)); e != nil {
			t.Fatal(e)
		}
		os.Exit(77)
	}
	if mode == "write" {
		fmt.Println("ready")
		l, err := s.WriteLease(context.Background())
		if err != nil {
			t.Fatal(err)
		}
		defer l.Release()
		p, rev, err := l.ProfileSnapshot()
		if err != nil {
			t.Fatal(err)
		}
		fixture, _, err := DecodeProfiles(bytes.NewReader(profileFixture(t)))
		if err != nil {
			t.Fatal(err)
		}
		c := fixture.Connections[0]
		c.ID, err = NewID()
		if err != nil {
			t.Fatal(err)
		}
		c.Alias = fmt.Sprintf("process-%d", os.Getpid())
		p.Connections = append(p.Connections, c)
		if _, err := l.SaveProfiles(p, rev); err != nil {
			t.Fatal(err)
		}
		return
	}
	if mode == "hold" {
		l, err := s.ReadLease(context.Background())
		if err != nil {
			t.Fatal(err)
		}
		defer l.Release()
		fmt.Println("ready")
		_, _ = bufio.NewReader(os.Stdin).ReadByte()
		return
	}
	s.fault = func(op, path string) error {
		if op == "lock-open" && ((mode == "purge-stale" && path == "state-gate.lock") || (mode != "purge-stale" && path == "state.lock")) {
			fmt.Println("ready")
		}
		return nil
	}
	ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
	defer cancel()
	l, err := s.WriteLease(ctx)
	if l != nil {
		l.Release()
	}
	if !errors.Is(err, ErrStale) {
		t.Fatal("stale waiter result", err)
	}
}

func profileLeaseForPurge(t *testing.T, s *Store) *Lease {
	t.Helper()
	l, e := s.PurgeLease(context.Background())
	if e != nil {
		t.Fatal(e)
	}
	t.Cleanup(l.Release)
	return l
}
