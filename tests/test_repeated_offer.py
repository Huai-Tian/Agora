"""Invitation selection, replacement and independent lines on 4.2.1."""
from contextlib import ExitStack
from test_duplicate_names import start, until


def test_repeated_offer():
    with ExitStack() as stack:
        a, b, c = [start(stack, n) for n in "ABC"]

        def status(peer):
            return peer("status")["status"]

        def offers():
            return {o["from"]: o["offer_id"] for o in status(b)["seat_offers"]}

        for peer in (a, c):
            peer("circle", seats="open")
            until(lambda: status(peer)["circles"])
            peer("dial", addr=status(b)["listen_addr"])
            peer("bring", peer="B")
        until(lambda: len(offers()) == 2)
        original = offers()
        b("sit", error="Specify offer_id")
        a("bring", peer="B")
        until(lambda: offers()["A"] != original["A"])
        assert offers()["C"] == original["C"]
        b("sit", offer_id=original["A"], error="replaced")
        # The latest offer is A. Choose C explicitly, with a name taken at A.
        assert b("sit", offer_id=original["C"], name="A")["submitted"]
        until(lambda: len(status(b)["circles"]) == 1)
        assert status(b)["circles"][0]["circle_id"] == status(c)["circles"][0]["circle_id"]
        assert list(offers()) == ["A"]
        b("sit", name="A", error="Offer retained")
        b("sit", offer_id=offers()["A"])
        until(lambda: len(status(b)["circles"]) == 2)
        assert not offers()


if __name__ == "__main__":
    test_repeated_offer()
    print("PASS: per-line offers, stale selection, alias retry, two tables")
