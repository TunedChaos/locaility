# src/locaility/http_security.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Localhost hardening (issue #53): a strict Host header allowlist, CSRF
checks for mutating requests and dashboard WebSocket upgrades, JSON
Content-Type enforcement, and webhook target/environment validation.

Threat model: the gateway is a localhost service, but a browser on the
same machine can still reach it through DNS rebinding (a hostname the
victim visits resolves to 127.0.0.1) or a cross-site page. The Host
allowlist rejects rebound hostnames; the Origin/Sec-Fetch-Site checks
reject cross-site requests; the JSON Content-Type rule blocks simple
form-encoded CSRF. Non-browser clients (curl, urllib, Node) send Host and
no Origin, so they are unaffected.

Mirrors gateway/src/http_security.rs."""

import ipaddress
import re
import urllib.parse

RUNTIME_WEBHOOK_ENV_PREFIX = "LOCAILITY_WEBHOOK_"
_RUNTIME_WEBHOOK_ENV_RE = re.compile(r"^LOCAILITY_WEBHOOK_[A-Z0-9_]+$")

#: Bind addresses that listen on every interface.
WILDCARD_BINDS = ("0.0.0.0", "::", "*")

#: Methods that run the CSRF gauntlet (plus WebSocket upgrades, which use GET).
MUTATING_METHODS = ("POST", "PUT", "PATCH", "DELETE")

#: Methods whose bodies must be JSON when a Content-Type is present.
JSON_BODY_METHODS = ("POST", "PUT", "PATCH")


class SecurityRejection(Exception):
    """A request rejected by the security gauntlet. Carries the HTTP status,
    error code, and message the handler should send back."""

    def __init__(self, status: int, code: str, message: str):
        super().__init__(message)
        self.status = status
        self.code = code
        self.message = message


# ---------------------------------------------------------------------------
# Host allowlist
# ---------------------------------------------------------------------------


def is_loopback_host(host) -> bool:
    """True when a host string is a loopback address: "localhost" (any case)
    or any IP literal in the loopback range (127.0.0.0/8, ::1)."""
    host = str(host).strip()
    if host.lower() == "localhost":
        return True
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return False


def is_wildcard_bind(bind_host) -> bool:
    """True when the bind address listens on every interface."""
    return str(bind_host).strip() in WILDCARD_BINDS


def _strip_ipv6_brackets(host: str) -> str:
    """Strip outer IPv6 brackets ([::1] -> ::1) for canonical comparisons."""
    if host.startswith("[") and host.endswith("]"):
        return host[1:-1]
    return host


def _normalize_host_entry(raw) -> str:
    """Normalize an allowlist or bind-host entry to bare lowercase host."""
    text = str(raw or "").strip()
    if not text:
        return ""
    parsed = parse_host_port(text)
    if parsed is not None and parsed[0]:
        return parsed[0]
    return _strip_ipv6_brackets(text).lower()


def host_allowed(host, bind_host, allowed_hosts) -> bool:
    """Whether a Host header value is allowed:
    - loopback names/addresses always pass;
    - the configured bind host passes when it is not a wildcard;
    - entries in allowed_hosts pass on exact case-insensitive match
      (no wildcards; wildcards would reintroduce rebinding via subdomains);
    - when bound to a wildcard address with an empty allowlist, only loopback
      and IP-literal Hosts pass."""
    host = _strip_ipv6_brackets(str(host).strip()).lower()
    if not host:
        return False
    if is_loopback_host(host):
        return True
    bind = _normalize_host_entry(bind_host)
    if not is_wildcard_bind(bind) and host == bind:
        return True
    if any(_normalize_host_entry(entry) == host
           for entry in allowed_hosts if _normalize_host_entry(entry)):
        return True
    if is_wildcard_bind(bind) and not allowed_hosts:
        try:
            ipaddress.ip_address(host)
            return True
        except ValueError:
            return False
    return False


def _parse_port(text: str):
    """Parse an explicit port; None when invalid, else the int in 0..65535."""
    try:
        port = int(text)
    except (TypeError, ValueError):
        return None
    if 0 <= port <= 65535:
        return port
    return None


def parse_host_port(raw):
    """Parse a Host header value into (host, explicit_port); None when
    malformed (userinfo, whitespace, stray colons, invalid port)."""
    raw = str(raw or "").strip()
    if not raw or "@" in raw or any(ch.isspace() or ord(ch) < 32 for ch in raw):
        return None
    if raw.startswith("["):
        end = raw.find("]")
        if end == -1:
            return None
        host = raw[1:end]
        try:
            ipaddress.IPv6Address(host)
        except ValueError:
            return None
        rest = raw[end + 1:]
        port = None
        if rest:
            if not rest.startswith(":") or not rest[1:]:
                return None
            port = _parse_port(rest[1:])
            if port is None:
                return None
        return (host.lower(), port)
    if raw.count(":") > 1:
        return None
    if ":" in raw:
        host, _, port_text = raw.partition(":")
        if not host or not port_text:
            return None
        port = _parse_port(port_text)
        if port is None:
            return None
        return (host.lower(), port)
    return (raw.lower(), None)


# ---------------------------------------------------------------------------
# CSRF: Sec-Fetch-Site, Origin, Content-Type
# ---------------------------------------------------------------------------


def _default_scheme_port(scheme: str):
    return 80 if scheme == "http" else (443 if scheme == "https" else None)


def parse_origin(raw):
    """Parse an Origin header value into (scheme, host, explicit_port). Only
    http/https origins are accepted; anything else (path, query, fragment,
    userinfo, whitespace, unknown scheme) is rejected as malformed."""
    raw = str(raw or "").strip()
    if not raw or any(ch.isspace() or ord(ch) < 32 for ch in raw):
        return None
    scheme, sep, rest = raw.partition("://")
    if not sep or scheme.lower() not in ("http", "https"):
        return None
    if not rest or any(ch in rest for ch in ("/", "?", "#", "@")):
        return None
    if rest.startswith("["):
        end = rest.find("]")
        if end == -1:
            return None
        host = rest[1:end]
        try:
            ipaddress.IPv6Address(host)
        except ValueError:
            return None
        after = rest[end + 1:]
        port = None
        if after:
            if not after.startswith(":") or not after[1:]:
                return None
            port = _parse_port(after[1:])
            if port is None:
                return None
        return (scheme.lower(), host.lower(), port)
    if rest.count(":") > 1:
        return None
    if ":" in rest:
        host, _, port_text = rest.partition(":")
        if not host or not port_text:
            return None
        port = _parse_port(port_text)
        if port is None:
            return None
        return (scheme.lower(), host.lower(), port)
    return (scheme.lower(), rest.lower(), None)


def _header_values(headers, name: str):
    """Return all header values for `name` (works on email.message.Message and dict)."""
    get_all = getattr(headers, "get_all", None)
    if callable(get_all):
        return list(get_all(name) or [])
    val = headers.get(name)
    return [val] if val is not None else []


def check_csrf(headers, host, host_port, allowed_hosts, bind_host) -> None:
    """CSRF defense for mutating requests and WebSocket upgrades:
    - Sec-Fetch-Site: cross-site (on any occurrence) is always rejected;
    - duplicate Origin headers are rejected;
    - a present Origin must be http/https, its host must pass the Host
      allowlist, and it must match the request Host and effective port;
    - an absent Origin is allowed (non-browser clients send none; browsers
      always send Origin on these requests, which is what catches CSRF).
    Raises SecurityRejection on rejection."""
    for site in _header_values(headers, "Sec-Fetch-Site"):
        if str(site).strip().lower() == "cross-site":
            raise SecurityRejection(403, "csrf_forbidden", "cross-site request rejected")
    origins = _header_values(headers, "Origin")
    if len(origins) > 1:
        raise SecurityRejection(403, "csrf_forbidden", "multiple Origin headers")
    if not origins:
        return  # non-browser clients send no Origin
    origin = str(origins[0]).strip()
    if not origin:
        raise SecurityRejection(403, "csrf_forbidden", "empty Origin header")
    parsed = parse_origin(origin)
    if parsed is None:
        raise SecurityRejection(403, "csrf_forbidden", "malformed Origin header")
    scheme, origin_host, origin_port = parsed
    if not host_allowed(origin_host, bind_host, allowed_hosts):
        raise SecurityRejection(403, "csrf_forbidden", "Origin host is not allowed")
    if origin_host != host:
        raise SecurityRejection(403, "csrf_forbidden", "Origin does not match Host")
    default_port = _default_scheme_port(scheme)
    if host_port is not None and origin_port is not None:
        if host_port == origin_port:
            return
    elif host_port is None and origin_port is None:
        return
    elif host_port is None and origin_port == default_port:
        return
    elif origin_port is None and host_port == default_port:
        return
    raise SecurityRejection(403, "csrf_forbidden", "Origin port does not match Host")


def check_content_type(headers) -> None:
    """Content-Type gate for JSON bodies: JSON only. An absent Content-Type
    is allowed only when the body is provably empty (no Content-Length or
    "0", no Transfer-Encoding). Raises SecurityRejection on rejection."""
    cts = _header_values(headers, "Content-Type")
    if len(cts) > 1:
        raise SecurityRejection(
            415, "unsupported_media_type", "multiple Content-Type headers")
    if not cts:
        length = headers.get("Content-Length")
        len_empty = length is None or str(length).strip() == "0"
        if len_empty and headers.get("Transfer-Encoding") is None:
            return
        raise SecurityRejection(
            415, "unsupported_media_type",
            "Content-Type is required when a request body is present")
    mime = str(cts[0]).split(";")[0].strip().lower()
    if not (mime == "application/json"
            or (mime.startswith("application/") and mime.endswith("+json"))):
        raise SecurityRejection(
            415, "unsupported_media_type",
            "request bodies must be JSON (Content-Type application/json)")


def is_mutating_or_upgrade(method, headers) -> bool:
    """True when this request must run the full CSRF + Content-Type gauntlet:
    mutating methods, and WebSocket upgrades (detected by the Upgrade header;
    upgrades always use GET, so this is checked first)."""
    upgrade = headers.get("Upgrade")
    if upgrade and upgrade.strip().lower() == "websocket":
        return True
    return method in MUTATING_METHODS


def enforce_security(headers, method, bind_host, allowed_hosts):
    """Shared enforcement: Host allowlist for every request, then CSRF and
    (for POST/PUT/PATCH) JSON Content-Type checks on mutating requests and
    WebSocket upgrades. Raises SecurityRejection; returns the parsed
    (host, host_port) when the request passes."""
    raws = headers.get_all("Host") or []
    if len(raws) != 1:
        raise SecurityRejection(
            403, "host_forbidden",
            "missing Host header" if not raws else "multiple Host headers")
    parsed = parse_host_port(raws[0])
    if parsed is None or not parsed[0]:
        raise SecurityRejection(403, "host_forbidden", "malformed Host header")
    host, host_port = parsed
    if not host_allowed(host, bind_host, allowed_hosts):
        raise SecurityRejection(
            403, "host_forbidden", "Host '%s' is not allowed" % host)
    if not is_mutating_or_upgrade(method, headers):
        return host, host_port
    check_csrf(headers, host, host_port, allowed_hosts, bind_host)
    if method in JSON_BODY_METHODS:
        check_content_type(headers)
    return host, host_port


# ---------------------------------------------------------------------------
# Webhook target and field validation (issue #53)
# ---------------------------------------------------------------------------


def url_host(url: str):
    """Extract the bare lowercase host from a URL authority (userinfo, port,
    and brackets stripped), mirroring node_transport's parsing; None when the
    url has no scheme."""
    if "://" not in url:
        return None
    rest = url.split("://", 1)[1]
    authority = rest.split("/", 1)[0].split("?", 1)[0].split("#", 1)[0]
    hostport = authority.rsplit("@", 1)[-1]
    if hostport.startswith("["):
        end = hostport.find("]")
        return hostport[1:end].lower() if end != -1 else hostport.lower()
    return hostport.split(":", 1)[0].lower()


def host_matches_entry(host: str, entry) -> bool:
    """True when host matches a webhook allowlist entry: exact
    case-insensitive equality, or a "*.example.com" wildcard that matches
    subdomains only (never the domain itself or a bare "*")."""
    host = str(host).strip().lower()
    entry = str(entry).strip().lower()
    if entry.startswith("*."):
        suffix = entry[2:]
        if not suffix:
            return False
        return host.endswith("." + suffix)
    return host == entry


def validate_webhook_target_url(url: str, allow_plaintext: bool,
                                allowed_hosts) -> None:
    """Validate a runtime webhook target URL: transport rules first (node URL
    messages, verbatim), then loopback hosts pass, otherwise the host must
    exactly match (case-insensitive) or wildcard-match an entry in
    allowed_hosts (gateway.webhook_allowed_hosts). Raises ValueError with a
    secret-free message on rejection."""
    from . import node_transport

    err = node_transport.validate_node_transport_url(url, allow_plaintext)
    if err:
        raise ValueError(err)
    host = url_host(url)
    if host is None:
        raise ValueError("webhook url '%s' has no parseable host" % url)
    if is_loopback_host(host):
        return
    if any(host_matches_entry(host, entry) for entry in allowed_hosts):
        return
    raise ValueError(
        "webhook host '%s' is not allowed; add it to "
        "gateway.webhook_allowed_hosts" % host)


def validate_runtime_webhook_fields(token_env, signing_key_env, ca_cert) -> None:
    """Validate runtime webhook secret fields: env var names must be
    namespaced under LOCAILITY_WEBHOOK_ and contain only [A-Z0-9_], and
    runtime hooks cannot set ca_cert (custom CA bundles belong in
    config.json). Raises ValueError on rejection. Static (config-file)
    webhooks are not affected; this guards the runtime registration surface
    only."""
    for env in (token_env, signing_key_env):
        if not env or not str(env).strip():
            continue
        if not _RUNTIME_WEBHOOK_ENV_RE.match(str(env).strip()):
            raise ValueError(
                "runtime webhook env var names must start with "
                "%s" % RUNTIME_WEBHOOK_ENV_PREFIX)
    if ca_cert and str(ca_cert).strip():
        raise ValueError(
            "runtime webhooks cannot set ca_cert; configure custom CA "
            "bundles in config.json instead")
