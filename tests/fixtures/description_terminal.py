"""Check pager exit, cancellation and terminal restoration on a private terminal."""
import fcntl
import os
import pty
import select
import signal
import struct
import subprocess
import sys
import termios
import time

for mode in ("short", "quit", "cancel", "no-pager", "json"):
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 10, 60, 0, 0))
    saved = termios.tcgetattr(slave)
    env = dict(os.environ, DATA_MATE_PAGER_TEST=mode, NO_COLOR="1", TERM="xterm",
               LESS="--invalid-fixture-option", LESSOPEN="|false %s")
    # Deliver the signal to the thread that runs the CLI scenario.
    # The Rust test harness waits on a separate main thread.
    def block_interrupt():
        signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGINT})

    child = subprocess.Popen([sys.argv[1], "--exact", "diagnostics::description::tests::terminal_pager",
                              "--nocapture"], stdin=slave, stdout=slave, stderr=slave,
                             env=env, start_new_session=True,
                             preexec_fn=block_interrupt if mode == "cancel" else None)
    data = bytearray()
    deadline = time.monotonic() + 30
    sent = False
    try:
        while child.poll() is None:
            assert time.monotonic() < deadline, (mode, "timed out", data[-128:])
            if select.select([master], [], [], 0.1)[0]:
                data.extend(os.read(master, 65536))
            if mode in ("quit", "cancel") and not sent and b"item_0000" in data:
                if mode == "cancel":
                    os.kill(child.pid, signal.SIGINT)
                else:
                    os.write(master, b"q")
                sent = True
        while select.select([master], [], [], 0)[0]:
            chunk = os.read(master, 65536)
            if not chunk:
                break
            data.extend(chunk)
        assert child.returncode == (130 if mode == "cancel" else 0), (mode, data[-160:])
        restored = termios.tcgetattr(slave)
        for settings in (saved, restored):
            settings[3] &= ~getattr(termios, "PENDIN", 0)
        assert restored == saved, mode
        assert b"item_0000" in data, mode
        if mode in ("no-pager", "json"):
            assert b"item_1499" in data, mode
        elif mode in ("quit", "cancel"):
            assert sent and b"item_1499" not in data, mode
    finally:
        if child.poll() is None:
            os.killpg(child.pid, signal.SIGKILL)
            child.wait()
        os.close(master)
        os.close(slave)
