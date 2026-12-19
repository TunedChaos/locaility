# src/locaility/node_transport.py
"""Transport security for node traffic (issue #5): HMAC-SHA256 request signing,
replay protection, and node URL transport validation. Python stdlib only.
Exact parity with gateway/src/node_transport.rs."""

import collections
import hashlib
import hmac
import ipaddress
import os
import secrets
import threading
import time
from typing import Dict, List, Optional, Tuple

# Header carrying the request timestamp (Unix seconds, decimal string).
HEADER_TIMESTAMP = "X-Locaility-Timestamp"
# Header carrying the unique per-request nonce (32 lowercase hex chars).
HEADER_NONCE = "X-Locaility-Nonce"
# Header carrying the signature: "v1=<64-char lowercase hex>".
HEADER_SIGNATURE = "X-Locaility-Signature"
# Maximum allowed clock skew between coordinator and worker, in seconds.
DEFAULT_MAX_SKEW_S = 300
# Replay cache bound: oldest entries are evicted beyond this many nonces.
MAX_REPLAY_ENTRIES = 10000
# Signature scheme prefix.
SIGNATURE_PREFIX = "v1="
# Nonce length bounds (chars).
NONCE_MAX_LEN = 128


def now_unix_s() -> int:
    """Current Unix time in seconds."""
    return int(time.time())


def parse_tokens(raw: str) -> List[str]:
    """Split a comma-separated token list, trimming and dropping empties."""
    return [t.strip() for t in raw.split(",") if t.strip()]


def sha256_hex(data: bytes) -> str:
    """SHA-256 of `data` as 64 lowercase hex chars."""
    return hashlib.sha256(data).hexdigest()


def hmac_sha256(key: bytes, msg: bytes) -> bytes:
    """HMAC-SHA256 of `msg` under `key` (RFC 2104)."""
    return hmac.new(key, msg, hashlib.sha256).digest()


def canonical_request(
    method: str, path_and_query: str, timestamp: str, nonce: str, body: bytes
) -> str:
    """The canonical request string that gets signed:
    "METHOD\\npath?query\\ntimestamp\\nnonce\\nsha256_hex(body)"."""
    return "%s\n%s\n%s\n%s\n%s" % (
        method.upper(),
        path_and_query,
        timestamp,
        nonce,
        sha256_hex(body),
    )


def url_path_and_query(url: str) -> str:
    """Extract "path?query" (fragment stripped) from an absolute URL for
    canonicalization. A URL with no path canonicalizes to "/"."""
    rest = url.split("://", 1)[1] if "://" in url else url
    start = rest.find("/")
    pq = rest[start:] if start != -1 else ""
    hash_at = pq.find("#")
    if hash_at != -1:
        pq = pq[:hash_at]
    return pq if pq else "/"


def generate_nonce() -> str:
    """A 32-char lowercase hex nonce from the OS CSPRNG."""
    return secrets.token_hex(16)


def signed_request_headers(
    method: str, url: str, body: bytes, key: str
) -> List[Tuple[str, str]]:
    """Build the three signature headers for an outgoing request, signed with
    `key` (the first non-empty signing key). Never logs the key or signature."""
    timestamp = str(now_unix_s())
    nonce = generate_nonce()
    path_and_query = url_path_and_query(url)
    canonical = canonical_request(method, path_and_query, timestamp, nonce, body)
    sig = hmac_sha256(key.encode("utf-8"), canonical.encode("utf-8")).hex()
    return [
        (HEADER_TIMESTAMP, timestamp),
        (HEADER_NONCE, nonce),
        (HEADER_SIGNATURE, SIGNATURE_PREFIX + sig),
    ]


def coordinator_headers(
    token_env: str,
    signing_key_env: Optional[str],
    method: str,
    url: str,
    body: bytes,
) -> List[Tuple[str, str]]:
    """Full header set for a coordinator request to a node: the bearer header
    (first token of `token_env`) plus signature headers signed with the first
    key of `signing_key_env`, falling back to `token_env` when unset. When no
    key is available (open loopback setups) only the bearer header is sent."""
    out: List[Tuple[str, str]] = []
    tokens = parse_tokens(os.environ.get(token_env, ""))
    if tokens:
        out.append(("Authorization", "Bearer " + tokens[0]))
    key_env = (signing_key_env or "").strip() or token_env
    keys = parse_tokens(os.environ.get(key_env, ""))
    if keys:
        out.extend(signed_request_headers(method, url, body, keys[0]))
    return out


def header_get(headers, name: str) -> Optional[str]:
    """Case-insensitive header lookup across mappings (dict or
    email.message.Message). Returns the first matching value or None."""
    lowered = name.lower()
    try:
        keys = list(headers.keys())
    except AttributeError:
        return None
    for key in keys:
        if str(key).lower() == lowered:
            value = headers[key]
            if isinstance(value, list):
                return value[0] if value else None
            return value
    return None


def has_any_signature_header(headers) -> bool:
    """True when ANY of the three signature headers is present. Used by workers
    to decide whether a request carries (partial) signature material."""
    return any(
        header_get(headers, name) is not None
        for name in (HEADER_TIMESTAMP, HEADER_NONCE, HEADER_SIGNATURE)
    )


class ReplayCache:
    """Bounded replay cache of seen (nonce, timestamp) pairs, thread-safe.
    Entries whose timestamp falls outside the skew window are pruned on every
    check; when the cache is full the oldest entry is evicted. deque keeps
    insertion order so eviction is O(1)."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._entries: collections.deque = collections.deque()

    def check_and_record(
        self, nonce: str, ts: int, now: int, max_skew_s: int
    ) -> Optional[str]:
        """Check-and-record: None when the nonce is fresh, "replayed nonce"
        when it was seen within the skew window."""
        with self._lock:
            self._entries = collections.deque(
                (n, t) for (n, t) in self._entries if abs(now - t) <= max_skew_s
            )
            for n, _ in self._entries:
                if n == nonce:
                    return "replayed nonce"
            if len(self._entries) >= MAX_REPLAY_ENTRIES:
                self._entries.popleft()
            self._entries.append((nonce, ts))
            return None

    def __len__(self) -> int:
        with self._lock:
            return len(self._entries)


def verify_request_signature(
    method: str,
    path_and_query: str,
    body: bytes,
    headers,
    keys: List[str],
    max_skew_s: int,
    now: int,
    cache: ReplayCache,
) -> Optional[str]:
    """Verify an incoming coordinator request signature. `keys` holds the
    parsed comma-separated signing keys (rotation: any key may have signed).
    Checks, in order: all three headers present, nonce bounds, timestamp skew,
    HMAC match against ANY key (constant time, no short-circuit), then records
    the nonce in `cache`. Returns None on success or a safe error string that
    never contains keys or signature values."""
    timestamp = header_get(headers, HEADER_TIMESTAMP)
    nonce = header_get(headers, HEADER_NONCE)
    signature = header_get(headers, HEADER_SIGNATURE)
    if timestamp is None or nonce is None or signature is None:
        return "missing signature headers"
    if not nonce or len(nonce) > NONCE_MAX_LEN:
        return "invalid nonce"
    try:
        ts = int(timestamp)
    except (TypeError, ValueError):
        return "stale or future timestamp"
    if abs(now - ts) > max_skew_s:
        return "stale or future timestamp"
    if not signature.startswith(SIGNATURE_PREFIX):
        return "invalid signature"
    hex_part = signature[len(SIGNATURE_PREFIX):]
    canonical = canonical_request(method, path_and_query, timestamp, nonce, body)
    ok = False
    for key in keys:
        want = hmac_sha256(key.encode("utf-8"), canonical.encode("utf-8")).hex()
        # compare_digest on every key; no short-circuit on mismatch.
        ok = hmac.compare_digest(hex_part, want) or ok
    if not ok:
        return "invalid signature"
    return cache.check_and_record(nonce, ts, now, max_skew_s)


def _host_of(url: str) -> str:
    """Extract the bare host from a URL authority (userinfo, port, and
    brackets stripped)."""
    rest = url.split("://", 1)[1] if "://" in url else url
    authority = rest.split("/", 1)[0].split("?", 1)[0].split("#", 1)[0]
    hostport = authority.rsplit("@", 1)[-1]
    if hostport.startswith("["):
        end = hostport.find("]")
        return hostport[1:end] if end != -1 else hostport
    return hostport.split(":", 1)[0]


def _is_loopback_host(host: str) -> bool:
    """True for loopback IPs (127.0.0.0/8, ::1) and localhost, matching
    node.rs is_loopback_host (IpAddr::is_loopback)."""
    trimmed = host.strip().strip("[]")
    if trimmed.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(trimmed).is_loopback
    except ValueError:
        return False


def validate_node_transport_url(url: str, allow_plaintext: bool) -> Optional[str]:
    """Validate a node URL's transport: https:// is always allowed; http://
    only on loopback hosts or when `allow_plaintext` is set; any other scheme
    is rejected. Returns None when allowed or a safe error message."""
    if "://" not in url:
        return "node url '%s' is missing a scheme" % url
    scheme = url.split("://", 1)[0].lower()
    host = _host_of(url)
    if scheme == "https":
        return None
    if scheme == "http":
        if _is_loopback_host(host) or allow_plaintext:
            return None
        return (
            "node url '%s' uses plaintext http on non-loopback host '%s'; "
            "set allow_plaintext=True to opt in or use an https url" % (url, host)
        )
    return "node url '%s' has unsupported scheme '%s' (expected http or https)" % (
        url,
        scheme,
    )


def default_require_signed(
    host: str, allow_insecure_lan: bool, allow_unsigned: bool, has_keys: bool
) -> bool:
    """Default for a worker's --require-signed: on when binding a non-loopback
    host without --allow-insecure-lan, --allow-unsigned was not passed, and
    signing keys are configured."""
    return (
        not _is_loopback_host(host)
        and not allow_insecure_lan
        and not allow_unsigned
        and has_keys
    )


def signing_keys_for(env_value: Optional[str], fallback: str) -> List[str]:
    """Resolve the worker's signing key list: the env var named by
    --signing-key-env when set and non-empty, else the bearer token env."""
    raw = (env_value or "").strip() if env_value else ""
    if not raw:
        raw = fallback
    return parse_tokens(os.environ.get(raw, ""))


def config_snapshot() -> Dict[str, object]:
    """Small helper for tests/diagnostics: the public constants."""
    return {
        "header_timestamp": HEADER_TIMESTAMP,
        "header_nonce": HEADER_NONCE,
        "header_signature": HEADER_SIGNATURE,
        "default_max_skew_s": DEFAULT_MAX_SKEW_S,
        "max_replay_entries": MAX_REPLAY_ENTRIES,
        "signature_prefix": SIGNATURE_PREFIX,
    }