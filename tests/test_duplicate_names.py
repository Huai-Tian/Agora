"""Run after cargo build. Uses three isolated loopback MCP processes."""
import json
import subprocess
import time
from contextlib import ExitStack
from pathlib import Path
import os

binary = Path(__file__).resolve().parents[1] / "target/debug" / (
    "agora.exe" if os.name == "nt" else "agora"
)


def start(stack, name, *options):
    proc = stack.enter_context(subprocess.Popen(
        [binary, "mcp", "--name", name, *options], stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, text=True, encoding="utf-8"))
    stack.callback(proc.terminate)

    def call(tool, error=None, **args):
        req = dict(jsonrpc="2.0", id=1, method="tools/call",
                   params=dict(name="agora_" + tool, arguments=args))
        print(json.dumps(req), file=proc.stdin, flush=True)
        result = json.loads(proc.stdout.readline())["result"]
        text = result["content"][0]["text"]
        call.text_bytes = len(text.encode("utf-8"))
        if error:
            assert result["isError"] and error in text, text
            return
        assert not result["isError"], text
        return json.loads(text)
    return call


def until(check):
    for _ in range(100):
        if check():
            return
        time.sleep(0.1)
    raise AssertionError("Timed out waiting for " + str(check))


def test_duplicate_names():
    with ExitStack() as stack:
        a, b, c = [start(stack, n) for n in ("A", "B", "A")]
        for peer in (b, c):
            line = a("dial", addr=peer("status")["status"]["listen_addr"])["id"]
        a("circle", error="Duplicate circle name")
        assert not a("status")["status"]["circles"]
        a("circle", members=["B"], seats="open")
        until(lambda: a("status")["status"]["circles"])
        a("bring", peer=str(line))
        until(lambda: c("status")["status"]["seat_offers"])
        c("sit", error="Offer retained")
        c("sit", name="B", error="Offer retained")
        assert c("status")["status"]["seat_offers"]
        assert c("sit", name="C")["submitted"]
        for peer in (a, b, c):
            until(lambda: any(g["members"] == 3
                              for g in peer("status")["status"]["circles"]))
        for sender in (c, a, b):
            label = sender("status")["status"]["listen_addr"]
            sender("gsay", text=label, circle_id=a("status")["status"]["circles"][0]["circle_id"])
            for receiver in (a, b, c):
                if receiver is sender:
                    continue
                until(lambda: any(e["event"].get("text") == label
                                  for e in receiver("recent")["events"]))


def test_solo_with_duplicate_names():
    with ExitStack() as stack:
        a, b = [start(stack, "A") for _ in range(2)]
        a("dial", addr=b("status")["status"]["listen_addr"])
        a("circle", error="Duplicate circle name")
        assert a("circle", solo=True)["invited"] == 0
        until(lambda: a("status")["status"]["circles"])
        assert a("status")["status"]["circles"][0]["members"] == 1
        assert not b("status")["status"]["circles"]


if __name__ == "__main__":
    test_solo_with_duplicate_names()
    test_duplicate_names()
    print("PASS: duplicate names, subset, retry, membership, group delivery")
