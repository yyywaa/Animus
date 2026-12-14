"""Pure-stdlib AES-128-CBC + PKCS#7 helpers for Chaoxing login.

No third-party dependencies: only the Python standard library ``base64``.
"""

import base64


def _gf_mul(a: int, b: int) -> int:
    result = 0
    while b:
        if b & 1:
            result ^= a
        high = a & 0x80
        a = (a << 1) & 0xFF
        if high:
            a ^= 0x1B
        b >>= 1
    return result


def _gf_inv(a: int) -> int:
    if a == 0:
        return 0
    result, base, exp = 1, a, 254
    while exp:
        if exp & 1:
            result = _gf_mul(result, base)
        base = _gf_mul(base, base)
        exp >>= 1
    return result


def _rotl8(value: int, shift: int) -> int:
    return ((value << shift) | (value >> (8 - shift))) & 0xFF


def _build_sbox() -> tuple[int, ...]:
    sbox = []
    for x in range(256):
        inv = _gf_inv(x)
        s = inv ^ _rotl8(inv, 1) ^ _rotl8(inv, 2) ^ _rotl8(inv, 3) ^ _rotl8(inv, 4) ^ 0x63
        sbox.append(s & 0xFF)
    return tuple(sbox)


_SBOX = _build_sbox()
_INV_SBOX = tuple(_SBOX.index(i) for i in range(256))


def _xtime(value: int) -> int:
    value <<= 1
    if value & 0x100:
        value = (value ^ 0x1B) & 0xFF
    return value


def _expand_key(key: bytes) -> list[bytes]:
    if len(key) != 16:
        raise ValueError("AES-128 requires a 16-byte key")
    words = [list(key[i : i + 4]) for i in range(0, 16, 4)]
    rcon = 1
    for i in range(4, 44):
        temp = list(words[i - 1])
        if i % 4 == 0:
            temp = temp[1:] + temp[:1]
            temp = [_SBOX[b] for b in temp]
            temp[0] ^= rcon
            rcon = _xtime(rcon)
        words.append([words[i - 4][j] ^ temp[j] for j in range(4)])
    return [
        bytes(words[4 * r] + words[4 * r + 1] + words[4 * r + 2] + words[4 * r + 3])
        for r in range(11)
    ]


def _sub_bytes(state: list[int]) -> list[int]:
    return [_SBOX[b] for b in state]


def _inv_sub_bytes(state: list[int]) -> list[int]:
    return [_INV_SBOX[b] for b in state]


def _shift_rows(state: list[int]) -> list[int]:
    out = [0] * 16
    for r in range(4):
        for c in range(4):
            out[4 * c + r] = state[4 * ((c + r) % 4) + r]
    return out


def _inv_shift_rows(state: list[int]) -> list[int]:
    out = [0] * 16
    for r in range(4):
        for c in range(4):
            out[4 * c + r] = state[4 * ((c - r) % 4) + r]
    return out


def _mix_columns(state: list[int]) -> list[int]:
    out = [0] * 16
    for c in range(4):
        i = 4 * c
        a0, a1, a2, a3 = state[i : i + 4]
        out[i] = _gf_mul(a0, 2) ^ _gf_mul(a1, 3) ^ a2 ^ a3
        out[i + 1] = a0 ^ _gf_mul(a1, 2) ^ _gf_mul(a2, 3) ^ a3
        out[i + 2] = a0 ^ a1 ^ _gf_mul(a2, 2) ^ _gf_mul(a3, 3)
        out[i + 3] = _gf_mul(a0, 3) ^ a1 ^ a2 ^ _gf_mul(a3, 2)
    return out


def _inv_mix_columns(state: list[int]) -> list[int]:
    out = [0] * 16
    for c in range(4):
        i = 4 * c
        a0, a1, a2, a3 = state[i : i + 4]
        out[i] = _gf_mul(a0, 14) ^ _gf_mul(a1, 11) ^ _gf_mul(a2, 13) ^ _gf_mul(a3, 9)
        out[i + 1] = _gf_mul(a0, 9) ^ _gf_mul(a1, 14) ^ _gf_mul(a2, 11) ^ _gf_mul(a3, 13)
        out[i + 2] = _gf_mul(a0, 13) ^ _gf_mul(a1, 9) ^ _gf_mul(a2, 14) ^ _gf_mul(a3, 11)
        out[i + 3] = _gf_mul(a0, 11) ^ _gf_mul(a1, 13) ^ _gf_mul(a2, 9) ^ _gf_mul(a3, 14)
    return out


def _add_round_key(state: list[int], round_key: bytes) -> list[int]:
    return [a ^ b for a, b in zip(state, round_key)]


def _encrypt_block(block: bytes, round_keys: list[bytes]) -> bytes:
    if len(block) != 16:
        raise ValueError("AES block must be 16 bytes")
    state = _add_round_key(list(block), round_keys[0])
    for r in range(1, 10):
        state = _add_round_key(_mix_columns(_shift_rows(_sub_bytes(state))), round_keys[r])
    state = _add_round_key(_shift_rows(_sub_bytes(state)), round_keys[10])
    return bytes(state)


def _decrypt_block(block: bytes, round_keys: list[bytes]) -> bytes:
    if len(block) != 16:
        raise ValueError("AES block must be 16 bytes")
    state = _add_round_key(list(block), round_keys[10])
    for r in range(9, 0, -1):
        state = _inv_shift_rows(state)
        state = _inv_sub_bytes(state)
        state = _add_round_key(state, round_keys[r])
        state = _inv_mix_columns(state)
    state = _inv_shift_rows(state)
    state = _inv_sub_bytes(state)
    state = _add_round_key(state, round_keys[0])
    return bytes(state)


def aes_cbc_encrypt(data: bytes, key: bytes, iv: bytes) -> bytes:
    """Encrypt raw (already padded) bytes with AES-128-CBC."""
    if len(iv) != 16:
        raise ValueError("AES-CBC requires a 16-byte IV")
    if not data or len(data) % 16 != 0:
        raise ValueError("AES-CBC data must be a non-empty multiple of 16 bytes")
    round_keys = _expand_key(key)
    previous = iv
    out = bytearray()
    for offset in range(0, len(data), 16):
        block = bytes(a ^ b for a, b in zip(data[offset : offset + 16], previous))
        encrypted = _encrypt_block(block, round_keys)
        out.extend(encrypted)
        previous = encrypted
    return bytes(out)


def aes_cbc_decrypt(data: bytes, key: bytes, iv: bytes) -> bytes:
    """Decrypt raw (still padded) bytes with AES-128-CBC."""
    if len(iv) != 16:
        raise ValueError("AES-CBC requires a 16-byte IV")
    if not data or len(data) % 16 != 0:
        raise ValueError("AES-CBC data must be a non-empty multiple of 16 bytes")
    round_keys = _expand_key(key)
    previous = iv
    out = bytearray()
    for offset in range(0, len(data), 16):
        block = data[offset : offset + 16]
        decrypted = _decrypt_block(block, round_keys)
        out.extend(a ^ b for a, b in zip(decrypted, previous))
        previous = block
    return bytes(out)


def aes_cbc_encrypt_b64(plaintext: str, key: bytes, iv: bytes) -> str:
    raw = plaintext.encode("utf-8")
    pad_len = 16 - (len(raw) % 16)
    padded = raw + bytes([pad_len]) * pad_len
    return base64.b64encode(aes_cbc_encrypt(padded, key, iv)).decode("ascii")


def aes_cbc_decrypt_b64(b64_text: str, key: bytes, iv: bytes) -> str:
    try:
        raw = base64.b64decode(b64_text, validate=True)
    except Exception as exc:
        raise ValueError("Invalid base64 ciphertext") from exc
    if not raw or len(raw) % 16 != 0:
        raise ValueError("Invalid AES-CBC ciphertext length")
    plain = aes_cbc_decrypt(raw, key, iv)
    pad_len = plain[-1]
    if pad_len < 1 or pad_len > 16 or plain[-pad_len:] != bytes([pad_len]) * pad_len:
        raise ValueError("Invalid PKCS#7 padding")
    try:
        return plain[:-pad_len].decode("utf-8")
    except UnicodeDecodeError as exc:
        raise ValueError("Invalid UTF-8 plaintext") from exc
