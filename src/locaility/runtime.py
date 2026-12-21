# src/locaility/runtime.py
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Model server control with slots.

A slot is a unit of capacity from the config "slots" list (memory budget, concurrency cap,
tensor parallel size). A slot holds at most one model. Every runtime offers the same interface:

  up, down, running, healthy, loaded, assignments, url_for, api_model,
  load (pick a slot and evict if needed), load_slot / unload_slot (exact slot), unload

llamacpp: one llama-server in router mode with --models-max equal to the slot count; models load
and unload inside it through its API. Slots with an explicit ``device: "cpu"`` (issue #27) run
instead on their own dedicated CPU llama-server (``server-<slot>`` on ``backend_port + idx``)
with ``--n-gpu-layers 0`` and every GPU visibility variable empty, so they never touch a GPU and
never evict a warm model from the shared router.
vllm, sglang, mlx: one server process per slot, on backend_port + slot index; switching the model
in a slot restarts that slot's process. On multi-GPU machines each slot gets its own GPUs.
No systemd, launchd, or /proc dependency: servers are child processes tracked by small state files
in the state directory.
"""
import json
import os
import shutil
import signal
import socket
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request

from . import paths, slots as slotmod


def _fmt_ini(v):
    return ("true" if v else "false") if isinstance(v, bool) else str(v)


_CPU_STRIP_INI_KEYS = frozenset({
    "device", "n-gpu-layers", "ngl", "main-gpu", "tensor-split", "split-mode",
})


def _ini_header(defaults, parallel, cpu_only=False):
    """The ``[*]`` section of a models preset: config defaults with ``parallel``
    filled in when the user did not set it."""
    defaults = {k: v for k, v in defaults.items()
                if not (cpu_only and k in _CPU_STRIP_INI_KEYS)}
    if cpu_only:
        defaults["n-gpu-layers"] = 0
    defaults.setdefault("parallel", parallel)
    return ["%s = %s" % (k, _fmt_ini(v)) for k, v in defaults.items()]


def _model_ini_lines(m, cpu_only=False):
    """One ``[<model>]`` section of a models preset."""
    src = os.path.expanduser(str(m.get("source", "")))
    local = src.endswith(".gguf") or os.path.exists(src)
    lines = ["", "[%s]" % m["name"], "%s = %s" % ("model" if local else "hf-repo", src)]
    if m.get("context"):
        lines.append("ctx-size = %s" % m["context"])
    lines += ["%s = %s" % (k, _fmt_ini(v)) for k, v in m.get("preset", {}).items()
              if not (cpu_only and k in _CPU_STRIP_INI_KEYS)]
    return lines


class RuntimeFailure(Exception):
    def __init__(self, msg, code=5):
        super().__init__(msg)
        self.code = code


def http_json(url, data=None, timeout=10):
    body = None if data is None else json.dumps(data).encode()
    req = urllib.request.Request(url, data=body, method="GET" if data is None else "POST",
                                 headers={"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=timeout) as r:
        text = r.read().decode("utf-8", "replace")
    return json.loads(text) if text.strip() else {}


def port_free(host, port):
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        try:
            s.bind((host, port))
            return True
        except OSError:
            return False


def pid_alive(pid):
    try:
        os.kill(int(pid), 0)
        return True
    except (OSError, ValueError, TypeError):
        return False


def hf_hub_dir():
    if os.environ.get("HF_HUB_CACHE"):
        return os.environ["HF_HUB_CACHE"]
    home = os.environ.get("HF_HOME") or os.path.expanduser("~/.cache/huggingface")
    # normpath gives native separators, matching the Rust PathBuf output on Windows.
    return os.path.normpath(os.path.join(home, "hub"))


def is_downloaded(model):
    """True for local paths and for Hugging Face repos present in the hub cache."""
    src = str(model.get("source", ""))
    if src and os.path.exists(os.path.expanduser(src)):
        return True
    repo = src.split(":", 1)[0]
    if "/" not in repo:
        return False
    return os.path.isdir(os.path.join(hf_hub_dir(), "models--" + repo.replace("/", "--")))


class Process:
    """One child server process tracked by a JSON state file."""

    def __init__(self, cfg, key, health_path):
        self.cfg = cfg
        self.key = key
        self.health_path = health_path
        self.host = cfg.get("host", "127.0.0.1")
        self.state_file = paths.state_path(key + ".json")
        self.log_file = paths.state_path(key + ".log")

    def state(self):
        st = paths.load_json(self.state_file, {})
        return st if isinstance(st, dict) else {}

    def url(self, port=None):
        return "http://%s:%d" % (self.host, int(port or self.state().get("port") or 0))

    def running(self):
        return pid_alive(self.state().get("pid"))

    def healthy(self):
        if not self.state().get("port"):
            return False
        try:
            http_json(self.url() + self.health_path, timeout=3)
            return True
        except Exception:
            return False

    def spawn(self, argv, port, extra, env_extra=None, timeout=900):
        exe = shutil.which(argv[0])
        if not exe:
            raise RuntimeFailure("'%s' not found on PATH; install the runtime for this profile (see profiles/)" % argv[0], 5)
        if not port_free(self.host, port):
            raise RuntimeFailure("port %d is in use; change backend_port in %s" % (port, paths.config_path()), 5)
        os.makedirs(paths.state_dir(), exist_ok=True)
        log = open(self.log_file, "ab")
        prefix = ["nice", "-n", str(self.cfg.get("nice", 10))] if shutil.which("nice") else []
        env = dict(os.environ)
        if self.cfg.get("threads"):
            env.setdefault("OMP_NUM_THREADS", str(self.cfg["threads"]))
        env.update(env_extra or {})
        proc = subprocess.Popen(prefix + argv, stdout=log, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL,
                                start_new_session=True, env=env)
        log.close()
        st = {"pid": proc.pid, "port": port, "started": int(time.time())}
        st.update(extra)
        paths.save_json(self.state_file, st)
        deadline = time.time() + float(self.cfg.get("start_timeout", timeout))
        while time.time() < deadline:
            if proc.poll() is not None:
                self.clear()
                raise RuntimeFailure("server exited early; see %s" % self.log_file, 5)
            if self.healthy():
                return
            time.sleep(1)
        self.stop()
        raise RuntimeFailure("server did not become healthy in time; see %s" % self.log_file, 6)

    def clear(self):
        try:
            os.unlink(self.state_file)
        except FileNotFoundError:
            pass

    def stop(self):
        pid = self.state().get("pid")
        if pid and pid_alive(pid):
            for sig, wait in ((signal.SIGTERM, 60), (signal.SIGKILL, 10)):
                try:
                    os.killpg(int(pid), sig)
                except OSError:
                    try:
                        os.kill(int(pid), sig)
                    except OSError:
                        pass
                end = time.time() + wait
                while time.time() < end and pid_alive(pid):
                    time.sleep(0.5)
                if not pid_alive(pid):
                    break
        self.clear()


class Runtime:
    name = "base"

    def __init__(self, cfg):
        self.cfg = cfg
        self.host = cfg.get("host", "127.0.0.1")
        self.base_port = int(cfg.get("backend_port") or cfg.get("port") or 18766)
        self.slots = slotmod.slot_list(cfg)

    # ---- config helpers
    def model(self, name):
        for m in self.cfg.get("models", []):
            if m.get("name") == name:
                return m
        raise RuntimeFailure("unknown model '%s' (see: llm-use list)" % name, 2)

    def slot(self, name):
        for i, s in enumerate(self.slots):
            if s["name"] == name:
                return i, s
        raise RuntimeFailure("unknown slot '%s' (slots: %s)" % (name, ", ".join(s["name"] for s in self.slots)), 2)

    def api_model(self, name):
        return name

    def check_downloaded(self, m, allow_download, device="gpu"):
        if not (allow_download or is_downloaded(m)):
            size = m.get("size_gib")
            raise RuntimeFailure(
                "'%s' is not downloaded yet%s. Ask the user first, check free disk, then re-run with "
                "--allow-download (one download at a time)." % (m["name"], " (about %s GiB)" % size if size else ""), 3)
        from locaility import resources
        # Reserve gate (issue #10): a load that would break the resource reserve
        # queues behind a FIFO list until resources free up, bounded by
        # resources.load_queue_timeout_s (default: the gateway queue_timeout_s).
        # Device-aware (issue #27): "cpu" loads run only the RAM reserve check
        # and queue in their own lane.
        reason = resources.check_load_gated(m["name"], m.get("size_gib"), device=device)
        if reason:
            raise RuntimeFailure(reason, 6)

    # ---- placement (used when no gateway is running; the gateway has its own scheduler)
    def load(self, name, allow_download=False, slot=None):
        """Load NAME into a slot (given, or chosen by fit and least recent use). Returns the slot name."""
        m = self.model(name)
        self.check_downloaded(m, allow_download)
        current = self.assignments()
        for s, mod in current.items():
            if mod == name:
                return s
        from locaility import hardware
        try:
            profile = str(hardware.detect().get("profile") or "gpu")
        except Exception:
            profile = "gpu"
        table = slotmod.SlotTable()
        target, evict = slotmod.place(self.slots, m, current, table.last_used(), slot, profile=profile)
        if evict:
            self.unload_slot(evict, target)
        self.load_slot(name, target, allow_download=True)
        table.record(target, name)
        return target

    def unload(self, name=None):
        """Unload one model, or every model when NAME is None."""
        for s, mod in list(self.assignments().items()):
            if name is None or mod == name:
                self.unload_slot(mod, s)
                slotmod.SlotTable().record(s, None)

    def url_for(self, name):
        raise NotImplementedError

    def base_url(self):
        raise NotImplementedError


class LlamaCppRouter(Runtime):
    """llama-server router mode: presets file, --models-max = GPU slot count, models load on demand.
    Slots with an explicit ``device: "cpu"`` run on their own dedicated CPU llama-server (issue #27)."""
    name = "llamacpp"

    def __init__(self, cfg):
        super().__init__(cfg)
        self.proc = Process(cfg, "server", "/models")

    # ---- processes (shared GPU router + dedicated CPU slot servers)
    def cpu_proc(self, slot):
        return Process(self.cfg, "server-" + slot, "/models")

    def cpu_slots(self):
        return [s for s in self.slots if slotmod.explicit_cpu(s)]

    def gpu_slot_count(self):
        """Slots that stay on the shared router: every slot except those
        explicitly pinned to the CPU, at least one (issue #27, parity with
        router_slot_count in gateway/src/runtime/builders.rs)."""
        return max(sum(1 for s in self.slots if not slotmod.explicit_cpu(s)), 1)

    def statuses_from(self, base):
        """Model statuses from any llama-server compatible endpoint (`base` is
        the scheme://host:port root); shared by the router and CPU slot servers."""
        if not base:
            return {}
        try:
            data = http_json(base + "/models", timeout=5).get("data", [])
        except Exception:
            return {}
        out = {}
        for m in data:
            st = m.get("status")
            out[m.get("id")] = st.get("value", "unknown") if isinstance(st, dict) else str(st or "unknown")
        return out

    def wait_llamacpp_loaded(self, base, name, log_file):
        """POST /models/load at a llama-server compatible endpoint and poll its
        /models status until the model reports loaded; `log_file` is named on
        failure."""
        http_json(base + "/models/load", {"model": name}, timeout=30)
        deadline = time.time() + float(self.cfg.get("load_timeout", 900))
        start = time.time()
        while time.time() < deadline:
            s = self.statuses_from(base).get(name)
            if s == "loaded":
                return
            if s == "unloaded" and time.time() - start > 5:
                raise RuntimeFailure("'%s' failed to load; see %s" % (name, log_file), 5)
            time.sleep(1)
        raise RuntimeFailure("timeout loading '%s'" % name, 6)

    # ---- models preset files
    def _write_ini_file(self, name, lines):
        path = paths.state_path(name)
        os.makedirs(paths.state_dir(), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write("\n".join(lines) + "\n")
        return path

    def write_ini(self):
        lines = ["version = 1", "", "[*]", "load-on-startup = false"]
        lines += _ini_header(self.cfg.get("defaults", {}),
                             max(int(s.get("max_concurrency") or 1) for s in self.slots))
        for m in self.cfg.get("models", []):
            lines += _model_ini_lines(m)
        return self._write_ini_file("models.ini", lines)

    def write_slot_ini(self, slot, model_name):
        """A models preset holding exactly one model, used by the dedicated
        CPU llama-server of a ``device: "cpu"`` slot so it can only serve the
        model placed in that slot (issue #27). Strips GPU-only keys and forces
        ``n-gpu-layers = 0``."""
        lines = ["version = 1", "", "[*]", "load-on-startup = false"]
        lines += _ini_header(self.cfg.get("defaults", {}), 1, cpu_only=True)
        lines += _model_ini_lines(self.model(model_name), cpu_only=True)
        return self._write_ini_file("models-%s.ini" % slot, lines)

    # ---- lifecycle
    def running(self):
        if self.proc.running():
            return True
        return any(p.running() for p in (self.cpu_proc(s["name"]) for s in self.cpu_slots()))

    def healthy(self):
        if self.proc.running():
            return self.proc.healthy()
        for p in (self.cpu_proc(s["name"]) for s in self.cpu_slots()):
            if p.running() and p.healthy():
                return True
        return False

    def base_url(self):
        return self.proc.url(self.proc.state().get("port") or self.base_port)

    def url_for(self, name):
        for s, mod in self.assignments().items():
            if mod != name:
                continue
            slot = next((x for x in self.slots if x["name"] == s), None)
            if slot is not None and slotmod.explicit_cpu(slot):
                p = self.cpu_proc(s)
                return p.url() if p.running() else None
            return self.base_url()
        if name in self.loaded():
            return self.base_url()
        return None

    def build_argv(self, ini_path):
        argv = [self.cfg.get("server_bin", "llama-server"), "--models-preset", ini_path,
                "--models-max", str(self.gpu_slot_count()), "--host", self.host,
                "--port", str(self.base_port)]
        rpc_workers = self.cfg.get("rpc_workers")
        if rpc_workers:
            if isinstance(rpc_workers, str):
                argv += ["--rpc", rpc_workers]
            else:
                argv += ["--rpc", ",".join(str(w) for w in rpc_workers)]
        if self.cfg.get("tensor_split"):
            split = self.cfg["tensor_split"]
            argv += ["--tensor-split", split if isinstance(split, str) else ",".join(str(x) for x in split)]
        argv = argv + list(self.cfg.get("server_args", []))
        from locaility import resources
        extra = self.cfg.get("server_args", [])
        if not resources.threads_set(extra):
            limit = resources.thread_limit(os.cpu_count() or 0, resources.load()["cpu_threads"])
            if limit:
                argv += ["--threads", str(limit)]
        return argv

    def cpu_argv(self, ini_path, port):
        """argv for the dedicated CPU llama-server of a ``device: "cpu"`` slot
        (issue #27): one model, no GPU layers, explicit port. ``--threads`` is
        appended by the caller from the resource reserves."""
        argv = [self.cfg.get("server_bin", "llama-server"), "--models-preset", ini_path,
                "--models-max", "1", "--host", self.host, "--port", str(port),
                "--n-gpu-layers", "0"]
        return argv + list(self.cfg.get("server_args", []))

    def cpu_env(self):
        """All four GPU visibility variables empty so the dedicated CPU
        llama-server cannot touch any GPU (issue #27)."""
        return {
            "CUDA_VISIBLE_DEVICES": "",
            "HIP_VISIBLE_DEVICES": "",
            "ROCR_VISIBLE_DEVICES": "",
            "GGML_VK_VISIBLE_DEVICES": "",
        }

    def gpu_env(self):
        if self.cfg.get("no_gpu_pinning"):
            return {}
        gpus = self.cfg.get("gpus")
        if not gpus and len(self.slots) == 1:
            gpus = self.slots[0].get("gpus")
        if not gpus:
            return {}
        ids = ",".join(str(g) for g in gpus) if isinstance(gpus, (list, tuple)) else str(gpus)
        return {
            "CUDA_VISIBLE_DEVICES": ids,
            "HIP_VISIBLE_DEVICES": ids,
            "ROCR_VISIBLE_DEVICES": ids,
            "GGML_VK_VISIBLE_DEVICES": ids,
        }

    def up(self):
        if self.running() and self.healthy():
            return
        self.proc.stop()
        ini = self.write_ini()
        self.proc.spawn(self.build_argv(ini), self.base_port, {}, env_extra=self.gpu_env(), timeout=60)

    def down(self):
        self.proc.stop()
        # Issue #27: also stop every dedicated CPU slot server.
        for s in self.cpu_slots():
            self.cpu_proc(s["name"]).stop()
        slotmod.SlotTable().clear()

    def statuses(self):
        if not self.running():
            return {}
        return self.statuses_from(self.base_url())

    def loaded(self):
        return [k for k, v in self.statuses().items() if v in ("loaded", "loading", "sleeping")]

    def assignments(self):
        """Slot-to-model map (issue #27): CPU slot servers report their model
        in the process state; GPU router models come from /models plus the
        slots.json table. CPU slots are excluded from the table mapping and
        the free-slot fallback."""
        out = {}
        cpu_names = {s["name"] for s in self.cpu_slots()}
        for s in self.cpu_slots():
            p = self.cpu_proc(s["name"])
            if p.running():
                m = p.state().get("model")
                if m:
                    out[s["name"]] = m
        loaded = set(self.loaded())
        table = slotmod.SlotTable()
        out.update({s: m for s, m in table.assignments().items()
                    if m in loaded and s not in cpu_names})
        for m in sorted(loaded - set(out.values())):  # loaded outside the kit: give it a free slot
            free = [s["name"] for s in self.slots if s["name"] not in out and s["name"] not in cpu_names]
            if free:
                out[free[0]] = m
        return out

    def busy(self, name):
        try:
            q = urllib.parse.quote(name, safe="")
            data = http_json(self.base_url() + "/slots?model=%s&autoload=false" % q, timeout=3)
            return any(s.get("is_processing") for s in data) if isinstance(data, list) else False
        except Exception:
            return False

    def unload_slot(self, name, slot=None):
        # Issue #27: dedicated CPU slot servers are stopped directly; they
        # need no HTTP unload round-trip and are never touched through the
        # shared GPU router.
        if slot is not None:
            s = next((x for x in self.slots if x["name"] == slot), None)
            if s is not None and slotmod.explicit_cpu(s):
                p = self.cpu_proc(slot)
                if p.running() and p.state().get("model") == name:
                    p.stop()
                return
        if name not in self.loaded():
            return
        waited, limit = 0, int(self.cfg.get("busy_timeout", 600))
        while self.busy(name) and waited < limit:
            time.sleep(2)
            waited += 2
        http_json(self.base_url() + "/models/unload", {"model": name}, timeout=120)
        for _ in range(120):
            if name not in self.loaded():
                return
            time.sleep(1)
        raise RuntimeFailure("model '%s' did not unload" % name, 6)

    def load_cpu_slot(self, name, slot, idx, m):
        """Ensure a dedicated CPU llama-server is up for a ``device: "cpu"``
        slot, load the model into it, and return its URL (issue #27). The
        server runs with no GPU layers and no visible GPU devices on a port
        derived from the slot index, niced like every other backend."""
        p = self.cpu_proc(slot)
        port = self.base_port + idx
        url = "http://%s:%d" % (self.host, port)
        # Already serving this model: just verify it answers.
        if p.running() and p.state().get("model") == name:
            try:
                http_json(url + "/v1/models", timeout=3)
                return url
            except Exception:
                pass
        p.stop()
        ini = self.write_slot_ini(slot, name)
        argv = self.cpu_argv(ini, port)
        # Cap CPU threads from the resource reserves unless the user set them.
        from locaility import resources
        if not resources.threads_set(self.cfg.get("server_args", [])):
            limit = resources.thread_limit(os.cpu_count() or 0, resources.load()["cpu_threads"])
            if limit:
                argv += ["--threads", str(limit)]
        p.spawn(argv, port, {"model": name, "slot": slot, "device": "cpu"},
                env_extra=self.cpu_env(), timeout=60)
        self.wait_llamacpp_loaded(url, name, p.log_file)
        return url

    def load_slot(self, name, slot, allow_download=False):
        m = self.model(name)
        idx, s = self.slot(slot)
        if slotmod.explicit_cpu(s):
            # Issue #27: RAM-only reserve check, own FIFO lane, dedicated server.
            self.check_downloaded(m, allow_download, device="cpu")
            return self.load_cpu_slot(name, slot, idx, m)
        self.check_downloaded(m, allow_download)
        self.up()
        st = self.statuses()
        if st.get(name) == "loaded":
            return self.base_url()
        if name not in st:  # registered after the router started (for example by llm-find)
            if self.loaded():
                raise RuntimeFailure("'%s' is new since the router started; it can load once the other "
                                     "models are unloaded (llm-use unload, then retry)" % name, 5)
            self.proc.stop()
            self.up()  # rewrites models.ini with the new model
        self.wait_llamacpp_loaded(self.base_url(), name, self.proc.log_file)
        return self.base_url()


class SingleModelServer(Runtime):
    """Runtimes that serve one model per process (vLLM, SGLang, MLX): one process per slot."""
    health_path = "/v1/models"

    def procs(self):
        return [(i, s, Process(self.cfg, "server-" + s["name"], self.health_path)) for i, s in enumerate(self.slots)]

    def proc(self, slot):
        i, s = self.slot(slot)
        return i, s, Process(self.cfg, "server-" + slot, self.health_path)

    def tp(self, m, s=None):
        return int(m.get("tensor_parallel_size") or (s or {}).get("tensor_parallel_size")
                   or self.cfg.get("tensor_parallel_size") or 1)

    def pp(self, m, s=None):
        return int(m.get("pipeline_parallel_size") or (s or {}).get("pipeline_parallel_size")
                   or self.cfg.get("pipeline_parallel_size") or 1)

    def gpu_env(self, index, s):
        if self.cfg.get("no_gpu_pinning"):
            return {}
        explicit = s.get("gpus")
        if explicit:
            ids = ",".join(str(g) for g in explicit)
            return {
                "CUDA_VISIBLE_DEVICES": ids,
                "HIP_VISIBLE_DEVICES": ids,
                "ROCR_VISIBLE_DEVICES": ids,
            }
        if len(self.slots) < 2:
            return {}
        tp = int(s.get("tensor_parallel_size") or 1)
        pp = int(s.get("pipeline_parallel_size") or 1)
        count = max(1, tp * pp)
        ids = ",".join(str(index * count + k) for k in range(count))
        return {
            "CUDA_VISIBLE_DEVICES": ids,
            "HIP_VISIBLE_DEVICES": ids,
            "ROCR_VISIBLE_DEVICES": ids,
        }

    def argv(self, m, port, s):
        raise NotImplementedError

    def running(self):
        return any(p.running() for _, _, p in self.procs())

    def healthy(self):
        live = [p for _, _, p in self.procs() if p.running()]
        return bool(live) and all(p.healthy() for p in live)

    def assignments(self):
        return {s["name"]: p.state().get("model") for _, s, p in self.procs() if p.running() and p.state().get("model")}

    def loaded(self):
        return list(self.assignments().values())

    def url_for(self, name):
        for s, mod in self.assignments().items():
            if mod == name:
                return self.proc(s)[2].url()
        return None

    def base_url(self):
        for _, _, p in self.procs():
            if p.running():
                return p.url()
        return "http://%s:%d" % (self.host, self.base_port)

    def load_slot(self, name, slot, allow_download=False):
        m = self.model(name)
        self.check_downloaded(m, allow_download)
        i, s, p = self.proc(slot)
        if p.running() and p.state().get("model") == name and p.healthy():
            return p.url()
        p.stop()
        port = self.base_port + i
        p.spawn(self.argv(m, port, s), port, {"model": name, "slot": slot}, self.gpu_env(i, s))
        return p.url()

    def unload_slot(self, name, slot):
        i, s, p = self.proc(slot)
        if name is None or p.state().get("model") == name:
            p.stop()

    def up(self):
        if self.running():
            return
        default = self.cfg.get("default_model")
        if not default:
            raise RuntimeFailure("this runtime serves one model per process; run: llm-use load NAME", 2)
        self.load(default)

    def down(self):
        for _, _, p in self.procs():
            p.stop()
        slotmod.SlotTable().clear()


class VllmServer(SingleModelServer):
    name = "vllm"

    def argv(self, m, port, s):
        a = [self.cfg.get("server_bin", "vllm"), "serve", m["source"], "--host", self.host, "--port", str(port),
             "--served-model-name", m["name"], "--tensor-parallel-size", str(self.tp(m, s)),
             "--max-num-seqs", str(int(s.get("max_concurrency") or 8))]
        pp = self.pp(m, s)
        if pp > 1:
            a += ["--pipeline-parallel-size", str(pp)]
        backend = m.get("distributed_executor_backend") or s.get("distributed_executor_backend")
        if backend:
            a += ["--distributed-executor-backend", str(backend)]
        if m.get("context"):
            a += ["--max-model-len", str(m["context"])]
        return a + list(m.get("args", [])) + list(self.cfg.get("server_args", []))


class SglangServer(SingleModelServer):
    name = "sglang"

    def argv(self, m, port, s):
        a = [self.cfg.get("python", "python3"), "-m", "sglang.launch_server", "--model-path", m["source"],
             "--host", self.host, "--port", str(port), "--served-model-name", m["name"],
             "--tp-size", str(self.tp(m, s)), "--max-running-requests", str(int(s.get("max_concurrency") or 8))]
        pp = self.pp(m, s)
        if pp > 1:
            a += ["--pp-size", str(pp)]
        dist = m.get("distributed") or s.get("distributed") or {}
        if isinstance(dist, dict):
            if dist.get("nnodes"):
                a += ["--nnodes", str(dist["nnodes"])]
            if dist.get("node_rank") is not None:
                a += ["--node-rank", str(dist["node_rank"])]
            if dist.get("dist_init_addr"):
                a += ["--dist-init-addr", str(dist["dist_init_addr"])]
        if m.get("context"):
            a += ["--context-length", str(m["context"])]
        return a + list(m.get("args", [])) + list(self.cfg.get("server_args", []))


class MlxServer(SingleModelServer):
    name = "mlx"

    def argv(self, m, port, s):
        return [self.cfg.get("server_bin", "mlx_lm.server"), "--model", m["source"], "--host", self.host,
                "--port", str(port)] + list(m.get("args", [])) + list(self.cfg.get("server_args", []))

    def api_model(self, name):
        return self.model(name)["source"]


RUNTIMES = {"llamacpp": LlamaCppRouter, "vllm": VllmServer, "sglang": SglangServer, "mlx": MlxServer}


def get_runtime(cfg):
    kind = cfg.get("runtime", "llamacpp")
    if kind not in RUNTIMES:
        raise RuntimeFailure("unknown runtime '%s' (use one of: %s)" % (kind, ", ".join(sorted(RUNTIMES))), 2)
    return RUNTIMES[kind](cfg)
