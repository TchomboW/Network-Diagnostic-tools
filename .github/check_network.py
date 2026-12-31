"""Runs network_tool once and checks that it names the connection in use.

CI machines may block ping, so exit code 2 (issues found) is fine.
"""
import json
import subprocess
import sys

args = [sys.argv[1], "-t", "https://github.com", "--no-speed", "--json"]
run = subprocess.run(args, capture_output=True, timeout=120)
if run.returncode not in (0, 2):
    sys.exit(f"::error::exit code {run.returncode}: {run.stderr.decode(errors='replace')}")
report = json.loads(run.stdout.decode("utf-8"))
network = report["network"]
summary = f"network: {network}, http ok: {report['http']['ok']}, ping: {report['ping']['method']}"
if not network or not network["name"] or network["kind"] not in ("wifi", "ethernet", "mobile", "vpn", "other"):
    sys.exit(f"::error::no connection found. {summary}")
print(f"::notice::{summary}")
