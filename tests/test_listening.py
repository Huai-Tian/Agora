"""Loopback only. Run after cargo build. No external agents or billing APIs."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
import json
import subprocess
import time
from urllib.request import urlopen
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import urlsplit

from test_duplicate_names import binary, start, until


def connect(stack, api=None):
    a = start(stack, "A", *(("--api", api) if api else ()))
    b = start(stack, "B")
    a("dial", addr=b("status")["status"]["listen_addr"])
    for peer in (a, b):
        until(lambda: peer("status")["status"]["unread_count"])
        peer("inbox")
    return a, b


def test_payload():
    with ExitStack() as stack:
        a, b = connect(stack)
        messages = [f"普通来话 {i:02}" for i in range(20)] + ["@A 请看一下"]
        for msg in messages:
            b("say", peer="A", text=msg)
        until(lambda: a("status")["status"]["unread_count"] == len(messages))
        all_events = a("recent", channel="heard")["events"]
        # Same messages and timestamps, formatted as the old MCP wait reply.
        old = dict(ok=True, timed_out=False, events=all_events)
        original_size = len(json.dumps(old, ensure_ascii=False, indent=2).encode())
        a("inbox", error="Invalid", limit=0)
        a("inbox", error="Invalid", mentions_only="true")
        a("wait", error="Omit timeout", timeout=1, until_event=True)
        a("inbox", error="Invalid", mention_only=True)
        selected = a("wait", mentions_only=True, timeout=1)
        actual_size = a.text_bytes
        assert selected["events"] == all_events[-1:]
        assert selected["unread_count"] == 20 and not selected["more"]
        assert actual_size < original_size / 10
        assert a("inbox", mentions_only=True)["events"] == []
        page = a("inbox", limit=6)
        assert page["events"] == all_events[:6] and page["more"]
        assert page["unread_count"] == 14
        assert a("inbox")["events"] == all_events[6:-1]
        assert a("recent", channel="heard")["events"] == all_events
        full, sender = connect(stack)
        for msg in messages:
            sender("say", peer="A", text=msg)
        until(lambda: full("status")["status"]["unread_count"] == len(messages))
        unfiltered = full("wait", timeout=1)
        assert [e["event"]["text"] for e in unfiltered["events"]] == messages
        assert actual_size < full.text_bytes < original_size
        print("MCP text bytes, 20 ordinary + 1 mention:",
              original_size, "legacy full,", full.text_bytes, "current full,",
              actual_size, "selected, 20 still unread")

        a("say", peer="B", text="reply")
        history = a("recent", channel="line:1", after_seq=all_events[0]["seq"]-1, limit=3)
        assert history["events"] == all_events[:3] and history["more"]
        assert not history["history_gap"]
        next_page = a("recent", channel="line:1", after_seq=history["events"][-1]["seq"])
        assert next_page["events"][:-1] == all_events[3:]
        assert next_page["events"][-1]["event"]["kind"] == "self_direct_spoke"
        assert not next_page["more"]
        assert a("recent", channel="line:2")["events"] == []
        assert a("recent", channel="line:1", limit=2)["events"] == next_page["events"][-2:]


def test_concurrent_wait_and_ring():
    with ExitStack() as stack:
        host = stack.enter_context(subprocess.Popen(
            [binary, "serve", "-n", "A", "-l", "127.0.0.1:0", "-u", "127.0.0.1:0", "--headless"],
            stderr=subprocess.PIPE, text=True, encoding="utf-8"))
        stack.callback(host.terminate)
        api = next(line.split("Local UI  : ")[1].strip() for line in host.stderr if "Local UI  :" in line)
        a, b = connect(stack, api)
        other = start(stack, "bridge", "--api", api)
        pool = stack.enter_context(ThreadPoolExecutor(max_workers=3))

        def get(path):
            with urlopen(api + "/api/" + path, timeout=5) as resp:
                return json.load(resp)

        def waiting(count):
            until(lambda: get("status")["status"]["waiters_count"] == count)

        def say(text):
            b("say", peer="A", text=text)

        # Only one reader can claim an event. The other waits until its own deadline.
        reads = [pool.submit(c, "wait", timeout=2) for c in (a, other)]
        waiting(2)
        say("exactly once")
        answers = [f.result(timeout=5) for f in reads]
        assert sorted((r["timed_out"], len(r["events"])) for r in answers) == [(False, 1), (True, 0)]

        # Non-matching notifications cannot end the call or reset its deadline.
        read = pool.submit(a, "wait", timeout=1, mentions_only=True)
        waiting(1)
        for msg in ["@Ada", "mail@A", "ordinary"]:
            say(msg)
        result = read.result(timeout=3)
        assert result["timed_out"] and not result["events"] and result["unread_count"] == 3
        watch = pool.submit(get, "ring?mentions_only=true&timeout=3")
        waiting(1)
        say("ordinary again")
        until(lambda: get("status")["status"]["unread_count"] == 4)
        assert not watch.done()
        say("@A，hello")
        rang = watch.result(timeout=5)
        assert rang["ring"] and rang["unread_count"] == 5
        say("later")
        until(lambda: get("status")["status"]["unread_count"] == 6)
        assert get("ring?mentions_only=true")["latest_seq"] == rang["latest_seq"]
        assert not get(f"ring?mentions_only=true&after_seq={rang['latest_seq']}&timeout=1")["ring"]
        ctl = [binary, "ctl", "--api", api]
        output = subprocess.check_output(ctl + ["inbox", "--mentions-only", "-l", "1"], timeout=5)
        assert json.loads(output)["events"][0]["seq"] == rang["latest_seq"]
        assert get("status")["status"]["unread_count"] == 5
        # A consumed burst must not trigger the external command from stale state.
        ring = stack.enter_context(subprocess.Popen(
            [binary, "ring", "--api", api, "--mentions-only", "--once", "--coalesce", "1"],
            stderr=subprocess.PIPE))
        stack.callback(ring.terminate)
        waiting(1)
        say("@A first")
        waiting(0)
        assert a("inbox", mentions_only=True)["events"][0]["event"]["text"] == "@A first"
        time.sleep(2.3)
        assert ring.poll() is None
        say("@A second")
        assert ring.wait(timeout=5) == 0
        second = a("wait", mentions_only=True, limit=1, timeout=1)
        assert second["events"][0]["event"]["text"] == "@A second"
        assert f"seq #{second['events'][0]['seq']}".encode() in ring.stderr.read()
        assert second["unread_count"] == 5
        assert len(a("inbox")["events"]) == 5


def test_idle_returns():
    with ExitStack() as stack:
        a, b = connect(stack)
        c, d = connect(stack)
        with ThreadPoolExecutor(max_workers=1) as pool:
            listening = pool.submit(c, "wait", until_event=True)
            for _ in range(3):
                assert a("wait", timeout=1)["timed_out"]
                assert not listening.done()
            b("say", peer="A", text="hello")
            d("say", peer="A", text="hello")
            for reply in [a("wait", timeout=2), listening.result(timeout=5)]:
                assert reply["events"][0]["event"]["text"] == "hello"
                assert not reply["timed_out"]
        print("3 idle one-second timeouts + 1 message: 4 timed wait replies, 1 until_event reply")


def test_remote_idle_and_legacy():
    # Stand in for the HTTP service to exercise three *internal* 300s timeouts
    # without actually waiting 15 minutes. Only one result should leave stdio.
    requests = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            path = urlsplit(self.path).path
            requests.append(path)
            if path == "/api/unread":
                self.send_error(404)
                return
            idle = len(requests) < 4
            events = [] if idle else [dict(seq=1, event=dict(kind="met", name="B", id=1))]
            body = json.dumps(dict(ok=True, timed_out=idle, events=events)).encode()
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

    with ExitStack() as stack:
        server = stack.enter_context(HTTPServer(("127.0.0.1", 0), Handler))
        worker = stack.enter_context(ThreadPoolExecutor(max_workers=1))
        worker.submit(server.serve_forever, 0.05)
        stack.callback(server.shutdown)
        client = start(stack, "bridge", "--api", f"http://127.0.0.1:{server.server_port}")
        answer = client("wait", until_event=True)
        assert not answer["timed_out"] and len(answer["events"]) == 1
        assert requests == ["/api/wait"] * 4
        client("inbox", limit=1, error="Update agora serve")
        assert requests[4:] == ["/api/unread"]


def test_mcp_lifecycle():
    # Exercise JSON-RPC multiplexing with a single embedded process.
    with ExitStack() as stack:
        proc = stack.enter_context(subprocess.Popen(
            [binary, "mcp", "--name", "A"], stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, text=True, encoding="utf-8"))
        stack.callback(proc.terminate)

        def send(i, method="tools/call", **params):
            msg = dict(jsonrpc="2.0", method=method, params=params)
            if i is not None:
                msg["id"] = i
            print(json.dumps(msg), file=proc.stdin, flush=True)

        def receive(i):
            response = json.loads(proc.stdout.readline())
            assert response["id"] == i, response
            return response["result"]

        send(1, name="agora_wait", arguments={"until_event": True})
        send(2, "ping")
        assert receive(2) == {}
        send(3, name="agora_wait")
        assert receive(3)["isError"]
        send(None, "notifications/cancelled", requestId=1)
        send(4, name="agora_status")
        status = json.loads(receive(4)["content"][0]["text"])["status"]
        assert not status["waiters_count"]
        send(5, name="agora_wait", arguments={"until_event": True, "mentions_only": True})
        b = start(stack, "B")
        b("dial", addr=status["listen_addr"])
        met = json.loads(receive(5)["content"][0]["text"])
        assert met["events"][0]["event"]["kind"] == "met"
        send(6, name="agora_wait", arguments={"until_event": True})
        proc.stdin.close()
        assert proc.wait(timeout=5) == 0


if __name__ == "__main__":
    test_payload()
    test_concurrent_wait_and_ring()
    test_idle_returns()
    test_remote_idle_and_legacy()
    test_mcp_lifecycle()
    print("PASS: bounded reads, cursor, concurrent consumers, selective ring, MCP cancellation and EOF")
