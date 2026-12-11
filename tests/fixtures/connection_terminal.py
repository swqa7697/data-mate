"""Check hidden input and terminal restoration on native command cancellation."""
import os
import pty
import select
import signal
import subprocess
import sys
import termios
import time

binary, root = sys.argv[1:]
secret = b"synthetic-hidden-password"


def drive(args, steps):
    master, slave = pty.openpty()
    original = termios.tcgetattr(slave)
    proc = subprocess.Popen(
        [binary, "--root", root, "db", *args], stdin=slave, stdout=subprocess.PIPE,
        stderr=slave, env={**os.environ, "NO_COLOR": "1"},
    )
    pending = bytearray()
    transcript = bytearray()
    try:
        for prompt, answer in steps:
            deadline = time.monotonic() + 6
            while prompt not in pending:
                left = deadline - time.monotonic()
                assert left > 0, (args, prompt, pending)
                if select.select([master], [], [], left)[0]:
                    block = os.read(master, 8192)
                    assert block, (args, prompt)
                    pending.extend(block)
                    transcript.extend(block)
            pending.clear()
            assert secret not in transcript
            if answer is None:
                proc.send_signal(signal.SIGINT)
            else:
                os.write(master, answer)
        out, _ = proc.communicate(timeout=6)
        assert proc.returncode == 130 and not out, (args, proc.returncode, out)
        assert secret not in transcript
        restored = termios.tcgetattr(slave)
        for state in (original, restored):
            state[3] &= ~getattr(termios, "PENDIN", 0)
        assert restored == original, "terminal settings changed"
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()
        os.close(master)
        os.close(slave)


args = ["add", "--alias", "new", "--driver", "postgres", "--host", "localhost", "--database", "app", "--username", "reader"]
drive(args, [(b"Password:", secret+b"\r"), (b"Save changes? [y/N]:", b"n\r")])
for cancel in (b"\x03", None):
    drive(args, [(b"Password:", cancel)])
drive(["edit", "--alias", "updated"], [(b"Connection number or alias:", b"1\r"), (b"Save changes? [y/N]:", b"n\r")])
drive(["rm"], [(b"Connection number or alias:", b"existing\r"), (b"Save changes? [y/N]:", b"n\r")])
csv = os.path.join(root, "import.csv")
with open(csv, "w", encoding="utf-8") as output:
    output.write("alias,host,database,username,password\nexisting,localhost,app,reader,\nnew,localhost,app,reader,\n")
drive(["import", csv], [(b"[stop/skip/update]:", b"skip\r"), (b"Password for new:", secret+b"\r"), (b"Save changes? [y/N]:", b"n\r")])
