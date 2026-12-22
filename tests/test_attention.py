"""Verify the bytes at both destinations across interleaved actions."""
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory
from test_duplicate_names import start, until


def test_attention():
    with TemporaryDirectory() as raw, ExitStack() as stack:
        root = Path(raw)
        a, b, c = [start(stack, n, "--received-dir", str(root / n)) for n in "ABC"]

        def status(p):
            return p("status")["status"]

        def request(p):
            return status(p)["pending_files"][0]["request_id"]

        src = root / "same.dat"
        for p in (b, c):
            a("dial", addr=status(p)["listen_addr"])
        src.write_bytes(b"old")
        a("file", peer="B", path=str(src))
        until(lambda: status(b)["pending_files"])
        token = request(b)
        b("no", request_id=token)
        until(lambda: any(e["event"]["kind"] == "file_declined" for e in a("recent")["events"]))
        src.write_bytes(b"B" * 524288)
        other = root / "other.dat"
        other.write_bytes(b"C" * 524288)
        a("file", peer="B", path=str(src))
        a("file", peer="C", path=str(other))
        until(lambda: status(b)["pending_files"] and status(c)["pending_files"])
        a("file", peer="B", path=str(other), error="already has")
        b("yes", request_id=token, error="expired")
        b("no", call_id=1, error="Invalid argument")
        b("receive", scope="call", peer="A", policy="always", error="Invalid argument")
        b("yes", request_id=request(b))
        c("yes", request_id=request(c))
        for _ in range(4):
            a("say", peer="B", text="for B")
            a("say", peer="C", text="for C")
        until(lambda: len([e for e in a("recent")["events"] if e["event"]["kind"] == "file_delivered"]) == 2)
        for p, label, source in ((b, "B", src), (c, "C", other)):
            until(lambda: (root / label / source.name).exists())
            assert (root / label / source.name).read_bytes() == source.read_bytes()
            until(lambda: len(p("recent", channel="heard")["events"]) >= 4)
            assert {e["event"]["text"] for e in p("recent", channel="heard")["events"]} == {"for " + label}


if __name__ == "__main__":
    test_attention()
    print("PASS: concurrent files, actual readers, stale response and same-line retry")
