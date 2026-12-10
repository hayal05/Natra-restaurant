#!/usr/bin/env python3
"""Regenerates tests/license_vectors.json (P4-02). Needs: pip install cryptography

TEST KEY ONLY. The seed below is a throwaway, public, fixed value so the output is
reproducible (Ed25519 signing is deterministic). It must NEVER be used for a real
license; the real signing key lives only on the owner's side (docs/LICENSE_FORMAT.md s.2).
Format: docs/LICENSE_FORMAT.md.
"""
import base64, hashlib, json, pathlib
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.hazmat.primitives import serialization

KID = "test-1"
MACHINE = "7K2M-9QXD-4TPA-H3WZ"
NOW = "2026-12-09T09:00:00Z"

def b64u(b: bytes) -> str:
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()

seed = hashlib.sha256(b"NATRA throwaway license TEST key - never use for real").digest()
priv = Ed25519PrivateKey.from_private_bytes(seed)
pub = priv.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)

def payload(**over) -> bytes:
    p = {"v": 1, "kid": KID, "id": "0192f3a4-7b1c-7d2e-9a3b-5c6d7e8f9a0b",
         "machine": MACHINE, "customer": "Natra Grill",
         "issued": "2026-12-01T08:30:00Z", "expires": "2027-12-01T23:59:59Z"}
    p.update(over)
    return json.dumps(p, separators=(",", ":"), ensure_ascii=False).encode("utf-8")

def sign(pl: bytes) -> str:
    return b64u(pl) + "." + b64u(priv.sign(pl))

valid_pl = payload()
valid = sign(valid_pl)

# tampered: payload changed after signing (expiry pushed out), signature kept as it was
tampered = b64u(payload(expires="2099-12-31T23:59:59Z")) + "." + valid.split(".")[1]

# expired: correctly signed, but `expires` is before NOW
expired = sign(payload(id="0192f3a4-7b1c-7d2e-9a3b-5c6d7e8f9a0c",
                       issued="2025-11-01T08:30:00Z", expires="2026-11-01T23:59:59Z"))

out = {
    "note": "TEST KEY ONLY. Never use this key for a real license.",
    "public_keys": {KID: b64u(pub)},
    "machine": MACHINE,
    "now": NOW,
    "vectors": [
        {"name": "valid", "key": valid, "expect": "valid"},
        {"name": "tampered", "key": tampered, "expect": "bad_signature"},
        {"name": "expired", "key": expired, "expect": "expired"},
    ],
}
path = pathlib.Path(__file__).resolve().parent.parent / "tests" / "license_vectors.json"
path.write_text(json.dumps(out, indent=2) + "\n", encoding="utf-8")
print("wrote", path)
