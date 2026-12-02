package service

import (
	"context"
	"errors"
	"net"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"

	"github.com/swqa7697/data-mate/internal/config"
	"github.com/swqa7697/data-mate/internal/database"
	"github.com/swqa7697/data-mate/internal/vault"
)

type noKeys struct{}

// cleanupKeys observes exact deletion without ever loading real credentials.
type cleanupKeys struct {
	noKeys
	err     error
	digests []string
	prepare func(context.Context, string) error
}

func (k *cleanupKeys) PrepareDelete(ctx context.Context, account string) error {
	if k.prepare != nil {
		return k.prepare(ctx, account)
	}
	return nil
}
func (k *cleanupKeys) Delete(_ context.Context, digest string) error {
	k.digests = append(k.digests, digest)
	return k.err
}

func (noKeys) Load(context.Context, string) ([]byte, error) {
	return nil, errors.New("unexpected key load")
}
func (noKeys) CreateIfAbsent(context.Context, string, []byte) ([]byte, error) {
	return nil, errors.New("unexpected key creation")
}
func (noKeys) Delete(context.Context, string) error { return errors.New("unexpected key deletion") }

type observedDriver struct {
	database.Driver
	mu          sync.Mutex
	invalidated []string
	closed      bool
}

func (d *observedDriver) Invalidate(id string) {
	d.mu.Lock()
	defer d.mu.Unlock()
	d.invalidated = append(d.invalidated, id)
}
func (d *observedDriver) Test(context.Context, database.Access) (database.Readiness, error) {
	return database.Readiness{Stage: "read_only"}, nil
}
func (d *observedDriver) ValidateProfile(config.Profile) error { return nil }
func (d *observedDriver) DescribeDatabase(context.Context, database.Access) (database.DatabaseDescription, error) {
	return database.DatabaseDescription{}, ErrUnavailable
}
func (d *observedDriver) Close()       { d.mu.Lock(); defer d.mu.Unlock(); d.closed = true }
func (d *observedDriver) retired() int { d.mu.Lock(); defer d.mu.Unlock(); return len(d.invalidated) }
func serviceFixture(t *testing.T, environments ...config.Environment) (*config.Store, config.Root) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "data-mate")
	if err := os.Chmod(filepath.Dir(path), 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Mkdir(path, 0700); err != nil {
		t.Fatal(err)
	}
	if err := os.Chmod(path, 0700); err != nil {
		t.Fatal(err)
	}
	root, err := config.ResolveRoot(path, "")
	if err != nil {
		t.Fatal(err)
	}
	if len(environments) != 0 {
		root.Environment = environments[0]
	}
	s, err := config.Open(t.Context(), root, nil)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { s.Close() })
	return s, root
}
func putProfiles(t *testing.T, s *config.Store, p config.Profiles) {
	t.Helper()
	l, err := s.WriteLease(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	defer l.Release()
	_, rev, err := l.ProfileSnapshot()
	if err != nil {
		t.Fatal(err)
	}
	if _, err = l.SaveProfiles(p, rev); err != nil {
		t.Fatal(err)
	}
}
func fixtureProfile() config.Profile {
	limits := config.DefaultLimits()
	return config.Profile{ID: "936e3468-5b48-4ef2-9a89-964449f06d98", Alias: "fixture", Driver: "postgres", Connection: config.Connection{Host: "127.0.0.1", Port: 1, Database: "fixture", Username: "reader"}, Transport: config.Transport{TLS: config.TLS{Mode: "disabled"}}, Limits: &limits}
}

type fakeLaunch struct {
	mu            sync.Mutex
	job           job
	starts, stops int
	cancel        context.CancelFunc
	done          chan error
	noReady       bool
	keys          vault.KeyProvider
	driver        database.Driver
}

// admissionLaunch schedules a competing start at a specific launchd boundary.
type admissionLaunch struct {
	launchManager
	beforeInspect   func()
	beforeBootstrap func()
}

func (l admissionLaunch) Inspect(ctx context.Context, root config.Root) (job, error) {
	if l.beforeInspect != nil {
		l.beforeInspect()
	}
	return l.launchManager.Inspect(ctx, root)
}

func (l admissionLaunch) Bootstrap(ctx context.Context, root config.Root) error {
	if l.beforeBootstrap != nil {
		l.beforeBootstrap()
	}
	return l.launchManager.Bootstrap(ctx, root)
}

func (f *fakeLaunch) Inspect(_ context.Context, _ config.Root) (job, error) {
	f.mu.Lock()
	defer f.mu.Unlock()
	return f.job, nil
}
func (f *fakeLaunch) Bootstrap(ctx context.Context, root config.Root) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	if f.job.Present {
		return ErrConflict
	}
	s, err := config.OpenExisting(ctx, root)
	if err != nil {
		return err
	}
	l, err := s.ReadLease(ctx)
	if err != nil {
		s.Close()
		return err
	}
	r, err := readRecord(l.Read, root, l.Identity())
	l.Release()
	if err != nil {
		s.Close()
		return err
	}
	f.job = job{true, os.Getpid(), filepath.Join(root.Path, config.ServiceFile()), r.args()}
	f.starts++
	if f.noReady {
		s.Close()
		return nil
	}
	runtime, err := openRuntime(root, r.Identity, false)
	if err != nil {
		s.Close()
		return err
	}
	runtime.name = "m"
	listener, err := net.ListenUnix("unix", &net.UnixAddr{Name: runtime.socket(), Net: "unix"})
	if err != nil {
		runtime.file.Close()
		s.Close()
		return err
	}
	listener.SetUnlinkOnClose(false)
	if err = runtime.protectSocket(); err != nil {
		return err
	}
	bg, cancel := context.WithCancel(context.Background())
	f.cancel = cancel
	f.done = make(chan error, 1)
	keys := f.keys
	if keys == nil {
		keys = noKeys{}
	}
	d := f.driver
	if d == nil {
		d = &observedDriver{}
	}
	m := newManager(bg, s, keys, d)
	go func() {
		var result error
		// Bootout must join all daemon cleanup before the controller removes
		// runtime state, just as waiting for a real service process would.
		defer func() { f.done <- result }()
		defer s.Close()
		defer runtime.file.Close()
		defer runtime.removeSocket()
		defer listener.Close()
		defer m.Close()
		if result = m.initialize(bg); result != nil {
			return
		}
		result = serveListener(bg, listener, r, m)
	}()
	return nil
}
func (f *fakeLaunch) Bootout(ctx context.Context, _ config.Root) error {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.stops++
	if f.cancel != nil {
		f.cancel()
		select {
		case <-f.done:
		case <-ctx.Done():
			return ctx.Err()
		}
		f.cancel = nil
	}
	f.job = job{}
	return nil
}
func controllerFixture(t *testing.T, environments ...config.Environment) (*Controller, *fakeLaunch, *config.Store) {
	t.Helper()
	s, root := serviceFixture(t, environments...)
	bin := filepath.Dir(config.ExecutablePath(root))
	if err := os.Mkdir(bin, 0700); err != nil {
		t.Fatal(err)
	}
	exe, _ := os.Executable()
	binary, err := os.ReadFile(exe)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(bin, ".data-mate.fixture"), binary, 0700); err != nil {
		t.Fatal(err)
	}
	l, e := s.Lifecycle(t.Context())
	if e != nil {
		t.Fatal(e)
	}
	e = l.InstallBinary(t.Context(), ".data-mate.fixture")
	l.Release()
	if e != nil {
		t.Fatal(e)
	}
	hash, err := binaryHash(filepath.Join(bin, "data-mate"))
	if err != nil {
		t.Fatal(err)
	}
	f := &fakeLaunch{}
	c := New(root, Build{"test", "fixture", hash})
	c.launcher = f
	c.readiness = 5 * time.Second
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer cancel()
		_, _ = c.Stop(ctx)
	})
	return c, f, s
}

// loginFixture models the native user manager while the lifecycle regression
// uses the real store, sockets, credential validation and management requests.
type loginFixture struct {
	session string
	id      string
}

func (*loginFixture) Directory(context.Context) (string, error) { return "/fixture/systemd/user", nil }
func (f *loginFixture) Enable(_ context.Context, id config.Identity, _ string) error {
	f.id = id.ID
	return nil
}
func (f *loginFixture) Disable(_ context.Context, id config.Identity, _ string) error {
	if f.id != "" && f.id != id.ID {
		return ErrConflict
	}
	f.id = ""
	return nil
}
func (f *loginFixture) Enabled(_ context.Context, id config.Identity, _ string) (bool, error) {
	return f.id == id.ID, nil
}
func (f *loginFixture) Session(context.Context) (string, error) { return f.session, nil }

type loginKeys struct {
	*managedKeys
	locked  bool
	entered chan struct{}
	release chan struct{}
}

func (k *loginKeys) Load(ctx context.Context, account string) ([]byte, error) {
	if k.locked {
		return nil, vault.ErrLocked
	}
	if k.entered != nil {
		close(k.entered)
		select {
		case <-k.release:
		case <-ctx.Done():
			return nil, ctx.Err()
		}
	}
	return k.managedKeys.Load(ctx, account)
}
