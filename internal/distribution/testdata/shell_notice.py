"""Run the installed shell loader at real interactive prompts on a private PTY."""
import errno
import os
import pathlib
import pty
import shlex
import subprocess
import sys
import termios

shell, root = sys.argv[1:]
home = pathlib.Path(os.environ["HOME"])
loader = shlex.quote(str(pathlib.Path(root, "shell", "loader." + shell)))
marker = shlex.quote(str(pathlib.Path(root, "autostart.notice")))
shell_args = ["--noprofile", "--norc", "-i"] if shell == "bash" else ["-f", "-i"]
commands = [
    "PS1=''",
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
    "exit 0",
]
master, slave = pty.openpty()
try:
    settings = termios.tcgetattr(slave)
    settings[3] &= ~termios.ECHO
    termios.tcsetattr(slave, termios.TCSANOW, settings)
    with subprocess.Popen(
        ["/bin/" + shell, *shell_args], stdin=slave, stdout=subprocess.PIPE,
        stderr=slave, start_new_session=True,
    ) as proc:
        os.close(slave)
        os.write(master, ("\n".join(commands) + "\n").encode())
        try:
            stdout, _ = proc.communicate(timeout=12)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
            raise
        stderr = bytearray()
        while True:
            try:
                chunk = os.read(master, 8192)
            except OSError as err:
                if err.errno == errno.EIO:
                    break
                raise
            if not chunk:
                break
            stderr.extend(chunk)
finally:
    os.close(master)

assert proc.returncode == 0, (proc.returncode, stdout, stderr)
assert b"previous=1\n" in stdout, (stdout, stderr)
assert "1" in (home / "existing-hook").read_text().splitlines(), (stdout, stderr)
assert b"synthetic login failure" not in stdout, stdout
assert stderr.count(b"synthetic login failure") == 2, stderr
assert (home / "notice-calls").read_text().splitlines() == ["__autostart-notice"] * 2
