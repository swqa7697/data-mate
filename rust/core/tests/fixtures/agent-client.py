#!/usr/bin/python3
# Simulate only the agent registration commands in the isolated ownership test.
import json
import os
from pathlib import Path
import sys

name = Path(sys.argv[0]).name
home = Path(os.environ["HOME"])
if name == "opencode" and sys.argv[1:] == ["--version"]:
    print("2.5.0")
    sys.exit(0)
if name == "hermes":
    # JSON is a YAML subset. The fixture exercises the native command arguments.
    assert sys.argv[1:4] == ["-p", "default", "config"]
    action, key = sys.argv[4:6]
    assert key == "mcp_servers.data-mate"
    cfg = Path(os.environ["HERMES_HOME"]) / "config.yaml"
    obj = json.loads(cfg.read_text()) if cfg.exists() else {}
    entries = obj.setdefault("mcp_servers", {})
    if action == "set":
        assert "data-mate" not in entries
        entries["data-mate"] = json.loads(sys.argv[6])
    else:
        assert action == "unset"
        del entries["data-mate"]
    cfg.parent.mkdir(parents=True, exist_ok=True)
    cfg.write_text(json.dumps(obj))
    sys.exit(0)
assert name in ["codex", "claude"]
op = sys.argv[2]
with (home / "calls").open("a") as events:
    events.write(f"{name} {op}\n")
if name == "codex":
    path = Path(os.environ["CODEX_HOME"]) / "config.toml"
    raw = "[mcp_servers.user-server]\ncommand='/user/server'\n"
    if op == "add":
        entry, exe, *args = sys.argv[3], *sys.argv[5:]
        raw += f"[mcp_servers.{entry}]\ncommand={json.dumps(exe)}\nargs={json.dumps(args)}\n"
else:
    path = Path(os.environ["CLAUDE_CONFIG_DIR"]) / ".claude.json"
    obj = {"mcpServers": {"user-server": {"command": "/user/server"}}}
    if op == "add":
        split = sys.argv.index("--")
        obj["mcpServers"][sys.argv[split-1]] = {"command": sys.argv[split+1], "args": sys.argv[split+2:], "type":"stdio", "env":{}}
    raw = json.dumps(obj)
path.parent.mkdir(exist_ok=True)
path.write_text(raw)
if name == "codex" and op == "add":
    sys.exit(1)
