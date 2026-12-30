# SPDX-License-Identifier: GPL-3.0-or-later WITH AdditionRef-KalaReach-Plugin-Exception
"""setup-apple.py <folder>: makes sure that the bundle ids, their capabilities and the App Store profiles
exist, and writes their profiles into the folder. Safe to run again.

Keychain sharing needs no capability. Time Sensitive Notifications is not a capability that the App Store
Connect API accepts: switch it on once for to.kala.reach (Certificates, Identifiers & Profiles), or let
Xcode's automatic signing do it.
"""
import base64
import hashlib
import os
import re
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import asc  # noqa: E402

BUNDLES = [
    ("to.kala.reach", "KalaReach", ["PUSH_NOTIFICATIONS", "ASSOCIATED_DOMAINS"], "KalaReach App Store", "app"),
    ("to.kala.reach.push", "KalaReach push service", [], "KalaReach Push App Store", "push"),
    ("to.kala.reach.card", "KalaReach notification card", [], "KalaReach Card App Store", "card"),
]


def bundle_id(identifier, name):
    for found in asc.every(f"/v1/bundleIds?filter[identifier]={identifier}&limit=200"):
        if found["attributes"]["identifier"] == identifier:
            return found["id"]
    status, body = asc.call("POST", "/v1/bundleIds", {"data": {"type": "bundleIds", "attributes": {
        "identifier": identifier, "name": name, "platform": "IOS"}}})
    if status != 201:
        raise SystemExit(f"could not register {identifier}: {status} {asc.errors(body)}")
    print("registered", identifier)
    return body["data"]["id"]


def capabilities(bundle, wanted):
    have = {c["attributes"]["capabilityType"] for c in asc.every(f"/v1/bundleIds/{bundle}/bundleIdCapabilities")}
    for kind in [k for k in wanted if k not in have]:
        status, body = asc.call("POST", "/v1/bundleIdCapabilities", {"data": {
            "type": "bundleIdCapabilities", "attributes": {"capabilityType": kind},
            "relationships": {"bundleId": {"data": {"type": "bundleIds", "id": bundle}}}}})
        if status != 201:
            raise SystemExit(f"capability {kind} was not added: {status} {asc.errors(body)}")
        print("added capability", kind)


def certificate():
    """The distribution certificate whose private key is in the signing keychain."""
    listing = subprocess.run(["security", "find-identity", "-v", "-p", "codesigning", os.environ["KEYCHAIN"]],
                             capture_output=True, text=True, check=True).stdout
    pattern = r'([0-9A-F]{40}) "Apple Distribution:[^"]*\(' + os.environ["KR_TEAM"] + r'\)"'
    ours = {found.lower() for found in re.findall(pattern, listing)}
    for found in asc.every("/v1/certificates?filter[certificateType]=DISTRIBUTION&limit=50"):
        if hashlib.sha1(base64.b64decode(found["attributes"]["certificateContent"])).hexdigest() in ours:
            return found["id"]
    raise SystemExit("no distribution certificate of the account matches the signing keychain")


def profile(name, bundle, cert):
    """The App Store profile of this name, made again if it is no longer good."""
    for found in asc.every(f"/v1/profiles?filter[name]={name.replace(' ', '%20')}&limit=200"):
        if found["attributes"]["name"] != name:
            continue
        certs = [c["id"] for c in asc.every(f"/v1/profiles/{found['id']}/certificates")]
        of = asc.get(f"/v1/profiles/{found['id']}/bundleId")["data"]["id"]
        if of != bundle or found["attributes"]["profileType"] != "IOS_APP_STORE":
            raise SystemExit(f"a profile named {name} is for something else")
        if found["attributes"]["profileState"] == "ACTIVE" and cert in certs:
            return found["attributes"]
        status, _ = asc.call("DELETE", f"/v1/profiles/{found['id']}")
        print(f"removed the stale profile {name}: {status}")
    status, body = asc.call("POST", "/v1/profiles", {"data": {
        "type": "profiles", "attributes": {"name": name, "profileType": "IOS_APP_STORE"},
        "relationships": {"bundleId": {"data": {"type": "bundleIds", "id": bundle}},
                          "certificates": {"data": [{"type": "certificates", "id": cert}]}}}})
    if status != 201:
        raise SystemExit(f"could not make the profile {name}: {status} {asc.errors(body)}")
    print("made the profile", name)
    return body["data"]["attributes"]


def main(folder):
    os.makedirs(folder, exist_ok=True)
    cert = certificate()
    for identifier, name, wanted, profile_name, file in BUNDLES:
        bundle = bundle_id(identifier, name)
        capabilities(bundle, wanted)
        attributes = profile(profile_name, bundle, cert)
        with open(os.path.join(folder, file + ".mobileprovision"), "wb") as f:
            f.write(base64.b64decode(attributes["profileContent"]))
        print(f"{identifier}: profile '{profile_name}' {attributes['profileState']} until "
              f"{attributes['expirationDate'][:10]}")


if __name__ == "__main__":
    main(sys.argv[1])
