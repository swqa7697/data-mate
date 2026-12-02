package cli

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"time"

	"github.com/spf13/cobra"
	"github.com/swqa7697/data-mate/internal/agent"
	"github.com/swqa7697/data-mate/internal/config"
	"github.com/swqa7697/data-mate/internal/distribution"
	"github.com/swqa7697/data-mate/internal/service"
	"github.com/swqa7697/data-mate/internal/vault"
)

func newAutostart(build Build) *cobra.Command {
	group := &cobra.Command{Use: "autostart", Short: "Manage automatic MCP startup for future user sessions", Args: cobra.NoArgs, RunE: func(cmd *cobra.Command, _ []string) error { return cmd.Help() }}
	for _, action := range []struct {
		name, description string
		enabled           bool
	}{
		{"enable", "Register installed agents and enable MCP startup in future user sessions", true},
		{"disable", "Cancel automatic MCP startup for future user sessions", false},
	} {
		cmd := &cobra.Command{Use: action.name, Short: action.description, Args: cobra.NoArgs}
		cmd.Flags().Bool("json", false, "Show the versioned autostart report")
		cmd.RunE = func(cmd *cobra.Command, _ []string) error {
			ctx, cancel := context.WithTimeout(cmd.Context(), 45*time.Second)
			defer cancel()
			c, err := serviceController("", build)
			if err != nil {
				return err
			}
			if action.enabled {
				c.Agents = agent.New(c.Root)
			}
			state, err := c.ConfigureAutostart(ctx, action.enabled)
			if errors.Is(err, agent.ErrPartial) {
				return failure("agent registration needs attention. Inspect data-mate mcp status and retry data-mate mcp autostart enable after resolving the registration.")
			}
			if errors.Is(err, service.ErrConflict) {
				return failure("login task conflicts with the user service configuration. Check for a modified or disabled Data Mate task. If the user unit directory changed, run data-mate mcp autostart disable and then data-mate mcp autostart enable.")
			}
			if errors.Is(err, service.ErrUnavailable) {
				return failure("cannot access the user service manager for login autostart. Retry in a user session with an available service manager.")
			}
			if err != nil {
				return serviceError(err)
			}
			if flag(cmd, "json") {
				err = json.NewEncoder(cmd.OutOrStdout()).Encode(struct {
					Version   int                     `json:"version"`
					Autostart service.AutostartStatus `json:"autostart"`
				}{1, state})
			} else {
				err = writeAutostartStatus(cmd.OutOrStdout(), state)
			}
			if err != nil {
				return failure("cannot write autostart report")
			}
			if action.enabled && !shellRemindersActive(c.Root.Path) {
				_, err = fmt.Fprintf(cmd.ErrOrStderr(), "Terminal reminders are inactive in this shell. Load the matching script in your interactive shell startup file:\n  Bash: source %s\n  zsh:  source %s\n",
					distribution.Quote(filepath.Join(c.Root.Path, "shell", "loader.bash")),
					distribution.Quote(filepath.Join(c.Root.Path, "shell", "loader.zsh")))
				if err != nil {
					return failure("cannot write shell reminder instructions")
				}
			}
			return nil
		}
		group.AddCommand(cmd)
	}
	return group
}

// A child shell may inherit the loader's exported marker without loading a
// prompt hook of its own. Also allow a shell that exec'd the CLI directly.
func shellRemindersActive(root string) bool {
	marker := os.Getenv("DATA_MATE_REMINDER_SHELL")
	return marker == strconv.Itoa(os.Getppid())+":"+root || marker == strconv.Itoa(os.Getpid())+":"+root
}

func writeAutostartStatus(out io.Writer, s service.AutostartStatus) error {
	setting := "disabled"
	if s.Enabled {
		setting = "enabled"
	}
	if s.Result == "unknown" && !s.Enabled {
		setting = "unknown"
	}
	if _, err := fmt.Fprintf(out, "Login autostart: %s\n", setting); err != nil {
		return err
	}
	if s.Result != setting {
		result := s.Result
		switch result {
		case "waiting":
			result = "waiting for the next user session"
		case "stopped":
			result = "stopped for this session"
		case "recovered":
			result = "recovered by manual start"
		}
		if _, err := fmt.Fprintf(out, "Autostart result: %s\n", result); err != nil {
			return err
		}
	}
	if s.Reason != "" {
		_, err := fmt.Fprintln(out, s.Reason)
		return err
	}
	return nil
}

func internalAutostartCommands(build Build) []*cobra.Command {
	var installation string
	run := &cobra.Command{Use: "__autostart", Hidden: true, Args: cobra.NoArgs, RunE: func(cmd *cobra.Command, _ []string) error {
		if !config.ValidUUID(installation) {
			return invalid("invalid autostart installation identity")
		}
		c, err := serviceController("", build)
		if err != nil {
			return err
		}
		ctx, cancel := context.WithTimeout(cmd.Context(), vault.PreparationTimeout+45*time.Second)
		defer cancel()
		err = c.RunAutostart(ctx, installation)
		if errors.Is(err, vault.ErrLocked) {
			return failure("MCP autostart requires an unlocked credential store. Run data-mate mcp start in a terminal.")
		}
		return serviceError(err)
	}}
	run.Flags().StringVar(&installation, "installation", "", "Registered installation identity")

	// The exit status lets the loader retry at a later prompt without emitting
	// an unrelated diagnostic into an interactive terminal.
	// Reading the notice requires neither the executable fingerprint nor a probe.
	notice := &cobra.Command{Use: "__autostart-notice", Hidden: true, Args: cobra.NoArgs, RunE: func(cmd *cobra.Command, _ []string) error {
		root, err := build.resolveRoot("", "")
		if err != nil {
			return &Error{Code: ExitFailure}
		}
		ctx, cancel := context.WithTimeout(cmd.Context(), 250*time.Millisecond)
		defer cancel()
		line, err := service.New(root, service.Build{}).AutostartNotice(ctx)
		if err != nil {
			return &Error{Code: ExitFailure}
		}
		if line != "" {
			if _, err := fmt.Fprintln(cmd.OutOrStdout(), line); err != nil {
				return &Error{Code: ExitFailure}
			}
		}
		return nil
	}}
	return []*cobra.Command{run, notice}
}
