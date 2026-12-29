# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""The App Store Connect API. The account and the key come from the environment (see settings.sh)."""
import base64
import json
import os
import sys
import time
import urllib.error
import urllib.request

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.asymmetric.utils import decode_dss_signature


def _b64(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=")


def _token():
    with open(os.environ["ASC_KEY"], "rb") as f:
        key = serialization.load_pem_private_key(f.read(), password=None)
    now = int(time.time())
    head = _b64(json.dumps({"alg": "ES256", "kid": os.environ["ASC_KEY_ID"], "typ": "JWT"}).encode())
    body = _b64(json.dumps({"iss": os.environ["ASC_ISSUER"], "iat": now, "exp": now + 600, "aud": "appstoreconnect-v1"}).encode())
    r, s = decode_dss_signature(key.sign(head + b"." + body, ec.ECDSA(hashes.SHA256())))
    return (head + b"." + body + b"." + _b64(r.to_bytes(32, "big") + s.to_bytes(32, "big"))).decode()


def call(method, path, body=None):
    """Returns (HTTP status, parsed JSON)."""
    request = urllib.request.Request(
        "https://api.appstoreconnect.apple.com" + path, method=method,
        data=json.dumps(body).encode() if body else None,
        headers={"Authorization": "Bearer " + _token(), "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(request, timeout=60) as reply:
            return reply.status, json.loads(reply.read() or b"{}")
    except urllib.error.HTTPError as error:
        try:
            return error.code, json.loads(error.read())
        except ValueError:
            return error.code, {}


def errors(body):
    return "; ".join(str(e.get("detail") or e.get("title"))[:300] for e in body.get("errors", []))


def get(path):
    status, body = call("GET", path)
    if status != 200:
        raise SystemExit(f"GET {path.split('?')[0]} answered {status}: {errors(body)}")
    return body


def every(path):
    """All pages of a list."""
    found = []
    while path:
        body = get(path)
        found += body.get("data", [])
        path = body.get("links", {}).get("next", "").replace("https://api.appstoreconnect.apple.com", "")
    return found


def next_build_number():
    builds = every(f"/v1/builds?filter[app]={os.environ['APP_ID']}&fields[builds]=version&limit=200")
    return max((int(b["attributes"]["version"]) for b in builds if b["attributes"]["version"].isdigit()), default=0) + 1


if __name__ == "__main__":
    if sys.argv[1:] != ["next-build"]:
        raise SystemExit("asc.py next-build")
    print(next_build_number())
