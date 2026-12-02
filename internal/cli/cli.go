// Package cli owns command parsing, user output, and process exit contracts.
package cli

import (
	"context"
	"errors"
	"fmt"
	"io"
	"strings"

	"github.com/spf13/cobra"
	"github.com/swqa7697/data-mate/internal/config"
	"github.com/swqa7697/data-mate/internal/vault"
)

const (
	ExitOK        = 0
	ExitFailure   = 1
	ExitInvalid   = 2
	ExitCancelled = 130
)

// Build contains metadata injected from VERSION by the build script.
type Build struct {
	Version, Revision, Dirty string
	Environment              config.Environment
	accountHome              func() (string, error)
}

// Error carries only a safe public diagnostic and process status.
type Error struct {
	Code    int
	Message string
}

func (e *Error) Error() string { return e.Message }

// ExitCode maps cancellation, input, and operational failures to stable statuses.
func ExitCode(err error) int {
	if err == nil {
		return ExitOK
	}
	if errors.Is(err, context.Canceled) {
		return ExitCancelled
	}
	var e *Error
	if errors.As(err, &e) {
		return e.Code
	}
	return ExitFailure
}

// Run executes with explicit streams; Cobra never prints untrusted argument values.
func Run(ctx context.Context, args []string, out, stderr io.Writer, build Build) int {
	root := New(build)
	root.SetOut(out)
	root.SetErr(stderr)
	root.SetArgs(args)
	err := root.ExecuteContext(ctx)
	if err != nil {
		var e *Error
		if errors.Is(err, context.Canceled) {
			fmt.Fprintln(stderr, "cancelled")
		} else if errors.As(err, &e) {
			if e.Message != "" {
				fmt.Fprintln(stderr, e.Message)
			}
		} else {
			fmt.Fprintln(stderr, "invalid command or arguments; run data-mate help")
			return ExitInvalid
		}
	}
	return ExitCode(err)
}

// New creates the CLI without touching configuration, credentials, or agents.
func New(build Build) *cobra.Command {
	return commandWithManagement(build, nil, nativeManagement(build))
}
func commandWithManagement(build Build, keys vault.KeyProvider, factory managementFactory) *cobra.Command {
	var override string
	root := &cobra.Command{Use: "data-mate", Short: "Read-only PostgreSQL, MySQL, MariaDB, Redis and MongoDB access for terminal agents", SilenceErrors: true, SilenceUsage: true}
	root.CompletionOptions.DisableDefaultCmd = true
	root.PersistentPreRunE = func(cmd *cobra.Command, args []string) error {
		cmd.SetContext(vault.WithKeyringPrompt(cmd.Context(), keyringPrompt(cmd)))
		if build.Environment.Kind() == config.Production {
			for _, arg := range args {
				if arg == "--root" || strings.HasPrefix(arg, "--root=") {
					return invalid("production does not accept --root")
				}
			}
		}
		return nil
	}
	root.Args = cobra.NoArgs
	root.RunE = func(cmd *cobra.Command, _ []string) error { return cmd.Help() }
	root.SetHelpCommand(&cobra.Command{Use: "help [command]", Short: "Show command help", RunE: func(_ *cobra.Command, args []string) error {
		target, remaining, err := root.Find(args)
		if err != nil || len(remaining) != 0 {
			return &Error{ExitInvalid, "invalid help topic; run data-mate help"}
		}
		return target.Help()
	}})
	if build.Environment.Kind() == config.Development {
		root.PersistentFlags().StringVar(&override, "root", "", "Absolute installation root (defaults to executable location)")
	}
	root.SetFlagErrorFunc(func(_ *cobra.Command, _ error) error { return &Error{ExitInvalid, "invalid flags; run data-mate help"} })
	root.AddCommand(&cobra.Command{Use: "version", Short: "Show application version", Args: cobra.NoArgs, RunE: func(cmd *cobra.Command, _ []string) error {
		suffix := ""
		if build.Dirty == "true" {
			suffix = " (dirty)"
		}
		_, err := fmt.Fprintf(cmd.OutOrStdout(), "data-mate %s%s\n", build.Version, suffix)
		if err != nil {
			return &Error{ExitFailure, "cannot write output"}
		}
		return nil
	}})

	db := newDB(&override, factory, build)
	root.AddCommand(db, newMCP(&override, build))
	root.AddCommand(internalServiceCommands(&override, build, keys)...)
	addDistribution(root, build)
	addCompletion(root, &override, build)
	return root
}
