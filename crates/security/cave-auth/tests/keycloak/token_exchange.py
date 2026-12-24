#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
# Copyright 2026 Cave Runtime contributors
"""The standard token exchange of a Keycloak, see `server.py`.

Start it with `--features=token-exchange-delegation,parameterized-scopes`:
without them it passes over an actor.
Needs the package `cryptography`, for the proofs of DPoP.
"""

import base64
import json
import os
import time

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec, utils
from server import SERVER, Realm, call, claims, mapper, write

GRANT = "urn:ietf:params:oauth:grant-type:token-exchange"
TYPE = "urn:ietf:params:oauth:token-type:"
KEY = ec.generate_private_key(ec.SECP256R1())


def text(octets):
    return base64.urlsafe_b64encode(octets).rstrip(b"=").decode()


def proof(url):
    """A proof of DPoP (RFC 9449) for a POST to `url`."""
    point = KEY.public_key().public_numbers()
    jwk = {"kty": "EC", "crv": "P-256"}
    jwk.update(x=text(point.x.to_bytes(32, "big")), y=text(point.y.to_bytes(32, "big")))
    header = {"typ": "dpop+jwt", "alg": "ES256", "jwk": jwk}
    said = {"jti": os.urandom(9).hex(), "htm": "POST", "htu": url, "iat": int(time.time())}
    signed = ".".join(text(json.dumps(part).encode()) for part in (header, said))
    der = KEY.sign(signed.encode(), ec.ECDSA(hashes.SHA256()))
    r, s = utils.decode_dss_signature(der)
    return signed + "." + text(r.to_bytes(32, "big") + s.to_bytes(32, "big"))


def kind(name):
    return {"requested_token_type": TYPE + name}


def actor(name, type="access_token"):
    return {"actor_token": name, "actor_token_type": TYPE + type}


# The name of a case, whose token comes to which client, and what else the
# request says. `None` leaves a parameter out.
CASES = [
    ("an access token", "front", "req", {}),
    ("the token of the client itself", "own", "req", {}),
    ("a token that ends before the new one would", "short", "req", {}),
    ("a token for another client", "elsewhere", "req", {}),
    ("a token that nobody has signed", "garbage", "req", {}),
    ("a token about who may act", "acting", "req", {}),
    ("another grant", "front", "req", {"grant_type": "urn:example:other"}),
    ("without a subject token", "front", "req", {"subject_token": None}),
    ("without its type", "front", "req", {"subject_token_type": None}),
    ("an ID token asked for", "front", "req", kind("id_token")),
    ("an access token asked for", "front", "req", kind("access_token")),
    ("a refresh token asked for", "front", "req", kind("refresh_token")),
    ("a JWT asked for", "front", "req", kind("jwt")),
    ("SAML 1.1 asked for", "front", "req", kind("saml1")),
    ("a type nobody knows asked for", "front", "req", kind("other")),
    ("an ID token as the subject", "front", "req", {"subject_token_type": TYPE + "id_token"}),
    ("a JWT as the subject", "front", "req", {"subject_token_type": TYPE + "jwt"}),
    (
        "a refresh token as the subject",
        "front",
        "req",
        {"subject_token_type": TYPE + "refresh_token"},
    ),
    ("a type nobody knows as the subject", "front", "req", {"subject_token_type": "other"}),
    ("two audiences", "front", "req", {"audience": ["target", "target2"]}),
    ("an audience that is not allowed", "front", "req", {"audience": ["off"]}),
    ("one of two that is not allowed", "front", "req", {"audience": ["target", "off"]}),
    ("an audience that nobody knows", "front", "req", {"audience": ["nobody"]}),
    ("no audience", "front", "req", {"audience": None}),
    ("a client that may not exchange", "front", "off", {}),
    ("an actor that the token names", "acting", "req", actor("bob")),
    ("an actor that signed in at the client", "acting", "req", actor("bob at req")),
    ("an actor of another client", "acting", "req", actor("bob elsewhere")),
    ("an actor and a token that names nobody", "front", "req", actor("bob")),
    ("an actor and a token that names somebody else", "acting else", "req", actor("bob")),
    ("an actor at the client that the token names", "acting at req", "req", actor("bob at req")),
    ("an actor at another client than that", "acting at req", "req", actor("bob")),
    ("an actor of another issuer", "acting there", "req", actor("bob")),
    ("somebody who acts for themselves", "acting self", "req", actor("own")),
    ("an actor that nobody has signed", "acting", "req", actor("garbage")),
    ("an actor without its type", "acting", "req", {"actor_token": "bob"}),
    ("an ID token as the actor", "acting", "req", actor("bob", "id_token")),
    ("a JWT as the actor", "acting", "req", actor("bob", "jwt")),
    ("the type of an actor and no actor", "front", "req", {"actor_token_type": TYPE + "access_token"}),
    ("an ID token asked for with an actor", "acting", "req", {**actor("bob"), **kind("id_token")}),
    ("a bound actor without a proof", "acting", "bound", actor("bob bound")),
    ("a bound actor with a proof", "acting", "bound", {**actor("bob bound"), "proof": True}),
    ("a scope that the client has", "front", "req", {"scope": "email"}),
    ("a scope that it does not have", "front", "req", {"scope": "other"}),
    ("one of two that it does not have", "front", "req", {"scope": "email other"}),
    ("a scope twice", "front", "req", {"scope": "email email"}),
    ("the scope of OpenID Connect", "front", "req", {"scope": "openid"}),
    ("an empty scope", "front", "req", {"scope": ""}),
    ("a bound token of another client", "bound", "req", {}),
    ("a bound token of another client with a proof", "bound", "req", {"proof": True}),
    ("a bound token without a proof", "bound", "bound", {}),
    ("a bound token with a proof", "bound", "bound", {"proof": True}),
    ("a token that is bound to nothing, with a proof", "front", "req", {"proof": True}),
]


def main():
    may = {"standard.token.exchange.enabled": "true"}
    targets = ["target", "target2"]
    with Realm("token-exchange") as realm:
        ids = {"alice": realm.user_id("alice"), "bob": realm.add_user("bob")}
        for name in targets:
            realm.client(name)
        realm.client("req", targets, attributes=may)
        # Longer than the time of a new token, which is 300 seconds.
        long = {"access.token.lifespan": "600"}
        realm.client("off", ["req"], attributes=long)
        realm.client("front", ["req", "off"], attributes=long)
        realm.client("short", ["req"], attributes={"access.token.lifespan": "40"})
        dpop = {"dpop.bound.access.tokens": "true", **may}
        realm.client("bound", ["req", *targets], attributes=dpop)
        for name, may_act in {
            "acting": {"sub": ids["bob"]},
            "acting else": {"sub": "somebody"},
            "acting at req": {"sub": ids["bob"], "client_id": "req"},
            "acting there": {"sub": ids["bob"], "iss": "https://there.example.com"},
            "acting self": {"sub": ids["alice"]},
        }.items():
            claim = {"claim.name": "may_act", "jsonType.label": "JSON"}
            claim["claim.value"] = json.dumps(may_act)
            hardcoded = mapper("acting", "oidc-hardcoded-claim-mapper", claim)
            realm.client(name.replace(" ", "-"), ["req", "bound"], [hardcoded])

        url = SERVER + realm.oidc + "/token"
        tokens = {"garbage": "garbage"}
        for name, client, user in [
            ("front", "front", "alice"),
            ("own", "req", "alice"),
            ("short", "short", "alice"),
            ("elsewhere", "target", "alice"),
            ("bound", "bound", "alice"),
            ("acting", "acting", "alice"),
            ("acting else", "acting-else", "alice"),
            ("acting at req", "acting-at-req", "alice"),
            ("acting there", "acting-there", "alice"),
            ("acting self", "acting-self", "alice"),
            ("bob", "front", "bob"),
            ("bob at req", "req", "bob"),
            ("bob elsewhere", "target", "bob"),
            ("bob bound", "bound", "bob"),
        ]:
            headers = {"DPoP": proof(url)} if client == "bound" else None
            tokens[name] = realm.sign_in(client, headers, user)["access_token"]
        # So that a new token would end after the ones of 300 seconds.
        time.sleep(2)
        cases = []
        for name, subject, client, more in CASES:
            form = {
                "grant_type": GRANT,
                "subject_token": subject,
                "subject_token_type": TYPE + "access_token",
                "audience": ["target"],
                **more,
            }
            form = {key: value for key, value in form.items() if value is not None}
            sent = {"client_id": client, "client_secret": "p"}
            for key, value in form.items():
                is_token = key in ("subject_token", "actor_token")
                sent[key] = tokens[value] if is_token else value
            audiences = sent.pop("audience", [])
            proven = sent.pop("proof", False)
            sent = [*sent.items(), *(("audience", one) for one in audiences)]
            headers = {"DPoP": proof(url)} if proven else None
            status, answer = call("POST", realm.oidc + "/token", sent, headers)
            if status == 200:
                new, old = claims(answer["access_token"]), claims(tokens[subject])
                act = new.get("act")
                if act:
                    act["sub"] = next(name for name, id in ids.items() if id == act["sub"])
                audience = new["aud"] if isinstance(new["aud"], list) else [new["aud"]]
                answer = {
                    "token_type": answer["token_type"],
                    "issued_token_type": answer["issued_token_type"],
                    "aud": sorted(audience),
                    "azp": new["azp"],
                    "same_subject": new["sub"] == old["sub"],
                    "ends_with_the_subject_token": new["exp"] == old["exp"],
                    "bound": "cnf" in new,
                    "act": act,
                }
            else:
                answer = {"error": answer["error"]}
            cases.append(
                {"name": name, "client": client, "request": form, "status": status, "answer": answer}
            )
    write(__file__, cases)


if __name__ == "__main__":
    main()
