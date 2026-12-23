#!/usr/bin/env python3
"""Independent vector of the LAN pairing protocol v2 (ADR 0006, P226).

Run: python3 -I project/vetores/pairing_v2.py

Stdlib only. It prints the transcript, the four session keys, the five MACs and the v1 proof that the host only recognises, for
fixed inputs. The values are pinned in `crates/warden-sync/tests/pairing_v2.rs` and `crates/warden-sync/src/pairing/protocol.rs`;
CI does not run this script. SPAKE2 itself is not reproduced here: the input is a made-up SPAKE2 key.
"""

import hashlib
import hmac
import struct

SPAKE_KEY = bytes(range(32))
PAKE_A = bytes([0x41]) + bytes([0x11]) * 32
PAKE_B = bytes([0x42]) + bytes([0x22]) * 32
JOINER_ECIES_PUB = "04abcdef"
PAYLOAD = b"payload"
CODE = "ABCD2345"


def lp(data):
    return struct.pack(">I", len(data)) + data


def hkdf(ikm, salt, info, length=32):
    prk = hmac.new(salt, ikm, hashlib.sha256).digest()
    okm, block, counter = b"", b"", 1
    while len(okm) < length:
        block = hmac.new(prk, block + info + bytes([counter]), hashlib.sha256).digest()
        okm += block
        counter += 1
    return okm[:length]


def mac(key, data):
    return hmac.new(key, data, hashlib.sha256).hexdigest()


transcript = b"".join(lp(f) for f in [b"warden-pairing-v2", bytes([2]), PAKE_A, PAKE_B, JOINER_ECIES_PUB.encode()])
keys = {name: hkdf(SPAKE_KEY, b"Warden Pairing v2", name.encode()) for name in ["host-confirm", "joiner-confirm", "key-material", "ack"]}

print("transcript", transcript.hex())
for name, key in keys.items():
    print("key", name, key.hex())
print("host_confirm", mac(keys["host-confirm"], transcript))
print("joiner_confirm", mac(keys["joiner-confirm"], transcript))
print("key_material_mac", mac(keys["key-material"], lp(transcript) + lp(PAYLOAD)))
print("ack_mac", mac(keys["ack"], transcript))

v1_key = hkdf(CODE.encode(), b"Warden Pairing", b"pairing-auth-v1")
print("v1_proof", CODE, mac(v1_key, b"warden-pairing-hello"))
