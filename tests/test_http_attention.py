"""Two controllers share one citizen. Verify the remote MCP and HTTP contracts."""
import json
import subprocess
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from urllib.request import urlopen, Request
from urllib.error import HTTPError
from test_duplicate_names import start, until, binary


def test_http_attention():
    with ExitStack() as stack:
        host = stack.enter_context(subprocess.Popen(
            [binary, "serve", "-n", "host", "-l", "127.0.0.1:0", "-u", "127.0.0.1:0", "--headless"],
            stderr=subprocess.PIPE, text=True, encoding="utf-8"))
        stack.callback(host.terminate)
        api = next(line.split("Local UI  : ")[1].strip() for line in host.stderr if "Local UI  :" in line)
        remote = start(stack, "bridge", "--api", api)
        peers = [start(stack, n) for n in "BC"]
        for p in peers:
            remote("dial", addr=p("status")["status"]["listen_addr"])

        def post(path, **args):
            req = Request(api+"/api/"+path, json.dumps(args).encode(), {"content-type":"application/json"})
            with urlopen(req,timeout=5) as resp:
                assert json.load(resp)["ok"]

        for path, args in [("no",dict(call_id=1,peer="B")),("bye",dict(circle_id="1",peer="B"))]:
            try:
                post(path, **args)
            except HTTPError as exc:
                assert exc.code == 422
            else:
                raise AssertionError("retired arguments accepted")

        with ThreadPoolExecutor(max_workers=4) as pool:
            list(pool.map(lambda n: post("say",peer="BC"[n%2],text=str(n)), range(20)))
        for idx, p in enumerate(peers):
            def received():
                return {int(e["event"]["text"]) for e in p("recent",channel="heard")["events"]}
            until(lambda: len(received()) >= 10)
            assert received() == set(range(idx,20,2))
        remote("word",peer="B")
        cmd = [binary,"ctl","--api",api,"word","--peer","C"]
        result = subprocess.run(cmd, capture_output=True, timeout=5)
        assert result.returncode == 0 and b'"C"' in result.stdout, result
        assert len(remote("status")["status"]["peers"]) == 2
        assert remote("circle", solo=True)["invited"] == 0
        until(lambda: len(remote("status")["status"]["circles"]) == 1)
        cmd = [binary, "ctl", "--api", api, "circle", "--solo"]
        result = subprocess.run(cmd, capture_output=True, timeout=5)
        assert result.returncode == 0, result
        until(lambda: len(remote("status")["status"]["circles"]) == 2)
        assert all(not peer("status")["status"]["circles"] for peer in peers)


if __name__ == "__main__":
    test_http_attention()
    print("PASS: HTTP, ctl, remote MCP, interleaved delivery, retired arguments")
