# NATRA activation key format (version 1)

One spec for the app (`license/` module, P4-04) and the website (signing endpoint, W-xx). Both must
agree to the byte; `tests/license_vectors.json` (P4-02) is the proof that they do. Background and
reasons: `docs/OFFLINE_SYNC_PLAN.md` sections 14 and 15.

Status: written in P4-01, **for the owner to review** before the vectors and the verifier are built on it.

## 1. What a key is

One line of text:

```
<payload>.<signature>
```

- `<payload>` = base64url of the **payload bytes** (section 3).
- `<signature>` = base64url of the 64-byte Ed25519 signature **over exactly those payload bytes**.
- base64url = RFC 4648 section 5 alphabet (`A-Z a-z 0-9 - _`), **no `=` padding**. Padding, `+`, `/` and any other
  character make the key malformed.
- There is exactly one `.`; the parts cannot contain it.
- Nothing else is part of the key: no prefix, no checksum, no line breaks. (A key is long, about 300 to 500 characters,
  so a screen may wrap it. When a person pastes or imports one, the app first **removes every ASCII whitespace
  character** and then treats the rest as the key. The stored and signed forms never contain whitespace.)
- Size limits, checked before any decoding: whole key at most **4096** characters, payload at most **2048** bytes.

Why this shape: the signature covers the exact bytes that were encoded, so nobody has to agree on how to
re-serialize JSON (key order, spaces, number formats). The verifier never re-encodes anything: it verifies the
bytes it decoded.

## 2. Algorithm

- **Ed25519** (RFC 8032), pure Ed25519, no pre-hash, no context.
- The verifier uses **strict** verification (rejects non-canonical signatures and small-order keys; in
  `ed25519-dalek` that is `verify_strict`).
- A public key is 32 bytes. The app embeds public keys in a table `kid -> key` (P4-05). The private key exists only
  on the owner's side and is never in the repository, the zip, CI, or the app.

## 3. Payload

The payload bytes are one **UTF-8 JSON object**, no BOM. Fields (all names lowercase):

| Field | Type | Required | Meaning |
|---|---|---|---|
| `v` | integer | yes | Format version. Always `1` in this spec. |
| `kid` | string | yes | Id of the signing key, 1 to 32 characters of `a-z 0-9 - _`. Selects the public key in the app. |
| `id` | string | yes | License id: a UUID, lowercase, hyphenated. The same value as `licensing.licenses.license_id` on the cloud side; also what the online status check asks about. |
| `machine` | string | yes | The machine code of the one device the key is for, in its canonical form (section 5). |
| `customer` | string | yes | Customer / restaurant name, 1 to 200 characters after trimming, no control characters. Shown in the app. |
| `issued` | string | yes | When the key was signed, UTC: `YYYY-MM-DDTHH:MM:SSZ` (RFC 3339, whole seconds, the `Z` is mandatory). |
| `expires` | string | no | Last moment the key is valid, same format. **Absent means perpetual.** `null` is not allowed: leave the field out. Must be later than `issued`. |
| `features` | array of strings | no | Reserved for later (optional feature flags). Version 1 apps ignore it. |

Rules:

- A field of the wrong type, a missing required field, a malformed value, or a **duplicate field name** makes the
  payload invalid. (Duplicates matter: two JSON parsers can disagree about which one wins.)
- **Unknown fields are ignored** (they are signed, so they cannot be added by an attacker; they let a later
  version 1.x add information without breaking installed apps). A change that an old app must not accept in silence
  gets a new `v`.
- Example (illustration only, not a real key):

```json
{"v":1,"kid":"k1","id":"0192f3a4-7b1c-7d2e-9a3b-5c6d7e8f9a0b","machine":"7K2M-9QXD-4TPA-H3WZ","customer":"Natra Grill","issued":"2026-12-09T08:30:00Z","expires":"2027-12-09T23:59:59Z"}
```

## 4. How the app verifies a key (order matters)

The key is **untrusted input** until step 4 has passed. Each step has a stable error code the screen turns into
a plain sentence (P4-18).

1. **Shape.** Strip whitespace; size limits; exactly one `.`; both parts decode as unpadded base64url; the
   signature is exactly 64 bytes. Failure: `malformed`.
2. **Find the key.** The signing key id is inside the payload, so read **only `kid`** from the payload bytes
   (bounded parser, nothing else used). Not a string in the allowed form: `malformed`. Not in the app's
   public-key table: `unknown_kid`.
3. **Version.** `v` must be `1`: otherwise `unsupported_version` (checked after step 4 for the same reason, but a
   payload whose `v` cannot be read at all is `malformed`).
4. **Signature.** Strict Ed25519 verification of the signature over the exact payload bytes with the key from
   step 2. Failure: `bad_signature`. **Nothing from the payload is believed before this passes.**
5. **Fields.** Parse and validate every field as in section 3. Failure: `invalid_field`.
6. **Machine** (P4-08). `machine` equals this computer's canonical machine code (section 5). Failure: `wrong_machine`.
7. **Expiry** (P4-09). If `expires` is present, the current time must not be later than it. Failure: `expired`.
8. **Clock** (P4-11). The current time must not be earlier than the latest time this app has ever seen (stored
   in the app data in `last_seen.dat`, itself protected by a machine-bound check value). A step back of up to
   5 minutes is tolerated (and not recorded) so a time-sync correction does not lock an honest computer; the
   stored time never goes down. Failure: `clock_rolled_back`.

A key is valid only if all steps pass. Steps 1 to 5 depend only on the key and the embedded public keys, so the
website can run exactly the same check on its own output before showing a key to the customer.

The verification is repeated at startup and at other points of the app (P4-12, P4-13); the stored copy of the key
(`app_data/license.dat`, P4-10) is the text of the key and nothing else. Editing the SQLite database or that file
cannot make a key valid: only a key whose signature checks can.

## 5. Machine code

The machine code is what the customer sends to get a key. It is derived from the computer's hardware id and an app
salt (P4-06) and shown in groups of four characters separated by `-` (as in the example above). The format is
fixed by P4-06/P4-07; this spec only needs two properties:

- **Canonical form**, the one stored in `machine` and compared in step 6: ASCII uppercase letters and digits, groups
  separated by single `-`, nothing else, 8 to 128 characters in total. (The same floor as the CHECK on
  `licensing.licenses.machine_code`; the website validates the exact format strictly.)
- What a person types is normalized before comparing: trim, uppercase, treat spaces and `-` between groups as the
  same. The comparison is exact on the canonical form, never "contains" or "starts with".

Tightening the exact format in P4-06 does not change `v`: it only decides which `machine` values exist.

## 6. Key ids and rotation

- Each signing key has a `kid` (`k1` for the first). The app ships a table of the public keys it trusts; a
  release may add a new `kid` and later drop an old one.
- To rotate: add the new public key in a release, start signing with the new `kid`, keep accepting the old one
  until every customer has a key signed with the new one, then drop it in a later release.
- If a private key leaks, the recovery is a release that no longer contains its public key (plan section 14); keys
  signed with it stop verifying after the update, and the customers get new ones.

## 7. Not part of the key

- **Revocation and renewal** live online (`licensing.licenses`, checked during sync): the key itself never changes
  after it is signed. A renewal is a new key for the same machine with a later `expires`.
- **How the app learns of a revocation (P4-32).** After a clean sync cycle, at most once an hour, the app calls
  `license_status(<its license id>)` (`postgres/025`). Only the answer `revoked` (with `revoked = true`) changes
  anything: the app locks with the code `revoked` and writes the id to `license.revoked` in the app data folder, so
  a restart, a re-login and pasting the same key again all stay refused. A NEW key has a new license id and
  unlocks. `active`, `expired`, `unknown`, a network error, an old database or an answer that does not add up do
  nothing (offline-first: silence never locks). The marker is advisory like the whole check: it can only take
  access away, never grant it, and a device that never syncs keeps working until its own key expires.
- **Payment, contact details, request ids** are the website's business and never enter the payload.
- The app must not need the internet to accept a valid key.

## 8. Test vectors (P4-02)

`tests/license_vectors.json` holds keys signed with a **throwaway test key** (never a real one) and what each must
produce, so the app tests and the website tests check the same data:

```json
{
  "note": "TEST KEY ONLY. Never use this key for a real license.",
  "public_keys": { "test-1": "<base64url of the 32-byte public key>" },
  "machine": "<canonical machine code the valid vectors are bound to>",
  "now": "2026-12-09T09:00:00Z",
  "vectors": [
    { "name": "valid", "key": "<payload>.<signature>", "expect": "valid" },
    { "name": "tampered", "key": "...", "expect": "bad_signature" },
    { "name": "expired", "key": "...", "expect": "expired" }
  ]
}
```

`expect` is `valid` or one of the error codes: `malformed`, `unknown_kid`, `unsupported_version`, `bad_signature`,
`invalid_field`, `wrong_machine`, `expired`, `clock_rolled_back`. `now` is the fixed time the check runs at, so the
vectors never expire.

## 9. Open points for the owner

1. **Expiry policy (decision D1).** The format supports both: leave `expires` out for a perpetual key, or set it for
   yearly renewal. Nothing in the app is built on one choice yet beyond step 7.
2. **Time format.** UTC strings with a mandatory `Z`, whole seconds (chosen because the website stores
   `timestamptz` and the app needs no time-zone logic). Say if you prefer Unix seconds.
3. **`features`.** Reserved and ignored; confirm you want it kept, or removed from the spec.
5. **Clock record and tolerance (P4-11).** The 5-minute tolerance in step 8 is an addition to the first draft of
   this spec (which had none); confirm or change it. The record only stops casual clock changes: deleting
   `last_seen.dat` looks like a first run, and the check value is not secret (it is in the binary). Online
   revocation and renewal (section 7) are the stronger control.
6. **No expiry grace period (P4-09).** The plan (section 14) mentioned a short offline grace period; the spec and
   the code have none (`expires` is the last valid second). Say if you want one.
4. **Whitespace removal on paste** (section 1) is deliberate, so a key copied from an email or a wrapped screen still works.
