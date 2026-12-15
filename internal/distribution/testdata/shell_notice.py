"""Run the installed shell loader at real interactive prompts on a private PTY."""
import errno
import faulthandler
import fcntl
import os
import pathlib
import pty
import select
import shlex
import signal
import subprocess
import sys
import termios
import time

# The test runner requests a Python traceback before terminating this process.
faulthandler.register(signal.SIGUSR1)
shell, root, fixture_home = sys.argv[1:]
home = pathlib.Path(fixture_home)
loader = shlex.quote(str(pathlib.Path(root, "shell", "loader." + shell)))
marker = shlex.quote(str(pathlib.Path(root, "autostart.notice")))
shell_args = ["--noprofile", "--norc", "-i"] if shell == "bash" else ["-f", "-i"]
commands = [
    "PS1=$DATA_MATE_TEST_PROMPT",
    """existing_hook() { printf '%s\\n' "$?" >> "$HOME/existing-hook"; }""",
]
if shell == "bash":
    commands += ["""if (( BASH_VERSINFO[0] > 5 || (BASH_VERSINFO[0] == 5 && BASH_VERSINFO[1] >= 1) )); then PROMPT_COMMAND=(existing_hook); else PROMPT_COMMAND=existing_hook; fi"""]
else:
    commands += ["precmd_functions=(existing_hook)"]
commands += [
    f"source {loader}",
    f"source {loader}",
    f"""test "$DATA_MATE_REMINDER_SHELL" = "$$:"{shlex.quote(root)} || exit 80""",
    # The first terminal can open before the automatic task finishes.
    f"echo 478ab562-adc0-4c01-ab9b-a57efec9f5d9 > {marker}",
    "false",
    """printf 'previous=%s\\n' "$?" """,
    f"source {loader}",
    f"rm {marker}",
    f"echo 9502bc00-4c25-40bf-b73e-31807c52a5eb > {marker}",
    ":",
]
prompt = b"data-mate-test> "
master, slave = pty.openpty()
proc = None
stderr = bytearray()
deadline = time.monotonic() + 12


def read_terminal(command, timeout):
    remaining = deadline - time.monotonic()
    if remaining <= 0:
        raise TimeoutError(f"shell did not finish {command!r}: {stderr!r}")
    ready, _, _ = select.select([master], [], [], min(timeout, remaining))
    if ready:
        try:
            chunk = os.read(master, 8192)
        except OSError as err:
            if err.errno == errno.EIO:
                return False
            raise
        if not chunk:
            return False
        stderr.extend(chunk)
        if len(stderr) > 65536:
            raise RuntimeError(f"excess shell output after {command!r}")
    return True


try:
    settings = termios.tcgetattr(slave)
    settings[3] &= ~termios.ECHO
    termios.tcsetattr(slave, termios.TCSANOW, settings)
    proc = subprocess.Popen(
        ["/bin/" + shell, *shell_args], stdin=slave, stdout=subprocess.PIPE,
        stderr=slave, start_new_session=True,
        preexec_fn=lambda: fcntl.ioctl(0, termios.TIOCSCTTY, 0),
        env={
            "HOME": fixture_home, "ZDOTDIR": fixture_home, "PATH": "/usr/bin:/bin",
            "TERM": "dumb", "SSH_TTY": "/dev/pts/fixture", "DATA_MATE_TEST_PROMPT": prompt.decode(),
        },
    )
    # Wait for each real prompt before sending another command.
    for command in commands:
        start = len(stderr)
        line = (command + "\n").encode()
        if os.write(master, line) != len(line):
            raise RuntimeError(f"incomplete PTY write for {command!r}")
        while stderr.find(prompt, start) < 0:
            if not read_terminal(command, 12):
                raise RuntimeError(f"terminal closed before prompt after {command!r}: {stderr!r}")
    os.write(master, b"exit 0\n")
    # Drain until the shell exits or its controlling terminal hangs up.
    # Darwin can report EOF just before the exit status becomes available.
    while proc.poll() is None:
        if not read_terminal("exit 0", 0.05):
            break
    stdout, _ = proc.communicate(timeout=max(0, deadline - time.monotonic()))
finally:
    os.close(master)
    os.close(slave)
    if proc is not None and proc.poll() is None:
        proc.kill()
        proc.wait(timeout=2)

assert proc.returncode == 0, (proc.returncode, stdout, stderr)
assert b"previous=1\n" in stdout, (stdout, stderr)
assert "1" in (home / "existing-hook").read_text().splitlines(), (stdout, stderr)
assert b"synthetic login failure" not in stdout, stdout
assert stderr.count(b"synthetic login failure") == 2, stderr
assert (home / "notice-calls").read_text().splitlines() == ["__autostart-notice"] * 2
