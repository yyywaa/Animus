"""Shared cross-platform runtime management for the QQ plugin's Yogurt process."""
import base64
import contextlib
import hashlib
import hmac
import json
import os
import platform
import re
import secrets
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

YOGURT_VERSION = "0.2.0-dev.304"
NPM_REGISTRY = "https://registry.npmjs.org"
DEFAULT_SIGN_API_URL = "https://sign.lagrangecore.org/"
DEFAULT_PROTOCOL_VERSION = "46494"
MAX_RESPONSE = 2 * 1024 * 1024
MAX_EVENT_LINE = 64 * 1024
MAX_PACKAGE_BYTES = 256 * 1024 * 1024

_PLATFORMS = {
    ("Linux", "x86_64"): "linux-x64",
    ("Linux", "amd64"): "linux-x64",
    ("Linux", "aarch64"): "linux-arm64",
    ("Linux", "arm64"): "linux-arm64",
    ("Darwin", "arm64"): "darwin-arm64",
    ("Darwin", "aarch64"): "darwin-arm64",
    ("Windows", "amd64"): "win32-x64",
    ("Windows", "x86_64"): "win32-x64",
}


def detect_platform(system=None, machine=None):
    system = system or platform.system()
    machine = (machine or platform.machine()).lower()
    key = _PLATFORMS.get((system, machine))
    if not key:
        raise RuntimeError("Unsupported platform for built-in Yogurt")
    return key


def _private_dir(path):
    path = Path(path)
    path.mkdir(parents=True, exist_ok=True)
    try:
        path.chmod(0o700)
    except OSError:
        pass
    return path


def runtime_dir():
    raw = os.environ.get("ANIMUS_PLUGIN_DATA_DIR", "").strip()
    if not raw:
        raise RuntimeError("Plugin data directory is unavailable")
    return _private_dir(Path(raw))


def binary_path(data_dir, platform_key=None):
    platform_key = platform_key or detect_platform()
    exe = "yogurt.exe" if platform_key.startswith("win32") else "yogurt.kexe"
    return Path(data_dir) / "yogurt" / YOGURT_VERSION / platform_key / exe


def _read_limited(response, limit):
    chunks = []
    total = 0
    while True:
        chunk = response.read(min(65536, limit + 1 - total))
        if not chunk:
            break
        total += len(chunk)
        if total > limit:
            raise RuntimeError("Yogurt package is too large")
        chunks.append(chunk)
    return b"".join(chunks)


def _verify_integrity(data, integrity):
    if not isinstance(integrity, str) or not integrity.startswith("sha512-"):
        raise RuntimeError("Yogurt package has no sha512 integrity")
    try:
        expected = base64.b64decode(integrity[len("sha512-"):], validate=True)
    except Exception as exc:
        raise RuntimeError("Invalid Yogurt package integrity") from exc
    if not hmac.compare_digest(hashlib.sha512(data).digest(), expected):
        raise RuntimeError("Yogurt package integrity mismatch")


def ensure_yogurt(data_dir, registry=None):
    platform_key = detect_platform()
    target = binary_path(data_dir, platform_key)
    if target.is_file():
        if not platform_key.startswith("win32"):
            target.chmod(target.stat().st_mode | 0o111)
        return target
    registry = (registry or NPM_REGISTRY).rstrip("/")
    package = f"@acidify/yogurt-{platform_key}"
    metadata_url = f"{registry}/{package}/{YOGURT_VERSION}"
    with urllib.request.urlopen(metadata_url, timeout=30) as response:
        meta = json.loads(_read_limited(response, MAX_EVENT_LINE))
    dist = meta.get("dist") if isinstance(meta, dict) else None
    if not isinstance(dist, dict):
        raise RuntimeError("Yogurt package metadata is invalid")
    tarball_url = dist.get("tarball")
    if not isinstance(tarball_url, str):
        raise RuntimeError("Yogurt package has no tarball URL")
    url = urlsplit(tarball_url)
    local_registry = urlsplit(registry)
    if url.scheme != "https" and not (
        url.scheme == "http" and local_registry.hostname in ("127.0.0.1", "localhost", "::1")
    ):
        raise RuntimeError("Yogurt package must use HTTPS")
    with urllib.request.urlopen(tarball_url, timeout=120) as response:
        raw = _read_limited(response, MAX_PACKAGE_BYTES)
    _verify_integrity(raw, dist.get("integrity"))
    target.parent.mkdir(parents=True, exist_ok=True)
    _private_dir(target.parent.parent)
    _private_dir(target.parent)
    wanted = target.name
    tmp_name = None
    try:
        with tarfile.open(fileobj=__import__("io").BytesIO(raw), mode="r:gz") as archive:
            member = next(
                (
                    item
                    for item in archive.getmembers()
                    if item.isfile() and Path(item.name).name == wanted
                ),
                None,
            )
            if member is None:
                raise RuntimeError("Yogurt package is missing its executable")
            source = archive.extractfile(member)
            if source is None:
                raise RuntimeError("Yogurt package is missing its executable")
            with tempfile.NamedTemporaryFile(
                dir=target.parent, prefix=".yogurt-", delete=False
            ) as tmp:
                tmp_name = tmp.name
                tmp.write(source.read())
                tmp.flush()
                os.fsync(tmp.fileno())
        os.chmod(tmp_name, 0o755)
        os.replace(tmp_name, target)
        tmp_name = None
    finally:
        if tmp_name:
            try:
                os.unlink(tmp_name)
            except OSError:
                pass
    return target


def config_path(data_dir):
    return Path(data_dir) / "config.json"


def read_config(data_dir):
    path = config_path(data_dir)
    if not path.exists():
        return {}
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except Exception as exc:
        raise RuntimeError("Invalid Yogurt config") from exc


def write_config(path, config):
    path = Path(path)
    _private_dir(path.parent)
    tmp_name = None
    try:
        with tempfile.NamedTemporaryFile(
            dir=path.parent, prefix=".config-", delete=False, mode="w", encoding="utf-8"
        ) as tmp:
            tmp_name = tmp.name
            json.dump(config, tmp, indent=2)
            tmp.write("\n")
            tmp.flush()
            os.fsync(tmp.fileno())
        os.chmod(tmp_name, 0o600)
        os.replace(tmp_name, path)
        tmp_name = None
    finally:
        if tmp_name:
            try:
                os.unlink(tmp_name)
            except OSError:
                pass


def _merge_into(dst, src):
    for key, value in src.items():
        if isinstance(dst.get(key), dict) and isinstance(value, dict):
            _merge_into(dst[key], value)
        else:
            dst[key] = value


def _free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def ensure_config(data_dir, fields, settings):
    raw_uin = str(fields.get("uin", "")).strip()
    try:
        uin = int(raw_uin)
    except ValueError as exc:
        raise RuntimeError("QQ number must be a positive integer") from exc
    if uin <= 0:
        raise RuntimeError("QQ number must be a positive integer")
    sign_token = str(fields.get("sign_token", "")).strip()
    mode = fields.get("sign_mode", "legacy")
    if mode == "custom_no_token":
        sign_token = ""
    elif mode not in ("custom_token", "lagrange", "legacy"):
        raise RuntimeError("Unknown signing mode")
    elif not sign_token:
        raise RuntimeError("请填写签名服务提供的访问令牌")
    settings = settings or {}
    if mode.startswith("custom_"):
        address = str(fields.get("sign_api_url") or "").strip()
    elif mode == "lagrange":
        address = DEFAULT_SIGN_API_URL
    else:
        address = fields.get("sign_api_url") or settings.get("sign_api_url") or DEFAULT_SIGN_API_URL
    url = urlsplit(address)
    local = url.scheme == "http" and url.hostname in ("127.0.0.1", "localhost", "::1")
    if not url.hostname or url.username is not None or url.fragment or (url.scheme != "https" and not local):
        raise RuntimeError("请填写 HTTPS 签名 API 地址，本机服务可用回环 HTTP")
    existing = read_config(data_dir)
    config = {
        "configVersion": 3,
        "protocol": {
            "uin": 0,
            "password": "",
            "os": "Linux",
            "version": DEFAULT_PROTOCOL_VERSION,
            "signApiUrl": DEFAULT_SIGN_API_URL,
            "signApiHttpProxy": "",
            "pcLagrangeSignToken": "",
            "androidUseLegacySign": False,
            "autoRenewSession": True,
        },
        "milky": {
            "http": {
                "host": "127.0.0.1",
                "port": 0,
                "prefix": "",
                "accessToken": "",
                "corsOrigins": [],
            },
            "webhook": {"endpoints": []},
            "reportSelfMessage": True,
            "preloadContacts": False,
            "ffmpegPath": "",
        },
        "logging": {"ansiLevel": "NONE"},
        "security": {"skipOnLaunchListenAddressCheck": False},
    }
    _merge_into(config, existing)
    protocol = config["protocol"]
    protocol["uin"] = uin
    protocol["os"] = protocol.get("os") or "Linux"
    version = fields.get("protocol_version")
    if mode == "legacy":
        version = version or settings.get("protocol_version") or protocol.get("version")
    protocol["version"] = str(version or DEFAULT_PROTOCOL_VERSION).strip()
    protocol["signApiUrl"] = address
    protocol["pcLagrangeSignToken"] = sign_token
    protocol["autoRenewSession"] = True
    milky = config["milky"]
    milky.setdefault("webhook", {}).setdefault("endpoints", [])
    milky["reportSelfMessage"] = True
    milky["preloadContacts"] = False
    http = milky["http"]
    http["host"] = "127.0.0.1"
    http["prefix"] = ""
    port = http.get("port")
    if not isinstance(port, int) or port <= 0:
        http["port"] = _free_port()
    if not http.get("accessToken"):
        http["accessToken"] = secrets.token_hex(32)
    config["configVersion"] = 3
    config.setdefault("logging", {})["ansiLevel"] = "NONE"
    write_config(config_path(data_dir), config)
    return config


@contextlib.contextmanager
def runtime_lock(data_dir):
    path = _private_dir(data_dir) / "runtime.lock"
    handle = open(path, "a+")
    try:
        if sys.platform == "win32":
            import msvcrt

            handle.seek(0)
            handle.write("0")
            handle.flush()
            handle.seek(0)
            try:
                msvcrt.locking(handle.fileno(), msvcrt.LK_NBLCK, 1)
            except OSError as exc:
                raise RuntimeError("QQ busy. Wait for the previous QQ operation to finish.") from exc
        else:
            import fcntl

            try:
                fcntl.flock(handle.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            except OSError as exc:
                raise RuntimeError("QQ busy. Wait for the previous QQ operation to finish.") from exc
        try:
            yield
        finally:
            if sys.platform == "win32":
                import msvcrt

                handle.seek(0)
                try:
                    msvcrt.locking(handle.fileno(), msvcrt.LK_UNLCK, 1)
                except OSError:
                    pass
            else:
                import fcntl

                try:
                    fcntl.flock(handle.fileno(), fcntl.LOCK_UN)
                except OSError:
                    pass
    finally:
        handle.close()


def launch_yogurt(data_dir, *, work_dir=None):
    executable = binary_path(data_dir)
    if not executable.is_file():
        raise RuntimeError("Yogurt is not installed. Log in from QQ settings.")
    kwargs = {}
    if sys.platform == "win32":
        kwargs["creationflags"] = getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
    else:
        kwargs["start_new_session"] = True
    return subprocess.Popen(
        [str(executable)],
        cwd=str(work_dir or data_dir),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        **kwargs,
    )


def stop_process(proc, timeout=4.0):
    if proc is None or proc.poll() is not None:
        return
    try:
        if sys.platform == "win32":
            subprocess.run(
                ["taskkill", "/PID", str(proc.pid), "/T", "/F"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=timeout,
                check=False,
            )
        else:
            os.killpg(proc.pid, signal.SIGTERM)
        try:
            proc.wait(timeout=timeout)
            return
        except subprocess.TimeoutExpired:
            if sys.platform == "win32":
                proc.kill()
            else:
                os.killpg(proc.pid, signal.SIGKILL)
            proc.wait(timeout=2)
    except ProcessLookupError:
        return
    except Exception:
        try:
            proc.kill()
            proc.wait(timeout=2)
        except Exception:
            pass


class _NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise RuntimeError("Unexpected redirect")


def milky_request(endpoint, token, action, **args):
    base = str(endpoint or "").rstrip("/")
    token = str(token or "")
    url = urlsplit(base)
    local = url.scheme == "http" and url.hostname in ("127.0.0.1", "::1", "localhost")
    if (
        not token
        or not url.hostname
        or url.username is not None
        or url.query
        or url.fragment
        or (not local and url.scheme != "https")
    ):
        raise RuntimeError("Configure a Milky token and HTTPS or loopback HTTP endpoint")
    request = Request(
        base + "/api/" + action,
        json.dumps(args).encode(),
        {
            "Content-Type": "application/json",
            "Authorization": "Bearer " + token,
        },
    )
    try:
        with build_opener(ProxyHandler({}), _NoRedirect()).open(request, timeout=6) as response:
            raw = response.read(MAX_RESPONSE + 1)
    except Exception as exc:
        raise RuntimeError("Milky request failed") from exc
    if len(raw) > MAX_RESPONSE:
        raise RuntimeError("Milky response exceeds 2 MiB")
    try:
        result = json.loads(raw)
    except Exception as exc:
        raise RuntimeError("Milky returned invalid JSON") from exc
    if result.get("status") != "ok" or result.get("retcode") != 0:
        raise RuntimeError("Milky rejected " + action)
    return result.get("data") or {}


_ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]")


def extract_qr_url(line):
    clean = _ANSI_RE.sub("", line).strip()
    return clean if re.fullmatch(r"https?://\S+", clean) else None


def qr_stage(line):
    clean = _ANSI_RE.sub("", line)
    match = re.search(r"二维码状态:\s*([A-Z_]+)", clean)
    if not match:
        return None
    return {
        "WAITING_FOR_SCAN": "waiting_scan",
        "WAITING_FOR_CONFIRMATION": "scanned",
        "EXPIRED": "waiting_scan",
        "CONFIRMED": "confirming",
    }.get(match.group(1))
