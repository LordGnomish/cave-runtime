# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
"""A Keycloak on this computer, for the scripts beside this one.

Start one of the release that is compared, from its archive:

    KC_BOOTSTRAP_ADMIN_USERNAME=admin KC_BOOTSTRAP_ADMIN_PASSWORD=admin \
        bin/kc.sh start-dev --http-host=127.0.0.1 --http-port=8180

and then a script. It writes what the server answers to the file of its name.
There are no tokens in it: `tests/keycloak_answers.rs` plays the same cases.
"""

import base64
import json
import pathlib
import urllib.error
import urllib.parse
import urllib.request

SERVER = "http://127.0.0.1:8180"
OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def call(method, path, form=None, headers=None, body=None):
    """The status and the JSON of an answer."""
    headers, data = dict(headers or {}), None
    if body is not None:
        data = json.dumps(body).encode()
        headers["Content-Type"] = "application/json"
    elif form is not None:
        data = urllib.parse.urlencode(form).encode()
    request = urllib.request.Request(SERVER + path, data, headers, method=method)
    try:
        answer = OPENER.open(request)
    except urllib.error.HTTPError as error:
        answer = error
    text = answer.read().decode()
    return answer.status, json.loads(text) if text.startswith(("{", "[")) else text


def claims(token):
    """What a token says. Nothing is verified."""
    part = token.split(".")[1]
    return json.loads(base64.urlsafe_b64decode(part + "=" * (-len(part) % 4)))


class Realm:
    """A new realm with the user `alice`, for as long as `with` lasts."""

    def __init__(self, name):
        self.name = name
        self.oidc = f"/realms/{name}/protocol/openid-connect"
        form = {"grant_type": "password", "client_id": "admin-cli"}
        form.update(username="admin", password="admin")
        token = call("POST", "/realms/master/protocol/openid-connect/token", form)[1]
        self.admin = {"Authorization": "Bearer " + token["access_token"]}

    def __enter__(self):
        self.manage("DELETE", f"/admin/realms/{self.name}", (204, 404))
        self.manage("POST", "/admin/realms", (201,), {"realm": self.name, "enabled": True})
        self.add_user("alice")
        return self

    def __exit__(self, *_):
        self.manage("DELETE", f"/admin/realms/{self.name}", (204,))

    def manage(self, method, path, good, body=None):
        status, answer = call(method, path, headers=self.admin, body=body)
        assert status in good, (method, path, status, answer)
        return answer

    def add_user(self, name):
        """Adds a user with the password `pw`, and returns the ID."""
        password = {"type": "password", "value": "pw", "temporary": False}
        user = {"username": name, "enabled": True, "credentials": [password]}
        user.update(email=f"{name}@example.com", firstName="A", lastName="B")
        self.manage("POST", f"/admin/realms/{self.name}/users", (201,), user)
        return self.user_id(name)

    def user_id(self, name):
        path = f"/admin/realms/{self.name}/users?exact=true&username={name}"
        return self.manage("GET", path, (200,))[0]["id"]

    def client(self, name, audiences=(), mappers=(), **more):
        """Adds a client with the secret `p`, whose tokens are for `audiences`."""
        body = {"clientId": name, "secret": "p", "directAccessGrantsEnabled": True}
        body["serviceAccountsEnabled"] = True
        body["protocolMappers"] = list(mappers) + [
            mapper(f"for-{one}", "oidc-audience-mapper", {"included.client.audience": one})
            for one in audiences
        ]
        self.manage("POST", f"/admin/realms/{self.name}/clients", (201,), {**body, **more})

    def token(self, client, form, headers=None):
        form = {"client_id": client, "client_secret": "p", **form}
        return call("POST", self.oidc + "/token", form, headers)

    def sign_in(self, client, headers=None, user="alice"):
        form = {"grant_type": "password", "username": user, "password": "pw"}
        status, answer = self.token(client, form, headers)
        assert status == 200, answer
        return answer


def mapper(name, kind, config):
    config = {"access.token.claim": "true", **config}
    return {
        "name": name,
        "protocol": "openid-connect",
        "protocolMapper": kind,
        "config": config,
    }


def write(script, cases):
    """Writes the cases beside `script`, with the release of the server."""
    form = {"grant_type": "password", "client_id": "admin-cli"}
    form.update(username="admin", password="admin")
    token = call("POST", "/realms/master/protocol/openid-connect/token", form)[1]
    admin = {"Authorization": "Bearer " + token["access_token"]}
    info = call("GET", "/admin/serverinfo", headers=admin)[1]
    record = {"keycloak": info["systemInfo"]["version"], "cases": cases}
    file = pathlib.Path(script).with_suffix(".json")
    file.write_text(json.dumps(record, indent=2) + "\n")
    print(f"{file}: {len(cases)} cases of Keycloak {record['keycloak']}")
