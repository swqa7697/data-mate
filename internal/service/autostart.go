// Optional login registration is independent of the short-lived service record.
package service

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"time"

	"github.com/swqa7697/data-mate/internal/autostart"
	"github.com/swqa7697/data-mate/internal/config"
	"github.com/swqa7697/data-mate/internal/vault"
)

type loginRegistration interface {
	Directory(context.Context) (string, error)
	Enable(context.Context, config.Identity, string) error
	Disable(context.Context, config.Identity, string) error
	Enabled(context.Context, config.Identity, string) (bool, error)
	Session(context.Context) (string, error)
}

// AutostartStatus describes registration and its latest outcome independently of MCP readiness.
type AutostartStatus struct {
	Enabled bool   `json:"enabled"`
	Result  string `json:"result"`
	Reason  string `json:"reason,omitempty"`
}

func disabledAutostart() AutostartStatus { return AutostartStatus{Result: "disabled"} }

type loginRecord struct {
	Version      int    `json:"version"`
	Installation string `json:"installation"`
	Directory    string `json:"directory"`
	Session      string `json:"session"`
	Result       string `json:"result"`
	Attempt      string `json:"attempt,omitempty"`
	Deadline     int64  `json:"deadline,omitempty"`
	Failure      string `json:"failure,omitempty"`
}

type loginReader interface {
	Read(string, int) ([]byte, error)
	Identity() config.Identity
}

func readLogin(l loginReader) (*loginRecord, error) {
	raw, err := l.Read("autostart.json", 16384)
	if errors.Is(err, os.ErrNotExist) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	var r loginRecord
	if config.DecodeStrict(raw, 16384, &r) != nil || r.Version != 1 || r.Installation != l.Identity().ID || !filepath.IsAbs(r.Directory) || filepath.Clean(r.Directory) != r.Directory || len(r.Session) > 256 || strings.ContainsAny(r.Session, "\x00\r\n") {
		return nil, ErrState
	}
	switch r.Result {
	case "starting", "succeeded", "failed":
		if !config.ValidUUID(r.Attempt) {
			return nil, ErrState
		}
	case "waiting", "stopped", "recovered":
		if r.Attempt != "" {
			return nil, ErrState
		}
	default:
		return nil, ErrState
	}
	if (r.Result == "starting") != (r.Deadline > 0) {
		return nil, ErrState
	}
	if r.Result == "failed" {
		if failureMessages[r.Failure] == "" {
			return nil, ErrState
		}
	} else if r.Failure != "" {
		return nil, ErrState
	}
	return &r, nil
}

func (r *loginRecord) save(l *config.LifecycleLease) error {
	if r.Result != "starting" {
		r.Deadline = 0
	}
	raw, err := json.Marshal(r)
	if err != nil {
		return err
	}
	// The shell uses this file only as a cheap hint. The helper checks the
	// authoritative record and session before emitting any diagnostic.
	if err = l.Replace("autostart.json", raw); err != nil {
		return err
	}
	if r.Result == "failed" || r.Result == "starting" {
		return l.Replace("autostart.notice", []byte(r.Attempt+"\n"))
	}
	return l.Remove("autostart.notice")
}

var failureMessages = map[string]string{
	"locked":      "The credential store is locked. Run data-mate mcp start in a terminal to unlock it.",
	"denied":      "Credential access requires authorization. Run data-mate mcp start in a terminal.",
	"credentials": "The saved credentials could not be loaded. Run data-mate mcp start for the recovery instructions.",
	"owner":       "Another Data Mate installation owns the service. Run data-mate mcp status to see its location and stop command.",
	"session":     "The user service manager is unavailable. Check your login session and run data-mate mcp start.",
	"startup":     "The service could not enable MCP. Run data-mate mcp status and then data-mate mcp start.",
}

func loginFailure(err error) string {
	var owner *OwnerConflict
	switch {
	case errors.As(err, &owner):
		return "owner"
	case errors.Is(err, vault.ErrLocked), errors.Is(err, vault.ErrTerminal):
		return "locked"
	case errors.Is(err, vault.ErrDenied):
		return "denied"
	case errors.Is(err, vault.ErrMissing), errors.Is(err, vault.ErrRepair), errors.Is(err, vault.ErrUnavailable), errors.Is(err, vault.ErrProviderUnavailable), errors.Is(err, vault.ErrCredentialMissing):
		return "credentials"
	case errors.Is(err, ErrUnavailable), errors.Is(err, autostart.ErrUnavailable):
		return "session"
	default:
		return "startup"
	}
}

func (r *loginRecord) status() AutostartStatus {
	if r.Result == "starting" && time.Now().Unix() >= r.Deadline {
		return AutostartStatus{Enabled: true, Result: "failed", Reason: "The login task did not finish. Run data-mate mcp start in a terminal."}
	}
	return AutostartStatus{Enabled: true, Result: r.Result, Reason: failureMessages[r.Failure]}
}

func registrationError(err error) error {
	if errors.Is(err, autostart.ErrConflict) {
		return ErrConflict
	}
	if errors.Is(err, autostart.ErrUnavailable) {
		return ErrUnavailable
	}
	return err
}

func (c *Controller) loginSnapshot(ctx context.Context) (*loginRecord, config.Identity, error) {
	if c.Root.Environment.Kind() != config.Production {
		return nil, config.Identity{}, nil
	}
	s, err := config.OpenExisting(ctx, c.Root)
	if errors.Is(err, os.ErrNotExist) {
		return nil, config.Identity{}, nil
	}
	if err != nil {
		return nil, config.Identity{}, err
	}
	defer s.Close()
	l, err := s.ReadLease(ctx)
	if err != nil {
		return nil, config.Identity{}, err
	}
	defer l.Release()
	r, err := readLogin(l)
	return r, l.Identity(), err
}

// AutostartStatus inspects the registration without starting or repairing it.
func (c *Controller) AutostartStatus(ctx context.Context) (AutostartStatus, error) {
	r, id, err := c.loginSnapshot(ctx)
	if err != nil {
		return AutostartStatus{Result: "unknown"}, err
	}
	if r == nil {
		return disabledAutostart(), nil
	}
	enabled, err := c.login.Enabled(ctx, id, r.Directory)
	if err != nil {
		reason := failureMessages[r.Failure]
		if reason == "" {
			reason = "Cannot verify the login task. Check its registration with data-mate mcp status."
		}
		return AutostartStatus{Result: "unknown", Reason: reason}, registrationError(err)
	}
	if !enabled {
		return AutostartStatus{Result: "disabled", Reason: "Login registration is inactive. Run data-mate mcp autostart enable to restore it."}, nil
	}
	return r.status(), nil
}

func (c *Controller) attachAutostart(ctx context.Context, status *Status, operationErr *error) {
	s, err := c.AutostartStatus(ctx)
	status.Autostart = s
	if operationErr != nil && *operationErr == nil {
		*operationErr = err
	}
}

// ConfigureAutostart prepares client registrations in the invoking shell.
// The login task itself touches neither client configuration nor the current MCP state.
func (c *Controller) ConfigureAutostart(ctx context.Context, enable bool) (AutostartStatus, error) {
	off := disabledAutostart()
	if c.Root.Environment.Kind() != config.Production {
		return off, ErrState
	}
	s, err := config.OpenExisting(ctx, c.Root)
	if !enable && errors.Is(err, os.ErrNotExist) {
		return off, nil
	}
	if err != nil {
		return off, err
	}
	defer s.Close()
	l, err := s.Lifecycle(ctx)
	if err != nil {
		return off, err
	}
	defer l.Release()
	id := l.Identity()
	if id.Purging || id.Pending || (enable && id.Executable == "") {
		return off, ErrState
	}
	r, err := readLogin(l)
	if err != nil {
		return off, err
	}
	if !enable {
		return off, c.disableLogin(ctx, l, r)
	}
	if r == nil {
		dir, err := c.login.Directory(ctx)
		if err != nil {
			return off, registrationError(err)
		}
		r = &loginRecord{Version: 1, Installation: id.ID, Directory: dir}
	}
	// Detect foreign artifacts before taking cleanup ownership or editing clients.
	enabled, err := c.login.Enabled(ctx, id, r.Directory)
	if err != nil {
		return off, registrationError(err)
	}
	if c.Agents != nil {
		if _, err := c.Agents.Ensure(ctx, l); err != nil {
			return off, err
		}
	}
	if !enabled || r.Result == "" {
		session, err := c.login.Session(ctx)
		if err != nil {
			return off, registrationError(err)
		}
		r.Session, r.Result, r.Attempt, r.Failure = session, "waiting", "", ""
		// Record cleanup authority before publishing anything outside the root.
		if err = r.save(l); err != nil {
			return off, err
		}
	}
	if err = c.login.Enable(ctx, id, r.Directory); err != nil {
		return off, registrationError(err)
	}
	return r.status(), nil
}

func (c *Controller) disableLogin(ctx context.Context, l *config.LifecycleLease, r *loginRecord) error {
	if r != nil {
		if err := c.login.Disable(ctx, l.Identity(), r.Directory); err != nil {
			return registrationError(err)
		}
	}
	for _, name := range []string{"autostart.notice.tmp", "autostart.notice", "autostart.json.tmp", "autostart.json"} {
		if err := l.Remove(name); err != nil {
			return err
		}
	}
	return nil
}

func (c *Controller) suppressAutostart(ctx context.Context, l *config.LifecycleLease) error {
	if c.Root.Environment.Kind() != config.Production {
		return nil
	}
	r, err := readLogin(l)
	if errors.Is(err, ErrState) {
		// An invalid receipt already prevents a queued task from starting.
		return nil
	}
	if err != nil || r == nil {
		return err
	}
	session, sessionErr := c.login.Session(ctx)
	if sessionErr == nil {
		r.Session = session
	}
	r.Result, r.Attempt, r.Failure = "stopped", "", ""
	return errors.Join(r.save(l), registrationError(sessionErr))
}

// RunAutostart runs once per user-manager session and never prompts. The
// verified installation must already exist: a queued task cannot reinstall it.
func (c *Controller) RunAutostart(ctx context.Context, installation string) error {
	if c.Root.Environment.Kind() != config.Production || !config.ValidUUID(installation) {
		return ErrState
	}
	s, err := config.OpenExisting(ctx, c.Root)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	defer s.Close()
	l, err := s.Lifecycle(ctx)
	if err != nil {
		return err
	}
	defer l.Release()
	r, err := readLogin(l)
	if err != nil || r == nil || r.Installation != installation {
		return err
	}
	if l.Identity().Purging || l.Identity().Pending {
		return ErrState
	}
	session, sessionErr := c.login.Session(ctx)
	if sessionErr == nil && session != "" && r.Session == session {
		return nil
	}
	enabled, checkErr := c.login.Enabled(ctx, l.Identity(), r.Directory)
	if checkErr == nil && !enabled {
		return nil
	}
	r.Session = session
	r.Attempt, err = config.NewID()
	if err != nil {
		return err
	}
	r.Result, r.Failure = "starting", ""
	deadline, ok := ctx.Deadline()
	if !ok {
		deadline = time.Now().Add(vault.PreparationTimeout + 45*time.Second)
	}
	r.Deadline = deadline.Unix() + 1
	if err = r.save(l); err != nil {
		return err
	}
	if sessionErr != nil || session == "" {
		err = ErrUnavailable
	} else if checkErr != nil {
		err = registrationError(checkErr)
	} else if err = c.checkStart(ctx); err == nil {
		_, err = c.ensureManagementLocked(ctx, l)
	}
	if err == nil {
		// Keyring preparation runs outside lifecycle. The service checks the
		// attempt again under lifecycle just before publishing the MCP listener.
		l.Release()
		_, err = c.Request(ctx, ManagementRequest{Operation: "enable", LoginAttempt: r.Attempt})
		if err == nil {
			return nil
		}
		// Record even a timed-out attempt, but never revive one superseded by
		// stop, disable, manual recovery, upgrade or uninstall.
		finish, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		defer cancel()
		l, lockErr := s.Lifecycle(finish)
		if lockErr != nil {
			return errors.Join(err, lockErr)
		}
		defer l.Release()
		current, readErr := readLogin(l)
		if readErr != nil || current == nil || current.Attempt != r.Attempt || current.Result != "starting" {
			return readErr
		}
		return current.fail(l, err)
	}
	return r.fail(l, err)
}

func (r *loginRecord) fail(l *config.LifecycleLease, cause error) error {
	r.Result, r.Failure = "failed", loginFailure(cause)
	return errors.Join(cause, r.save(l))
}

// AutostartNotice returns only fixed diagnostic text for the current login.
func (c *Controller) AutostartNotice(ctx context.Context) (string, error) {
	r, id, err := c.loginSnapshot(ctx)
	if err != nil || r == nil || (r.Result != "failed" && r.Result != "starting") {
		return "", err
	}
	if enabled, err := c.login.Enabled(ctx, id, r.Directory); err == nil && !enabled {
		return "", nil
	}
	// If the manager itself failed inspection, there was no session ID to
	// capture. Keep that diagnostic visible until the next attempt or recovery.
	if r.Session != "" {
		session, err := c.login.Session(ctx)
		if err != nil || session != r.Session {
			return "", err
		}
	}
	state := r.status()
	if state.Result == "starting" {
		// Ask the loader to check the same attempt again at a later prompt.
		return "", ErrStartup
	}
	return r.Attempt + " [Data Mate] MCP autostart failed. " + state.Reason, nil
}

// publishMCP runs after keyring preparation, with no keyring or state lock held.
func (m *Manager) publishMCP(ctx context.Context, attempt string) error {
	if m.enable == nil {
		return ErrUnavailable
	}
	l, err := m.store.Lifecycle(ctx)
	if err != nil {
		return err
	}
	defer l.Release()
	if l.Identity().Purging || l.Identity().Pending {
		return ErrState
	}
	if l.Identity().Environment.Kind() != config.Production {
		if attempt != "" {
			return ErrState
		}
		return m.enable(ctx)
	}
	r, err := readLogin(l)
	if err != nil {
		if attempt == "" {
			// An invalid login receipt removes automatic authority. An explicit
			// manual request has independently completed credential validation.
			return m.enable(ctx)
		}
		return err
	}
	if attempt != "" && (r == nil || r.Attempt != attempt || r.status().Result != "starting") {
		return config.ErrStale
	}
	if err = m.enable(ctx); err != nil || r == nil {
		return err
	}
	if attempt != "" {
		r.Result = "succeeded"
	} else {
		if r.Result == "waiting" || r.Result == "succeeded" || r.Result == "recovered" {
			return nil
		}
		r.Result, r.Attempt, r.Failure = "recovered", "", ""
	}
	return r.save(l)
}
