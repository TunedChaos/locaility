"""Paths for the kit checkout and its per-user state directory."""
import json
import os
import sys
import tempfile

KIT_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


class ConfigError(Exception):
    pass


def kit_path(*parts):
    return os.path.join(KIT_ROOT, *parts)


def state_dir():
    """Per-user state: config, usage log, locks, server log. LOCAILITY_STATE overrides."""
    env = os.environ.get("LOCAILITY_STATE")
    if env:
        return env
    if sys.platform == "darwin":
        return os.path.expanduser("~/Library/Application Support/locaility")
    base = os.environ.get("XDG_STATE_HOME") or os.path.expanduser("~/.local/state")
    return os.path.join(base, "locaility")


def state_path(*parts):
    return os.path.join(state_dir(), *parts)


def config_path():
    return state_path("config.json")


def load_json(path, default=None):
    try:
        with open(path, encoding="utf-8") as f:
            return json.load(f)
    except FileNotFoundError:
        return default
    except (OSError, ValueError) as e:
        raise ConfigError("cannot read %s: %s" % (path, e))


def save_json(path, data):
    """Atomic write so a crash never leaves a half-written file."""
    os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=os.path.dirname(path) or ".", suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as f:
            json.dump(data, f, indent=2)
            f.write("\n")
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def load_config():
    cfg = load_json(config_path())
    if not isinstance(cfg, dict):
        raise ConfigError("no config at %s; run: locaility install" % config_path())
    return normalize_config(cfg)


def normalize_config(cfg):
    """Accept "models" as a mapping {name: {...}} (the documented format) or a list of
    {"name": ..., ...}; runtime code always sees a list with "name" set."""
    models = cfg.get("models")
    if isinstance(models, dict):
        cfg["models"] = [dict(v, name=k) for k, v in models.items() if isinstance(v, dict)]
    elif not isinstance(models, list):
        cfg["models"] = []
    return cfg
