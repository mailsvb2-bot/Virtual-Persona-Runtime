"""Loopback HTTP + PostgreSQL + authenticated aiortc worker STOP acceptance.

Run against the existing isolated Persona and voice owner-lab fixtures with
the memory feature and disposable TLS PostgreSQL configured. No external
provider, real memory or browser/receiver evidence is asserted here.
"""
from http.cookiejar import CookieJar
import json
from urllib.request import build_opener, HTTPCookieProcessor, Request
from urllib.error import HTTPError

BASE = "http://127.0.0.1:18787"
WORKER = "http://127.0.0.1:18789"


class Client:
    def __init__(self):
        self.opener = build_opener(HTTPCookieProcessor(CookieJar()))
        with self.opener.open(BASE + "/api/bootstrap", timeout=10) as response:
            self.csrf = json.load(response)["csrf_token"]

    def call(self, path, body, expected=200):
        request = Request(BASE + path, data=json.dumps(body).encode(), headers={
            "content-type": "application/json",
            "x-vpr-csrf": self.csrf,
            "origin": BASE,
        })
        try:
            response = self.opener.open(request, timeout=40)
        except HTTPError as error:
            response = error
        with response:
            result = json.load(response)
            # Never include credentials in a failure's diagnostic output.
            assert response.status == expected, (path, response.status, result.get("code"))
            return result


def provision():
    owner = Client()
    owner.call("/api/persona/create", {"persona_id": "rt1-memory-privacy-e2e"}, 201)
    for answer in ["Слушаю внимательно", "Говорю спокойно", "Отвечаю кратко"]:
        owner.call("/api/persona/capture/answer", {"answer": answer})
    claims = owner.call("/api/persona/capture/finish", {})["claims"]
    assert len(claims) == 3
    for claim in claims:
        owner.call("/api/persona/claims/approve", {"claim_id": claim["claim_id"]})
    review = owner.call("/api/persona/review/complete", {})
    assert review["persona_version"] == 2
    owner_token = owner.call("/api/rt1/owner/provision", {})["owner_token"]
    visitor_token = owner.call("/api/rt1/owner/publish", {
        "owner_token": owner_token, "expected_persona_version": 2,
    })["visitor_token"]
    return owner, owner_token, visitor_token


def join(invitation, key=None):
    client = Client()
    body = {"visitor_token": invitation, "consent": True}
    if key:
        body["memory_token"] = key
    result = client.call("/api/rt1/visitor/start", body)
    return client, result["session_id"]


def memory(visitor, action, key=None, expected=200, **extra):
    client, session_id = visitor
    body = {"session_id": session_id, **extra}
    if key:
        body["memory_token"] = key
    return client.call("/api/rt1/visitor/memory/" + action, body, expected)


def enroll(visitor):
    key = memory(visitor, "enroll")["memory_token"]
    assert len(key) == 64
    assert memory(visitor, "consent", key, enabled=True)["consent"] is True
    assert memory(visitor, "connect", key)["memory_connected"] is True
    return key


def assert_closed(visitor):
    client, session_id = visitor
    for action in ["status", "close"]:
        result = client.call("/api/rt1/visitor/" + action, {"session_id": session_id})
        assert result["remote_stop_confirmed"] is True
        assert result["remote_video_stop_confirmed"] is True


def assert_senders(count):
    request = Request(WORKER + "/__state", headers={"authorization": "Bearer rt1-local-e2e-secret"})
    with build_opener().open(request, timeout=10) as response:
        state = json.load(response)
    assert (state["audio_senders_live"], state["video_senders_live"]) == (count, count)


def main():
    owner, owner_token, invite = provision()
    try:
        # Current worker deliberately permits one active operation. Exercise
        # exact caller identity across three sequential admitted sessions;
        # simultaneous same-token selection is covered by Rust unit tests.
        original = join(invite)
        key = enroll(original)
        assert_senders(1)
        original[0].call("/api/rt1/visitor/close", {"session_id": original[1]})
        assert_closed(original)
        assert_senders(0)

        caller = join(invite)
        assert_senders(1)
        receipt = memory(caller, "rotate", key)
        assert receipt["session_stopped"] is True
        rotated = receipt["memory_token"]
        assert len(rotated) == 64 and rotated != key
        assert_closed(caller)
        assert_senders(0)

        different = join(invite)
        different_key = enroll(different)
        memory(different, "list", key, expected=403)
        assert "facts" in memory(different, "list", rotated)
        assert_senders(1)
        assert memory(different, "consent", rotated, enabled=False)["session_stopped"] is True
        assert_closed(different)
        assert_senders(0)

        rejoined = join(invite, different_key)
        assert "facts" in memory(rejoined, "list", different_key)
        rejoined[0].call("/api/rt1/visitor/close", {"session_id": rejoined[1]})
        assert_closed(rejoined)
        assert_senders(0)
        print("RT1_MEMORY_PRIVACY_HTTP_WORKER_POSTGRES_OK callers=2 different_key_preserved=1 terminal_retry=4 (media proof separate)")
    finally:
        owner.call("/api/rt1/owner/pause", {"owner_token": owner_token})


if __name__ == "__main__":
    main()
