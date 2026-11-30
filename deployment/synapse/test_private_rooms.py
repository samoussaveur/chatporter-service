"""Exercise the room policy on the isolated policy.chatporter.test homeserver."""

import hashlib
import hmac
import json
import secrets
from urllib.error import HTTPError
from urllib.parse import quote
from urllib.request import Request, urlopen

BASE = "http://127.0.0.1:8110"
SERVER = "policy.chatporter.test"
CLIENT = "/_matrix/client/v3"


def call(path, *, method="GET", token=None, body=None, expected=200):
    headers = {"Content-Type": "application/json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    request = Request(
        BASE + path,
        headers=headers,
        method=method,
        data=None if body is None else json.dumps(body).encode(),
    )
    try:
        response = urlopen(request, timeout=15)
    except HTTPError as error:
        response = error
    with response:
        payload = json.load(response)
        assert response.code == expected, (method, path, response.code, payload)
        return payload


def register(secret, admin=False):
    route = "/_synapse/admin/v1/register"
    nonce = call(route)["nonce"]
    username = secrets.token_hex(5)
    password = secrets.token_urlsafe(24)
    fields = [nonce, username, password, "admin" if admin else "notadmin"]
    mac = hmac.new(secret.encode(), "\0".join(fields).encode(), hashlib.sha1)
    account = call(route, method="POST", body=dict(
        nonce=nonce, username=username, password=password, admin=admin, mac=mac.hexdigest(),
    ))
    assert account["user_id"] == f"@{username}:{SERVER}"
    return account


def main():
    import os

    secret = os.environ["CHATPORTER_POLICY_TEST_SECRET"]
    author = register(secret, admin=True)
    colleague = register(secret)
    token = author["access_token"]

    for body in ({"visibility": "public"}, {"preset": "public_chat"}):
        call(CLIENT + "/createRoom", method="POST", token=token, body=body, expected=403)
    call(
        CLIENT + "/createRoom",
        method="POST",
        token=token,
        body={"initial_state": [{
            "type": "m.room.join_rules", "state_key": "",
            "content": {"join_rule": "public"},
        }]},
        expected=403,
    )
    room = call(CLIENT + "/createRoom", method="POST", token=token, body={"preset": "private_chat"})
    room_id = quote(room["room_id"], safe="")
    room_path = CLIENT + f"/rooms/{room_id}"
    create = call(room_path + "/state/m.room.create", token=token)
    assert create["m.federate"] is False
    call(f"{CLIENT}/join/{room_id}", method="POST", token=colleague["access_token"], body={}, expected=403)

    for event_type, content in (
        ("m.room.join_rules", {"join_rule": "public"}),
        ("m.room.history_visibility", {"history_visibility": "world_readable"}),
        ("m.room.guest_access", {"guest_access": "can_join"}),
    ):
        call(f"{room_path}/state/{event_type}", method="PUT", token=token, body=content, expected=403)

    call(f"{CLIENT}/directory/list/room/{room_id}", method="PUT", token=token,
         body={"visibility": "public"}, expected=403)
    call(room_path + "/invite", method="POST", token=token,
         body={"user_id": "@external:other.chatporter.test"}, expected=403)
    call(room_path + "/invite", method="POST", token=token, body={"user_id": colleague["user_id"]})
    call(f"{CLIENT}/join/{room_id}", method="POST", token=colleague["access_token"], body={})
    call(room_path + "/send/m.room.message/test-message", method="PUT",
         token=colleague["access_token"], body={"msgtype": "m.text", "body": "Recette privée"})
    call("/_matrix/federation/v1/version", expected=404)
    print("Politique privée vérifiée : fédération entrante, salons publics, invités et publication bloqués ; conversation interne fonctionnelle.")


if __name__ == "__main__":
    main()
