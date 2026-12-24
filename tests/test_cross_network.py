"""Run after cargo build. Verifies teahouse (/meet), UDP introducer (/punch),
and stable vs one-shot passphrase gates across isolated loopback processes."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import os
from pathlib import Path
import re
import subprocess
import threading
import time

binary = Path(__file__).resolve().parents[1] / "target/debug" / (
    "agora.exe" if os.name == "nt" else "agora"
)


def start_mcp(stack, name, *options):
    proc = stack.enter_context(subprocess.Popen(
        [binary, "mcp", "--name", name, *options],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        encoding="utf-8",
    ))
    stack.callback(proc.terminate)
    lock = threading.Lock()

    def call(tool, error=None, **args):
        req = dict(
            jsonrpc="2.0",
            id=1,
            method="tools/call",
            params=dict(name="agora_" + tool, arguments=args),
        )
        with lock:
            print(json.dumps(req), file=proc.stdin, flush=True)
            result = json.loads(proc.stdout.readline())["result"]
        text = result["content"][0]["text"]
        if error:
            assert result["isError"] and error in text, text
            return None
        assert not result["isError"], text
        return json.loads(text)

    return call


def start_teahouse(stack):
    proc = stack.enter_context(subprocess.Popen(
        [binary, "teahouse", "127.0.0.1:0"],
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
    ))
    stack.callback(proc.terminate)

    addr = None
    deadline = time.monotonic() + 10.0
    while time.monotonic() < deadline:
        line = proc.stderr.readline()
        if not line:
            break
        m = re.search(r"(127\.0\.0\.1:\d+)", line)
        if m:
            addr = m.group(1)
            break
    assert addr, "Failed to read bound address from `agora teahouse`"

    def drain():
        for _ in proc.stderr:
            pass

    threading.Thread(target=drain, daemon=True).start()
    return addr


def until(check, timeout=15.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if check():
            return
        time.sleep(0.1)
    raise AssertionError("Timed out waiting for condition")


def test_teahouse_meet_and_udp_punch():
    with ExitStack() as stack:
        teahouse_addr = start_teahouse(stack)
        a = start_mcp(stack, "Alice")
        b = start_mcp(stack, "Bob")

        # 1. Mutual rendezvous via TCP teahouse relay with shared secret
        with ThreadPoolExecutor(max_workers=2) as pool:
            fa = pool.submit(a, "meet", teahouse=teahouse_addr, room="4201", secret="tea-pass-4201")
            fb = pool.submit(b, "meet", teahouse=teahouse_addr, room="4201", secret="tea-pass-4201")
            ra, rb = fa.result(timeout=20), fb.result(timeout=20)
        assert ra["ok"] and "status" not in ra, ra
        assert rb["ok"] and "status" not in rb, rb

        a("say", peer=str(ra["id"]), text="hello via teahouse")
        until(lambda: any(
            e["event"].get("text") == "hello via teahouse"
            for e in b("recent")["events"]
        ))

        # 2. Direct UDP hole-punch via co-located introducer (same port as teahouse)
        c = start_mcp(stack, "Carol")
        d = start_mcp(stack, "Dave")
        with ThreadPoolExecutor(max_workers=2) as pool:
            fc = pool.submit(c, "punch", introducer=teahouse_addr, tag="punch-room-1", secret="punch-pass-1")
            fd = pool.submit(d, "punch", introducer=teahouse_addr, tag="punch-room-1", secret="punch-pass-1")
            rc, rd = fc.result(timeout=20), fd.result(timeout=20)
        assert rc["ok"] and "status" not in rc, rc
        assert rd["ok"] and "status" not in rd, rd

        c("say", peer=str(rc["id"]), text="hello via udp punch")
        until(lambda: any(
            e["event"].get("text") == "hello via udp punch"
            for e in d("recent")["events"]
        ))

        # 3. Loud validation failures on bad punch arguments
        c("punch", introducer=teahouse_addr, tag="   ", error="empty")
        c("punch", introducer="not-an-ip", tag="x", error="IP:PORT")


def test_await_secret_stable_and_one_shot():
    with ExitStack() as stack:
        # Stable gate survives failed attempts and multiple valid callers
        host = start_mcp(stack, "Host")
        intruder = start_mcp(stack, "Intruder")
        c1 = start_mcp(stack, "Guest1")
        c2 = start_mcp(stack, "Guest2")

        host("await_secret", secret="bad-type", stable="yes", error="Invalid argument stable")
        gate = "0123456789abcdef0123456789abcdef"
        res = host("await_secret", secret=gate, stable=True)
        assert res == {"ok": True, "stable": True}, res

        host_addr = host("status")["status"]["listen_addr"]
        intruder("dial", addr=host_addr, secret="wrong-secret", error="暗号")
        r1 = c1("dial", addr=host_addr, secret=gate)
        r2 = c2("dial", addr=host_addr, secret=gate)
        assert r1["ok"] and r2["ok"]

        c2("say", peer=str(r2["id"]), text="second caller passed stable gate")
        until(lambda: any(
            e["event"].get("text") == "second caller passed stable gate"
            for e in host("recent")["events"]
        ))

        # Default one-shot gate is consumed by the first successful caller
        host2 = start_mcp(stack, "HostOneShot")
        d1 = start_mcp(stack, "First")
        d2 = start_mcp(stack, "Second")
        res2 = host2("await_secret", secret="once-only-secret")
        assert res2 == {"ok": True, "stable": False}, res2
        host2_addr = host2("status")["status"]["listen_addr"]
        assert d1("dial", addr=host2_addr, secret="once-only-secret")["ok"]
        assert d2("dial", addr=host2_addr)["ok"]


if __name__ == "__main__":
    test_teahouse_meet_and_udp_punch()
    test_await_secret_stable_and_one_shot()
    print("PASS: teahouse meet, UDP introducer punch, stable & one-shot passphrase gates")
