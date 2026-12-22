"""One citizen can start alone without abandoning a conversation or another table."""
from contextlib import ExitStack
from test_duplicate_names import start, until


def test_solo():
    with ExitStack() as stack:
        alice, bob, carol = [start(stack, n) for n in ("Alice", "Bob", "Carol")]

        def status(p):
            return p("status")["status"]

        def tables(p):
            return {g["circle_id"]: g["members"] for g in status(p)["circles"]}

        def heard(p):
            return [e["event"]["text"] for e in p("recent", channel="heard")["events"]]

        def word(p, cid):
            return p("word", circle_id=cid)["word"]["circle"]["word"]

        for p in (bob, carol):
            alice("dial", addr=status(p)["listen_addr"])
        assert alice("circle", members=["Bob"])["invited"] == 1
        until(lambda: len(tables(alice)) == 1 and tables(alice) == tables(bob))
        outer = next(iter(tables(alice)))
        original = word(alice, outer)
        assert word(bob, outer) == original

        alice("circle", solo="false", error="Invalid argument")
        alice("circle", solo=True, members=["Bob"], error="Choose solo")
        assert tables(alice) == {outer: 2}
        assert alice("circle", solo=True)["invited"] == 0
        until(lambda: len(tables(alice)) == 2)
        inner, = tables(alice).keys() - {outer}
        assert tables(alice) == {inner: 1, outer: 2}

        alice("gsay", circle_id=inner, text="before invitation")
        alice("gsay", circle_id=outer, text="outer still works")
        alice("say", peer="Carol", text="direct still works")
        until(lambda: "outer still works" in heard(bob) and "direct still works" in heard(carol))
        assert tables(bob) == {outer: 2} and not tables(carol)
        assert len(status(alice)["peers"]) == 2

        # An explicit message to the outer table must not redirect bring.
        alice("bring", peer="Carol")
        until(lambda: status(carol)["seat_offers"])
        offer, = status(carol)["seat_offers"]
        assert offer["table"] == ["Alice"]
        carol("sit", offer_id=offer["offer_id"])
        until(lambda: tables(carol) == {inner: 2} and tables(alice).get(inner) == 2)
        assert word(alice, inner) == word(carol, inner)
        assert word(alice, outer) == word(bob, outer) == original
        carol("gsay", circle_id=inner, text="inner only")
        until(lambda: "inner only" in heard(alice))
        alice("gsay", circle_id=outer, text="outer again")
        until(lambda: "outer again" in heard(bob))
        assert heard(bob) == ["outer still works", "outer again"]
        assert heard(carol) == ["direct still works"]

        # The original roll-call command still replaces the initiator's tables.
        assert alice("circle")["invited"] == 2
        until(lambda: len(tables(alice)) == 1 and 3 in tables(alice).values())
        fresh, = tables(alice)
        assert fresh not in (inner, outer)
        until(lambda: all(tables(p).get(fresh) == 3 for p in (bob, carol)))
        assert word(alice, fresh) == word(bob, fresh) == word(carol, fresh)

        # Formation of the new circle did not delete the other citizens' tables.
        assert tables(bob) == {outer: 2, fresh: 3}
        assert tables(carol) == {inner: 2, fresh: 3}
        for peer, old, label in [(bob, outer, "B"), (carol, inner, "C")]:
            peer("gsay", circle_id=old, text="old " + label)
            peer("gsay", circle_id=fresh, text="new " + label)
            until(lambda: "new " + label in heard(alice))
            until(lambda: any(e["event"]["kind"] == "circle_mumble"
                              for e in alice("recent", channel="circle:" + old)["events"]))
            assert "old " + label not in heard(alice)
        alice("gsay", circle_id=fresh, text="all three")
        until(lambda: all("all three" in heard(p) for p in (bob, carol)))


if __name__ == "__main__":
    test_solo()
    print("PASS: solo, invitation, direct and parallel tables, local counts, roll call")
