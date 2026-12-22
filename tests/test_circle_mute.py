"""4.2.1 has no reliable per-circle mute. Verify the replacement event contract."""
from contextlib import ExitStack
from test_duplicate_names import start, until


def seen(peer, text):
    return any(e["event"].get("text") == text for e in peer("recent", channel="heard")["events"])


def test_heard():
    with ExitStack() as stack:
        a, b, c = [start(stack, n) for n in "ABC"]
        for peer in (b, c):
            a("dial", addr=peer("status")["status"]["listen_addr"])
        a("circle")
        for peer in (a, b, c):
            until(lambda: peer("status")["status"]["circles"])
        cid = a("status")["status"]["circles"][0]["circle_id"]
        a("circle", members=["B"])
        until(lambda: len(b("status")["status"]["circles"]) == 2)
        other = next(g["circle_id"] for g in b("status")["status"]["circles"]
                     if g["circle_id"] != cid)
        a("circle_mute", circle_id=cid, name="B", muted=True, error="Unknown")
        b("bye", circle_id=cid, error="Invalid argument")
        b("gsay", text="ambiguous", error="Specify circle_id")
        a("say", text="ambiguous", error="Specify peer")
        b("gsay", circle_id=cid, text="via center")
        until(lambda: seen(c, "via center"))
        b("gsay", circle_id=other, text="other")
        b("say", peer="A", text="direct")
        until(lambda: seen(a, "other") and seen(a, "direct"))
        assert not seen(c, "other") and not seen(c, "direct")
        assert all(e["channel"] == "heard" for e in a("recent")["events"]
                   if e["event"]["kind"] == "heard")
        a("say", peer="B", text="B only")
        until(lambda: seen(b, "B only"))
        assert not seen(c, "B only")
        a("word", peer="C")
        assert not a("word", circle_id=cid)["word"]["p2p"]


if __name__ == "__main__":
    test_heard()
    print("PASS: incoming speech, explicit destinations and relay")
