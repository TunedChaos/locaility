# tests/test_rust_parity.py
"""Black-box parity tests comparing the unified Rust binary against Python CLI."""

import json
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
PY_CLI = os.path.join(ROOT, "bin", "locaility")
PY_USE = os.path.join(ROOT, "bin", "llm-use")
PY_ASK = os.path.join(ROOT, "bin", "llm-ask")


def _find_rust_bin():
    ext = ".exe" if sys.platform == "win32" else ""
    env = os.environ.get("LOCAILITY_RUST_BIN")
    if env:
        for c in (env, env + ext if ext and not env.endswith(ext) else None):
            if c and os.path.isfile(c):
                return c
    built = [
        os.path.join(ROOT, "gateway", "target", profile, "locaility-gateway" + ext)
        for profile in ("release", "debug")
    ]
    existing = [p for p in built if os.path.isfile(p)]
    if not existing:
        return None
    return max(existing, key=lambda p: os.path.getmtime(p))


@unittest.skipUnless(_find_rust_bin(), "Rust gateway binary not built")
class RustParityTests(unittest.TestCase):
    def setUp(self):
        self.rust = _find_rust_bin()
        self.tmp = tempfile.TemporaryDirectory()
        # Isolate HOME so installer harness detection/sync never touches the
        # real ~/.config of whatever harnesses happen to be installed here.
        self.home = os.path.join(self.tmp.name, "fakehome")
        os.makedirs(self.home, exist_ok=True)
        self.hw_file = os.path.join(self.tmp.name, "hw.json")
        with open(self.hw_file, "w", encoding="utf-8") as f:
            json.dump({
                "os": "linux",
                "arch": "x86_64",
                "cpu": "Synthetic CPU",
                "cpu_count": 16,
                "ram_total_bytes": 64 * (1024 ** 3),
                "ram_available_bytes": 48 * (1024 ** 3),
                "gpus": [{
                    "vendor": "amd",
                    "index": 0,
                    "name": "RX 7900 XTX",
                    "vram_total_mib": 24560,
                    "vram_free_mib": 24560,
                }],
                "disk_free_bytes": 500 * (1024 ** 3),
            }, f)

    def tearDown(self):
        self.tmp.cleanup()

    def _run(self, cmd, state_dir):
        env = dict(os.environ)
        env["LOCAILITY_STATE"] = state_dir
        env["LOCAILITY_KIT"] = ROOT
        env["LOCAILITY_HARDWARE_JSON"] = self.hw_file
        env["HOME"] = self.home
        env["USERPROFILE"] = self.home
        return subprocess.run(cmd, cwd=ROOT, env=env, capture_output=True, text=True)

    def test_detect_and_plan_parity(self):
        py_state = os.path.join(self.tmp.name, "py")
        rs_state = os.path.join(self.tmp.name, "rs")

        py_det = self._run([sys.executable, PY_CLI, "detect", "--json"], py_state)
        rs_det = self._run([self.rust, "detect", "--json"], rs_state)
        self.assertEqual(py_det.returncode, 0, py_det.stderr)
        self.assertEqual(rs_det.returncode, 0, rs_det.stderr)
        pd = json.loads(py_det.stdout)
        rd = json.loads(rs_det.stdout)
        self.assertEqual(rd["profile"], pd["profile"])
        self.assertEqual(rd["gpu_count"], pd["gpu_count"])
        self.assertEqual(rd["ram_total_bytes"], pd["ram_total_bytes"])

        py_plan = self._run([sys.executable, PY_CLI, "plan", "--json"], py_state)
        rs_plan = self._run([self.rust, "plan", "--json"], rs_state)
        self.assertEqual(py_plan.returncode, 0, py_plan.stderr)
        self.assertEqual(rs_plan.returncode, 0, rs_plan.stderr)
        pp = json.loads(py_plan.stdout)
        rp = json.loads(rs_plan.stdout)
        self.assertEqual([o["id"] for o in rp], [o["id"] for o in pp])
        self.assertEqual([o["slot_memory_gib"] for o in rp], [o["slot_memory_gib"] for o in pp])
        self.assertEqual([o["summary"] for o in rp], [o["summary"] for o in pp])

    def test_version_and_update_check_parity(self):
        rs_state = os.path.join(self.tmp.name, "rs_ver")
        v_txt = self._run([self.rust, "--version"], rs_state)
        self.assertEqual(v_txt.returncode, 0)
        self.assertIn("not installed", v_txt.stdout)

        u1 = json.loads(self._run([self.rust, "update-check", "--json"], rs_state).stdout)
        self.assertEqual(u1["status"], "not-installed")
        u2 = json.loads(self._run([self.rust, "update-check", "--json"], rs_state).stdout)
        self.assertEqual(u2["status"], "skipped")
        u3 = json.loads(self._run([self.rust, "update-check", "--force", "--json"], rs_state).stdout)
        self.assertEqual(u3["status"], "not-installed")

    def test_llm_ask_cloud_parity(self):
        # issue #18: `llm-ask cloud` records cloud-side token usage straight to
        # the local usage database; the Rust binary and the Python CLI must
        # accept the same flags, enforce the same required ones, and write the
        # same row.
        py_state = os.path.join(self.tmp.name, "py_cloud")
        rs_state = os.path.join(self.tmp.name, "rs_cloud")
        args = [
            "cloud", "--agent", "cloud-agent", "--task-id", "task-c1",
            "--tokens-in", "1500", "--tokens-out", "400", "--cached", "600",
            "--model", "gpt-x", "--tag", "review", "--reason", "final pass",
        ]
        py_r = self._run([sys.executable, PY_ASK] + args, py_state)
        rs_r = self._run([self.rust, "ask"] + args, rs_state)
        self.assertEqual(py_r.returncode, 0, py_r.stderr)
        self.assertEqual(rs_r.returncode, 0, rs_r.stderr)

        # Required flags are enforced identically.
        py_bad = self._run([sys.executable, PY_ASK, "cloud", "--task-id", "t"], py_state)
        rs_bad = self._run([self.rust, "ask", "cloud", "--task-id", "t"], rs_state)
        self.assertEqual(py_bad.returncode, 2)
        self.assertEqual(rs_bad.returncode, 2)

        def cloud_rows(state):
            conn = sqlite3.connect(os.path.join(state, "locaility.db"))
            try:
                return conn.execute(
                    "SELECT agent, task_id, model, tag, tokens_in, tokens_out, cached_tokens, reason"
                    " FROM cloud_usage ORDER BY task_id"
                ).fetchall()
            finally:
                conn.close()

        # Both wrote one row with identical values (ts excluded: it differs).
        expected = [("cloud-agent", "task-c1", "gpt-x", "review", 1500, 400, 600, "final pass")]
        self.assertEqual(cloud_rows(py_state), expected)
        self.assertEqual(cloud_rows(rs_state), expected)

    def test_rules_project_lifecycle_and_install_and_pick_parity(self):
        rs_state = os.path.join(self.tmp.name, "rs_inst")
        py_state = os.path.join(self.tmp.name, "py_inst")
        proj = os.path.join(self.tmp.name, "proj")
        os.makedirs(proj, exist_ok=True)

        rs_inst = self._run([
            self.rust, "install", "--layout", "1", "--iteration-level", "iterate",
            "--gateway", "python", "--no-link", "--no-rules", "--yes",
        ], rs_state)
        self.assertEqual(rs_inst.returncode, 0, rs_inst.stderr)
        self.assertTrue(os.path.isfile(os.path.join(rs_state, "config.json")))
        self.assertTrue(os.path.isfile(os.path.join(rs_state, "installed-version")))

        # Inject matching models and verify Rust `use pick` matches Python `llm-use pick`.
        models_patch = {
            "small-7b": {"source": "Qwen/Qwen2.5-7B-Instruct-GGUF:Q4_K_M", "memory_gib": 5.5, "tags": ["triage"]},
            "qwen4": {"source": "unsloth/Qwen4-35B-A3B-GGUF:IQ4_XS", "memory_gib": 18.5, "tags": ["code", "triage"]},
        }
        for sdir in (rs_state, py_state):
            os.makedirs(sdir, exist_ok=True)
            cfg_p = os.path.join(sdir, "config.json")
            if os.path.isfile(cfg_p):
                with open(cfg_p, encoding="utf-8") as f:
                    cfg = json.load(f)
            else:
                cfg = {"runtime": "llamacpp", "slots": [{"name": "slot1", "memory_gib": 20.4}], "gateway": {"enabled": False}}
            cfg["models"] = models_patch
            cfg.setdefault("gateway", {})["port"] = 19991
            with open(cfg_p, "w", encoding="utf-8") as f:
                json.dump(cfg, f)

        py_pick = self._run([sys.executable, PY_USE, "pick", "triage", "--json"], py_state)
        rs_pick = self._run([self.rust, "use", "pick", "triage", "--json"], rs_state)
        self.assertEqual(py_pick.returncode, 0, py_pick.stderr)
        self.assertEqual(rs_pick.returncode, 0, rs_pick.stderr)
        self.assertEqual(json.loads(rs_pick.stdout)["model"], json.loads(py_pick.stdout)["model"])

        # Project rules lifecycle via Rust binary.
        chk1 = self._run([self.rust, "rules", "check", "--project", proj, "--json"], rs_state)
        self.assertEqual(chk1.returncode, 1)
        inst_r = self._run([self.rust, "rules", "install", "--project", proj], rs_state)
        self.assertEqual(inst_r.returncode, 0, inst_r.stderr)
        chk2 = self._run([self.rust, "rules", "check", "--project", proj, "--json"], rs_state)
        self.assertEqual(chk2.returncode, 0, chk2.stdout + chk2.stderr)
        rem_r = self._run([self.rust, "rules", "remove", "--project", proj], rs_state)
        self.assertEqual(rem_r.returncode, 0, rem_r.stderr)
        self.assertFalse(os.path.exists(os.path.join(proj, "AGENTS.md")))

    def test_find_status_caps_installed_need_get_and_pending_parity(self):
        fx = os.path.join(self.tmp.name, "fx")
        os.makedirs(fx, exist_ok=True)
        model_doc = {
            "id": "acme/tiny-7B-GGUF",
            "pipeline_tag": "text-generation",
            "downloads": 50000,
            "likes": 120,
            "lastModified": "2026-12-01T00:00:00.000Z",
            "tags": ["gguf", "code"],
            "gguf": {"total": 7.0},
            "siblings": [{"rfilename": "tiny-7B.Q4_K_M.gguf", "size": 4 * (1024 ** 3)}],
        }
        gated_doc = {
            "id": "acme/gated-7B",
            "gated": True,
            "siblings": [{"rfilename": "gated-7B.Q4_K_M.gguf", "size": 4 * (1024 ** 3)}],
        }
        for name, data in [
            ("search_text-generation__downloads__coder.json", [model_doc]),
            ("search_text-generation__trendingScore__coder.json", [model_doc]),
            ("model_acme_tiny-7B-GGUF.json", model_doc),
            ("model_acme_gated-7B.json", gated_doc),
        ]:
            with open(os.path.join(fx, name), "w", encoding="utf-8") as f:
                json.dump(data, f)

        rs_state = os.path.join(self.tmp.name, "rs_find")
        os.makedirs(rs_state, exist_ok=True)
        with open(os.path.join(rs_state, "config.json"), "w", encoding="utf-8") as f:
            json.dump({"slots": [{"name": "slot1", "role": "code", "memory_gib": 20.4}], "models": {}}, f)

        env = dict(os.environ, LOCAILITY_STATE=rs_state, LOCAILITY_KIT=ROOT,
                   LOCAILITY_HARDWARE_JSON=self.hw_file, LOCAILITY_HF_FIXTURES=fx)

        def run_find(args_tail):
            return subprocess.run([self.rust, "find"] + args_tail, cwd=ROOT, env=env,
                                  capture_output=True, text=True)

        st = run_find(["status", "--json"])
        self.assertEqual(st.returncode, 0, st.stderr)
        sj = json.loads(st.stdout)
        self.assertTrue(sj["profile"])
        self.assertIn("memory_budget_gib", sj)

        caps = run_find(["caps", "--json"])
        self.assertEqual(caps.returncode, 0, caps.stderr)
        names = [c["name"] for c in json.loads(caps.stdout)]
        self.assertIn("code", names)

        for sub in (["installed", "--json"], ["pending", "--json"]):
            r = run_find(sub)
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(json.loads(r.stdout), [])

        need = run_find(["need", "code", "--json"])
        self.assertEqual(need.returncode, 0, need.stderr)
        nj = json.loads(need.stdout)
        self.assertEqual(nj["resolved"], ["code"])
        self.assertEqual(nj["candidates"]["code"][0]["id"], "acme/tiny-7B-GGUF")

        dry = run_find(["get", "acme/tiny-7B-GGUF", "--capability", "code"])
        self.assertEqual(dry.returncode, 0, dry.stderr)
        gated = run_find(["get", "acme/gated-7B", "--capability", "code"])
        self.assertEqual(gated.returncode, 3)

        # bin/llm-find execs the same binary with "find" prepended, so its status
        # must match the direct call; local_time is dropped (second-boundary race).
        launcher = os.path.join(ROOT, "bin", "llm-find")
        # Windows cannot execute an extensionless Python launcher directly.
        launcher_cmd = [sys.executable, launcher] if sys.platform == "win32" else [launcher]
        lf = subprocess.run(launcher_cmd + ["status", "--json"], cwd=ROOT, env=env,
                            capture_output=True, text=True)
        self.assertEqual(lf.returncode, 0, lf.stderr)
        drop_ts = lambda d: {k: v for k, v in d.items() if k != "local_time"}
        self.assertEqual(drop_ts(json.loads(lf.stdout)), drop_ts(sj))

    def test_mcp_list_and_pick_tier(self):
        # Tier inference and task resolution through the MCP surface: the gateway
        # points at an unused port (gateway-down path), and the synthetic repo
        # sources are never in the local HF cache, so require_downloaded falls
        # back to the full fitting pool.
        state = os.path.join(self.tmp.name, "mcp_state")
        os.makedirs(state, exist_ok=True)
        with open(os.path.join(state, "config.json"), "w", encoding="utf-8") as f:
            json.dump({
                "gateway": {"host": "127.0.0.1", "port": 1},
                "slots": [{"name": "slot1", "memory_gib": 20.4}],
                "models": {
                    "small-7b": {
                        "source": "acme/locaility-test-7b-instruct:Q4_K_M",
                        "memory_gib": 5.5,
                        "tags": ["triage", "summarize"],
                    },
                    "qwen4": {
                        "source": "acme/locaility-test-35b-a3b:UD-IQ4_XS",
                        "memory_gib": 18.5,
                        "tags": ["code", "reasoning", "triage"],
                    },
                },
            }, f)

        env = dict(os.environ, LOCAILITY_STATE=state, LOCAILITY_KIT=ROOT,
                   LOCAILITY_HARDWARE_JSON=self.hw_file,
                   HOME=self.home, USERPROFILE=self.home)
        reqs = "\n".join([
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                        "params": {"name": "locaility_list", "arguments": {}}}),
            json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                        "params": {"name": "locaility_pick", "arguments": {"task": "triage"}}}),
        ]) + "\n"
        mcp = subprocess.run([self.rust, "mcp", "--state-dir", state], cwd=ROOT, env=env,
                             input=reqs, capture_output=True, text=True)
        self.assertEqual(mcp.returncode, 0, mcp.stderr)
        lines = [json.loads(line) for line in mcp.stdout.strip().splitlines()]
        self.assertFalse(lines[0]["result"]["isError"], lines[0])
        listed = json.loads(lines[0]["result"]["content"][0]["text"])
        tiers = {m["name"]: m["tier"] for m in listed["models"]}
        self.assertEqual(tiers, {"qwen4": "large", "small-7b": "small"})
        self.assertFalse(lines[1]["result"]["isError"], lines[1])
        picked = json.loads(lines[1]["result"]["content"][0]["text"])
        self.assertEqual(picked["model"], "small-7b")
        self.assertEqual(picked["tier"], "small")

    def test_harness_list_select_and_sync_models(self):
        home = os.path.join(self.tmp.name, "home")
        state = os.path.join(self.tmp.name, "hstate")
        fake_bin = os.path.join(self.tmp.name, "fakebin")
        for d in (home, state, fake_bin):
            os.makedirs(d, exist_ok=True)
        fake = os.path.join(fake_bin, "opencode")
        with open(fake, "w", encoding="utf-8") as f:
            f.write("#!/bin/sh\nexit 0\n")
        os.chmod(fake, 0o755)

        def run_harness(args):
            env = dict(os.environ)
            env.update({
                "LOCAILITY_STATE": state,
                "LOCAILITY_KIT": ROOT,
                "LOCAILITY_HARDWARE_JSON": self.hw_file,
                "HOME": home,
                "PATH": fake_bin + os.pathsep + env.get("PATH", ""),
            })
            return subprocess.run([self.rust, "harness"] + args, cwd=ROOT, env=env,
                                  capture_output=True, text=True)

        lst = run_harness(["list", "--json"])
        self.assertEqual(lst.returncode, 0, lst.stderr)
        items = json.loads(lst.stdout)
        self.assertEqual([i["id"] for i in items], ["opencode", "goose", "crush", "cecli", "aider"])
        self.assertTrue(items[0]["installed"])
        self.assertTrue(items[0]["recommended"])
        self.assertFalse(items[4]["recommended"])

        oc_dir = os.path.join(home, ".config", "opencode")
        os.makedirs(oc_dir, exist_ok=True)
        oc_cfg = os.path.join(oc_dir, "opencode.json")
        with open(oc_cfg, "w", encoding="utf-8") as f:
            json.dump({"mcp": {"srv": True}}, f)

        sel = run_harness(["select", "opencode"])
        self.assertEqual(sel.returncode, 0, sel.stderr)
        with open(os.path.join(state, "config.json"), encoding="utf-8") as f:
            cfg = json.load(f)
        self.assertEqual(cfg["harness"]["id"], "opencode")
        with open(oc_cfg, encoding="utf-8") as f:
            oc = json.load(f)
        self.assertEqual(oc["mcp"], {"srv": True})
        self.assertEqual(oc["provider"]["locaility"]["options"]["baseURL"],
                         "http://127.0.0.1:18765/v1")
        baks = [n for n in os.listdir(oc_dir) if "locaility-bak" in n]
        self.assertEqual(len(baks), 1)

        # A new model appears; a dry-run sync must write nothing at all.
        cfg["models"] = {"newmodel": {"context": 8192}}
        with open(os.path.join(state, "config.json"), "w", encoding="utf-8") as f:
            json.dump(cfg, f)
        with open(oc_cfg, encoding="utf-8") as f:
            before = f.read()
        dry = run_harness(["sync-models", "--dry-run"])
        self.assertEqual(dry.returncode, 0, dry.stderr)
        with open(oc_cfg, encoding="utf-8") as f:
            self.assertEqual(f.read(), before)
        self.assertEqual([n for n in os.listdir(oc_dir) if "locaility-bak" in n], baks)

        # A real sync updates the model list in place and backs the file up again.
        real = run_harness(["sync-models"])
        self.assertEqual(real.returncode, 0, real.stderr)
        with open(oc_cfg, encoding="utf-8") as f:
            oc2 = json.load(f)
        self.assertIn("newmodel", oc2["provider"]["locaility"]["models"])
        self.assertEqual(len([n for n in os.listdir(oc_dir) if "locaility-bak" in n]), 2)


    def test_harness_migrate_capability_filtering_symlinks_and_secrets(self):
        home = os.path.join(self.tmp.name, "mhome")
        state = os.path.join(self.tmp.name, "mstate")
        for d in (home, state):
            os.makedirs(d, exist_ok=True)

        def run_harness(args):
            env = dict(os.environ)
            env.update({
                "LOCAILITY_STATE": state,
                "LOCAILITY_KIT": ROOT,
                "LOCAILITY_HARDWARE_JSON": self.hw_file,
                "HOME": home,
            })
            return subprocess.run([self.rust, "harness"] + args, cwd=ROOT, env=env,
                                  capture_output=True, text=True)

        # Plant source-platform files under the fake home. The secret value is
        # built at runtime so no literal token-like string lands in this repo.
        secret = "ghp_" + "a1b2c3d4e5f6g7h8i9j0"
        claude = os.path.join(home, ".claude")
        os.makedirs(os.path.join(claude, "skills", "native-skill"), exist_ok=True)
        os.makedirs(os.path.join(claude, "agents"), exist_ok=True)
        with open(os.path.join(claude, "CLAUDE.md"), "w", encoding="utf-8") as f:
            f.write("Claude user rules\n")
        with open(os.path.join(claude, "skills", "native-skill", "SKILL.md"), "w",
                  encoding="utf-8") as f:
            f.write("# Native\n")
        portable = os.path.join(home, ".codex", "skills", "portable-skill")
        os.makedirs(portable, exist_ok=True)
        with open(os.path.join(portable, "SKILL.md"), "w", encoding="utf-8") as f:
            f.write("# Portable\n")
        with open(os.path.join(claude, "agents", "reviewer.md"), "w", encoding="utf-8") as f:
            f.write("# Reviewer\n")
        with open(os.path.join(home, ".claude.json"), "w", encoding="utf-8") as f:
            json.dump({"mcpServers": {
                "github": {
                    "command": "npx",
                    "args": ["-y", "@modelcontextprotocol/server-github"],
                    "env": {"GITHUB_TOKEN": secret, "HOME_DIR": "/tmp"},
                },
                "locaility-gateway": {"command": "locaility-gateway", "args": ["mcp"]},
            }}, f)

        # --json without --yes is a dry run: report everything, write nothing,
        # and never leak the secret value.
        dry = run_harness(["migrate", "--to", "opencode", "--json"])
        self.assertEqual(dry.returncode, 0, dry.stderr)
        rep = json.loads(dry.stdout)
        self.assertEqual(rep["target"], "opencode")
        self.assertTrue(rep["dry_run"])
        self.assertEqual(rep["found"], {"rules": 1, "skills": 2, "mcp": 1, "agents": 1})
        self.assertNotIn(secret, dry.stdout)
        self.assertNotIn("ghp_", dry.stdout)
        oc_dir = os.path.join(home, ".config", "opencode")
        self.assertFalse(os.path.exists(os.path.join(oc_dir, "opencode.json")))
        self.assertFalse(os.path.exists(os.path.join(oc_dir, "AGENTS.md")))

        # Capability filtering: aider takes rules only, everything else skipped.
        aider = run_harness(["migrate", "--to", "aider", "--json"])
        self.assertEqual(aider.returncode, 0, aider.stderr)
        self.assertEqual(json.loads(aider.stdout)["skipped_categories"],
                         ["skills", "mcp", "agents"])

        # --from limits the scan to one platform (codex skills drop out).
        only = run_harness(["migrate", "--to", "opencode", "--from", "claude", "--json"])
        self.assertEqual(only.returncode, 0, only.stderr)
        self.assertEqual(json.loads(only.stdout)["found"],
                         {"rules": 1, "skills": 1, "mcp": 1, "agents": 1})

        # Real apply with --yes.
        real = run_harness(["migrate", "--to", "opencode", "--yes"])
        self.assertEqual(real.returncode, 0, real.stderr)
        self.assertNotIn(secret, real.stdout)

        oc_cfg = os.path.join(oc_dir, "opencode.json")
        with open(oc_cfg, encoding="utf-8") as f:
            oc = json.load(f)
        gh = oc["mcp"]["github"]
        self.assertEqual(gh["type"], "local")
        self.assertEqual(gh["environment"],
                         {"GITHUB_TOKEN": "{env:GITHUB_TOKEN}", "HOME_DIR": "/tmp"})
        self.assertNotIn("locaility-gateway", oc["mcp"])
        with open(oc_cfg, encoding="utf-8") as f:
            self.assertNotIn(secret, f.read())
        with open(os.path.join(oc_dir, "AGENTS.md"), encoding="utf-8") as f:
            rules = f.read()
        self.assertIn("Claude user rules", rules)
        self.assertIn("BEGIN locaility migrated-rules", rules)
        # Skills: portable is symlinked on Unix; Windows falls back to a copy
        # because directory symlinks need a privilege. native-skill is skipped
        # because opencode scans ~/.claude/skills natively.
        portable_dst = os.path.join(oc_dir, "skills", "portable-skill")
        if sys.platform == "win32":
            self.assertTrue(os.path.isdir(portable_dst))
            self.assertTrue(os.path.isfile(os.path.join(portable_dst, "SKILL.md")))
        else:
            self.assertTrue(os.path.islink(portable_dst))
        self.assertFalse(os.path.exists(os.path.join(oc_dir, "skills", "native-skill")))
        # Agents are copied.
        self.assertTrue(os.path.isfile(os.path.join(oc_dir, "agents", "reviewer.md")))

        # Re-running is idempotent: rules unchanged, no duplicate MCP entries.
        again = run_harness(["migrate", "--to", "opencode", "--yes"])
        self.assertEqual(again.returncode, 0, again.stderr)
        self.assertIn("rules unchanged", again.stdout)
        with open(oc_cfg, encoding="utf-8") as f:
            self.assertEqual(sorted(json.load(f)["mcp"]), ["github"])
        with open(os.path.join(oc_dir, "AGENTS.md"), encoding="utf-8") as f:
            self.assertEqual(f.read().count("BEGIN locaility migrated-rules"), 1)


    def test_setup_progressive_status_json_mark_and_update_gap_detection(self):
        state = os.path.join(self.tmp.name, "setup_state")
        os.makedirs(state, exist_ok=True)
        cfg_path = os.path.join(state, "config.json")
        # A legacy config: no gateway.idle_timeout_s, no harness, no setup
        # section, so every setup feature starts out unconfigured.
        legacy = {
            "runtime": "llamacpp",
            "profile": "llamacpp-single",
            "gateway": {"enabled": True, "host": "127.0.0.1", "port": 18765},
            "layout": {"id": "1", "name": "single slot", "context": 8192, "examples": []},
            "rules": {"iteration_level": "iterate", "max_rounds": 5},
            "slots": [],
            "models": {},
        }
        with open(cfg_path, "w", encoding="utf-8") as f:
            json.dump(legacy, f)

        env = dict(os.environ)
        env.update({
            "LOCAILITY_STATE": state,
            "LOCAILITY_KIT": ROOT,
            "LOCAILITY_HARDWARE_JSON": self.hw_file,
            "HOME": self.home,
            "USERPROFILE": self.home,
        })

        def run(args):
            return subprocess.run([self.rust] + args, cwd=ROOT, env=env,
                                  capture_output=True, text=True,
                                  stdin=subprocess.DEVNULL)

        # setup --json reports the registry in priority order with statuses.
        rep = run(["setup", "--json"])
        self.assertEqual(rep.returncode, 0, rep.stderr)
        data = json.loads(rep.stdout)
        self.assertEqual([i["id"] for i in data["items"]],
                         ["idle_timeout", "secret_guard", "cloud_send_backs", "service",
                          "harness", "harness_migrate"])
        self.assertEqual([i["status"] for i in data["items"]],
                         ["unconfigured"] * 6)
        self.assertEqual(data["unconfigured_count"], 6)
        self.assertFalse(data["reconfigure"])
        with open(os.path.join(ROOT, "VERSION"), encoding="utf-8") as f:
            self.assertEqual(data["version"], f.read().strip())

        # --mark records the status in config.json and backs the config up.
        mk = run(["setup", "--mark", "idle_timeout=skipped"])
        self.assertEqual(mk.returncode, 0, mk.stderr)
        with open(cfg_path, encoding="utf-8") as f:
            cfg = json.load(f)
        self.assertEqual(cfg["setup"]["idle_timeout"], "skipped")
        self.assertTrue([n for n in os.listdir(state)
                         if n.startswith("config.json.locaility-bak-")])

        # Invalid feature ids and statuses are rejected without writing.
        self.assertEqual(run(["setup", "--mark", "bogus=configured"]).returncode, 2)
        self.assertEqual(run(["setup", "--mark", "service=bogus"]).returncode, 2)

        # A dry-run --mark changes nothing on disk.
        dm = run(["setup", "--mark", "service=skipped", "--dry-run"])
        self.assertEqual(dm.returncode, 0, dm.stderr)
        with open(cfg_path, encoding="utf-8") as f:
            cfg = json.load(f)
        self.assertEqual(cfg["setup"], {"idle_timeout": "skipped"})

        # Skipped items drop out of the unconfigured count.
        rep2 = json.loads(run(["setup", "--json"]).stdout)
        self.assertEqual(rep2["items"][2]["status"], "unconfigured")
        self.assertEqual(rep2["unconfigured_count"], 5)

        # update --dry-run keeps the saved layout and rules and reports gaps.
        upd = run(["update", "--dry-run", "--gateway", "python",
                   "--no-rules", "--no-link"])
        self.assertEqual(upd.returncode, 0, upd.stderr)
        with open(cfg_path, encoding="utf-8") as f:
            after = json.load(f)
        self.assertEqual(after["layout"]["id"], "1")
        self.assertEqual(after["rules"], {"iteration_level": "iterate", "max_rounds": 5})
        self.assertIn("Unconfigured features", upd.stdout)
        self.assertIn("harness_migrate", upd.stdout)

    def test_tool_recipe_and_mcp_finder_parity(self):
        state = os.path.join(self.tmp.name, "tool_state")
        fixtures = os.path.join(self.tmp.name, "hf_fixtures")
        hub = os.path.join(self.tmp.name, "hf_hub")
        fake_bin = os.path.join(self.tmp.name, "fake_bin")
        for d in (state, fixtures, hub, fake_bin):
            os.makedirs(d, exist_ok=True)
        with open(os.path.join(state, "config.json"), "w", encoding="utf-8") as f:
            json.dump({
                "runtime": "llamacpp",
                "profile": "llamacpp-single",
                "finder": {"disk_margin_gib": 0.0, "large_download_gib": 50.0},
                "slots": [{"name": "slot1", "role": "general", "memory_gib": 20.4}],
                "models": {},
            }, f)

        # Fixture search + detail for a tool-kind capability (speech-to-text).
        repo = "acme/whisper-tiny"
        weight_bytes = b"w" * 1024
        for sort in ("downloads", "trendingScore"):
            with open(os.path.join(fixtures, f"search_automatic-speech-recognition__{sort}__none.json"), "w", encoding="utf-8") as f:
                json.dump([{"id": repo, "downloads": 12000, "likes": 400, "lastModified": "2026-12-01T00:00:00Z"}], f)
        with open(os.path.join(fixtures, "model_acme_whisper-tiny.json"), "w", encoding="utf-8") as f:
            json.dump({
                "id": repo,
                "gated": False,
                "downloads": 12000,
                "likes": 400,
                "lastModified": "2026-12-01T00:00:00Z",
                "siblings": [
                    {"rfilename": "model.safetensors", "size": len(weight_bytes)},
                    {"rfilename": "config.json", "size": 2},
                ],
            }, f)

        if sys.platform != "win32":
            uv_sh = os.path.join(fake_bin, "uv")
            with open(uv_sh, "w", encoding="utf-8") as f:
                f.write("#!/bin/sh\nif [ \"$1\" = \"venv\" ]; then\n  d=\"\"\n  for a in \"$@\"; do d=\"$a\"; done\n  mkdir -p \"$d/bin\"\n  printf '#!/bin/sh\\nexit 0\\n' > \"$d/bin/python\"\n  chmod +x \"$d/bin/python\"\nfi\nexit 0\n")
            os.chmod(uv_sh, 0o755)
            hf_sh = os.path.join(fake_bin, "hf")
            with open(hf_sh, "w", encoding="utf-8") as f:
                f.write("#!/usr/bin/env python3\nimport os\nsnap = os.path.join(os.environ['HF_HUB_CACHE'], 'models--acme--whisper-tiny', 'snapshots', 'main')\nos.makedirs(snap, exist_ok=True)\nwith open(os.path.join(snap, 'model.safetensors'), 'wb') as out:\n    out.write(b'w' * 1024)\nwith open(os.path.join(snap, 'config.json'), 'wb') as out:\n    out.write(b'{}')\n")
            os.chmod(hf_sh, 0o755)

        env = dict(os.environ)
        env.update({
            "LOCAILITY_STATE": state,
            "LOCAILITY_KIT": ROOT,
            "LOCAILITY_HARDWARE_JSON": self.hw_file,
            "LOCAILITY_HF_FIXTURES": fixtures,
            "HF_HUB_CACHE": hub,
            "HOME": self.home,
            "USERPROFILE": self.home,
        })
        if sys.platform != "win32":
            env["PATH"] = fake_bin + os.pathsep + env.get("PATH", "")

        # MCP tools/list, locaility_need, and locaility_find_get dry-run work end-to-end.
        mcp_reqs = "\n".join([
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/call",
                        "params": {"name": "locaility_need", "arguments": {"workload": "transcribe speech"}}}),
            json.dumps({"jsonrpc": "2.0", "id": 3, "method": "tools/call",
                        "params": {"name": "locaility_find_get", "arguments": {"repo": repo, "capability": "speech-to-text"}}}),
        ]) + "\n"
        mcp = subprocess.run([self.rust, "mcp", "--state-dir", state], cwd=ROOT, env=env,
                             input=mcp_reqs, capture_output=True, text=True)
        self.assertEqual(mcp.returncode, 0, mcp.stderr)
        lines = [json.loads(line) for line in mcp.stdout.strip().splitlines()]
        names = [t["name"] for t in lines[0]["result"]["tools"]]
        self.assertIn("locaility_need", names)
        self.assertIn("locaility_find_get", names)
        self.assertFalse(lines[1]["result"]["isError"], lines[1])
        need_data = json.loads(lines[1]["result"]["content"][0]["text"])
        self.assertIn("speech-to-text", need_data["resolved"])
        self.assertFalse(lines[2]["result"]["isError"], lines[2])
        get_data = json.loads(lines[2]["result"]["content"][0]["text"])
        self.assertEqual(get_data["kind"], "tool")
        self.assertFalse(get_data["downloaded"])

        if sys.platform != "win32":
            dl = subprocess.run(
                [self.rust, "find", "get", repo, "--capability", "speech-to-text",
                 "--pip", "faster-whisper", "--download"],
                cwd=ROOT, env=env, capture_output=True, text=True,
            )
            self.assertEqual(dl.returncode, 0, dl.stdout + dl.stderr)
            with open(os.path.join(state, "config.json"), encoding="utf-8") as f:
                cfg = json.load(f)
            self.assertIn("whisper-tiny", cfg["tools"])
            self.assertEqual(cfg["tools"]["whisper-tiny"]["runtime"], "python-venv")

    def test_doctor_errors_only_and_top(self):
        state = os.path.join(self.tmp.name, "doc_state")
        os.makedirs(state, exist_ok=True)
        with open(os.path.join(state, "config.json"), "w", encoding="utf-8") as f:
            json.dump({
                "runtime": "static",
                "profile": "cpu",
                "gateway": {"host": "127.0.0.1", "port": 19998},
                "slots": [],
                "models": {},
            }, f)

        # locaility doctor --json
        doc = self._run([self.rust, "doctor", "--json"], state)
        self.assertIn(doc.returncode, (0, 1), doc.stderr)
        payload = json.loads(doc.stdout)
        self.assertIn(payload["status"], ("ok", "warn", "fail"))
        ids = {c["id"] for c in payload["checks"]}
        self.assertTrue({"version_sync", "hardware_gpus", "sqlite_wal", "gateway_health"} <= ids)

        # llm-use run --errors-only --json extracts compiler/traceback errors cleanly
        log_path = os.path.join(state, "err.log")
        run_cmd = self._run([
            self.rust, "use", "run", "--keep-loaded", "--nice", "0",
            "--errors-only", "--json", "--log", log_path, "--",
            sys.executable, "-c",
            "import sys; print('noise line', flush=True); print('error[E0308]: mismatched types', file=sys.stderr, flush=True); sys.exit(1)",
        ], state)
        self.assertEqual(run_cmd.returncode, 1, run_cmd.stderr)
        run_data = json.loads(run_cmd.stdout)
        self.assertIn("error[E0308]: mismatched types", "\n".join(run_data["error_slice"]))
        self.assertNotIn("noise line", "\n".join(run_data["error_slice"]))

        # llm-use top --once exits 1 cleanly when gateway is down and parses --interval
        top = self._run([self.rust, "use", "top", "--once", "--interval", "1"], state)
        self.assertEqual(top.returncode, 1, top.stderr)
        self.assertIn("gateway DOWN", top.stdout)

    def test_bench_runs_records_sqlite_and_respects_promote(self):
        import socket
        import sqlite3
        import time
        import urllib.request
        from tests.fake_backend import FakeBackend

        with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
            s.bind(("127.0.0.1", 0))
            gw_port = s.getsockname()[1]

        fake = FakeBackend().start()
        state = os.path.join(self.tmp.name, "bench_state")
        os.makedirs(state, exist_ok=True)
        cfg_path = os.path.join(state, "config.json")
        with open(cfg_path, "w", encoding="utf-8") as f:
            json.dump({
                "runtime": "static",
                "profile": "cpu",
                "gateway": {"host": "127.0.0.1", "port": gw_port},
                "slots": [{"name": "slot1", "role": "general", "memory_gib": 10}],
                "models": {
                    "inc": {"memory_gib": 4, "url": fake.url, "roles": ["triage"]},
                    "chal": {"memory_gib": 4, "url": fake.url, "roles": []},
                },
            }, f)

        suite_path = os.path.join(self.tmp.name, "bench_suite.json")
        with open(suite_path, "w", encoding="utf-8") as f:
            json.dump({
                "roles": {
                    "triage": [
                        {
                            "id": "echo-check",
                            "prompt": "bench-token",
                            "verifier": {"type": "contains_all", "contains": ["echo:", "bench-token"]},
                        }
                    ]
                }
            }, f)

        gw = subprocess.Popen(
            [self.rust, "--config", cfg_path, "--state-dir", state],
            cwd=ROOT, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        try:
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                try:
                    with urllib.request.urlopen(f"http://127.0.0.1:{gw_port}/health", timeout=1) as r:
                        if r.status == 200:
                            break
                except OSError:
                    time.sleep(0.1)
            res = self._run([
                self.rust, "bench", "inc", "chal", "--role", "triage",
                "--suite", suite_path, "--promote", "--json",
            ], state)
            self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
            out = json.loads(res.stdout)
            self.assertEqual(out["role"], "triage")
            self.assertEqual(out["incumbent_stats"]["passed"], 1)
            self.assertEqual(out["challenger_stats"]["passed"], 1)
            self.assertIn(out["winner"], ("incumbent", "challenger"))
            self.assertEqual(out["promoted"], out["winner"] == "challenger")

            con = sqlite3.connect(os.path.join(state, "locaility.db"))
            try:
                rows = list(con.execute("SELECT role, incumbent, challenger, winner FROM benchmarks"))
            finally:
                con.close()
            self.assertEqual(len(rows), 1)
            self.assertEqual(rows[0][:3], ("triage", "inc", "chal"))
        finally:
            gw.terminate()
            gw.wait(timeout=5)
            fake.stop()

    def test_python_backup_parity_for_find_mcp_doctor_setup_and_errors_only(self):
        """Python backup matches Rust on llm-find, 10-tool MCP, doctor, setup, and run --errors-only."""
        st = os.path.join(self.tmp.name, "parity-py-rs")
        os.makedirs(st, exist_ok=True)
        env = dict(os.environ)
        env["LOCAILITY_STATE"] = st
        env["LOCAILITY_KIT"] = ROOT
        env["LOCAILITY_HARDWARE_JSON"] = self.hw_file
        env["HOME"] = self.home
        env["USERPROFILE"] = self.home
        py_env = dict(env, LOCAILITY_FORCE_PYTHON="1")

        # 1. llm-find caps parity
        py_caps = subprocess.run([sys.executable, os.path.join(ROOT, "bin", "llm-find"), "caps"],
                                 cwd=ROOT, env=py_env, capture_output=True, text=True, check=False)
        rs_caps = subprocess.run([self.rust, "find", "caps"],
                                 cwd=ROOT, env=env, capture_output=True, text=True, check=False)
        self.assertEqual(py_caps.returncode, 0, py_caps.stderr)
        self.assertEqual(rs_caps.returncode, 0, rs_caps.stderr)
        self.assertIn("code", py_caps.stdout)
        self.assertIn("code", rs_caps.stdout)

        # 2. MCP tools/list parity (both expose all 11 tools including locaility_need, locaility_log_errors & locaility_find_get)
        req = json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}) + "\n"
        py_mcp = subprocess.run([sys.executable, os.path.join(ROOT, "bin", "locaility-gateway"), "mcp"],
                                cwd=ROOT, input=req, env=py_env, capture_output=True, text=True, check=False)
        rs_mcp = subprocess.run([self.rust, "mcp"],
                                cwd=ROOT, input=req, env=env, capture_output=True, text=True, check=False)
        py_tools = {t["name"] for t in json.loads(py_mcp.stdout.splitlines()[0])["result"]["tools"]}
        rs_tools = {t["name"] for t in json.loads(rs_mcp.stdout.splitlines()[0])["result"]["tools"]}
        self.assertEqual(py_tools, rs_tools)
        self.assertIn("locaility_need", py_tools)
        self.assertIn("locaility_find_get", py_tools)

        # 3. doctor --json & setup --json parity
        py_doc = subprocess.run([sys.executable, os.path.join(ROOT, "bin", "locaility"), "doctor", "--json"],
                                cwd=ROOT, env=py_env, capture_output=True, text=True, check=False)
        rs_doc = subprocess.run([self.rust, "doctor", "--json"],
                                cwd=ROOT, env=env, capture_output=True, text=True, check=False)
        self.assertIn("checks", json.loads(py_doc.stdout))
        self.assertIn("checks", json.loads(rs_doc.stdout))

        py_setup = subprocess.run([sys.executable, os.path.join(ROOT, "bin", "locaility"), "setup", "--json"],
                                  cwd=ROOT, env=py_env, capture_output=True, text=True, check=False)
        rs_setup = subprocess.run([self.rust, "setup", "--json"],
                                  cwd=ROOT, env=env, capture_output=True, text=True, check=False)
        self.assertEqual(py_setup.returncode, 0, py_setup.stderr)
        self.assertEqual(rs_setup.returncode, 0, rs_setup.stderr)
        py_ids = [it["id"] for it in json.loads(py_setup.stdout)["items"]]
        rs_ids = [it["id"] for it in json.loads(rs_setup.stdout)["items"]]
        self.assertEqual(py_ids, rs_ids)

        # 3b. doctor output parity: same checks, statuses, and details.
        self.assertEqual(json.loads(py_doc.stdout)["checks"], json.loads(rs_doc.stdout)["checks"])
        self.assertEqual(json.loads(py_doc.stdout)["status"], json.loads(rs_doc.stdout)["status"])
        self.assertEqual(py_doc.returncode, rs_doc.returncode)

        # 3c. setup --json parity: same version, items, and counts (key order may differ).
        py_setup_j = json.loads(py_setup.stdout)
        rs_setup_j = json.loads(rs_setup.stdout)
        self.assertEqual(py_setup_j["version"], rs_setup_j["version"])
        self.assertEqual(py_setup_j["unconfigured_count"], rs_setup_j["unconfigured_count"])
        self.assertEqual(py_setup_j["items"], rs_setup_j["items"])

        # 3c2. rules check --json parity including --max-send-backs.
        for extra in ([], ["--max-send-backs", "0"]):
            py_rc = subprocess.run(
                [sys.executable, os.path.join(ROOT, "bin", "locaility"), "rules", "check", "--json"] + extra,
                cwd=ROOT, env=py_env, capture_output=True, text=True, check=False,
            )
            rs_rc = subprocess.run(
                [self.rust, "rules", "check", "--json"] + extra,
                cwd=ROOT, env=env, capture_output=True, text=True, check=False,
            )
            self.assertEqual(py_rc.returncode, rs_rc.returncode)
            self.assertEqual(json.loads(py_rc.stdout), json.loads(rs_rc.stdout))

        # 3d. llm-find status --json parity between the Python backup and Rust.
        lf = os.path.join(ROOT, "bin", "llm-find")
        lf_cmd = [sys.executable, lf] if sys.platform == "win32" else [lf]
        py_st = subprocess.run(lf_cmd + ["status", "--json"], cwd=ROOT,
                               env=dict(py_env, LOCAILITY_FORCE_PYTHON="1"), capture_output=True, text=True, check=False)
        rs_st = subprocess.run([self.rust, "find", "status", "--json"], cwd=ROOT,
                               env=env, capture_output=True, text=True, check=False)
        drop_ts = lambda d: {k: v for k, v in d.items() if k != "local_time"}
        self.assertEqual(drop_ts(json.loads(py_st.stdout)), drop_ts(json.loads(rs_st.stdout)))

        # 4. llm-use run --errors-only --json parity
        fail_cmd = [sys.executable, "-c", "import sys; print('Traceback (most recent call last):'); print('ValueError: boom'); sys.exit(1)"]
        py_run = subprocess.run(
            [sys.executable, os.path.join(ROOT, "bin", "llm-use"), "run", "--keep-loaded", "--nice", "0", "--json", "--errors-only", "--"] + fail_cmd,
            cwd=ROOT, env=py_env, capture_output=True, text=True, check=False,
        )
        rs_run = subprocess.run(
            [self.rust, "use", "run", "--keep-loaded", "--nice", "0", "--json", "--errors-only", "--"] + fail_cmd,
            cwd=ROOT, env=env, capture_output=True, text=True, check=False,
        )
        self.assertEqual(py_run.returncode, 1)
        self.assertEqual(rs_run.returncode, 1)
        self.assertTrue(any("ValueError: boom" in line for line in json.loads(py_run.stdout)["error_slice"]))
        self.assertTrue(any("ValueError: boom" in line for line in json.loads(rs_run.stdout)["error_slice"]))

    def test_find_unknown_flags_and_explain_parity(self):
        """Unknown llm-find flags exit 2 in Rust and the Python backup; --explain lines match."""
        fx = os.path.join(self.tmp.name, "fx_flags")
        os.makedirs(fx, exist_ok=True)
        model_doc = {
            "id": "acme/tiny-7B-GGUF",
            "pipeline_tag": "text-generation",
            "downloads": 50000,
            "likes": 120,
            "lastModified": "2026-12-01T00:00:00.000Z",
            "tags": ["gguf", "code"],
            "gguf": {"total": 7.0},
            "siblings": [{"rfilename": "tiny-7B.Q4_K_M.gguf", "size": 4 * (1024 ** 3)}],
        }
        for name, data in [
            ("search_text-generation__downloads__coder.json", [model_doc]),
            ("search_text-generation__trendingScore__coder.json", [model_doc]),
            ("model_acme_tiny-7B-GGUF.json", model_doc),
        ]:
            with open(os.path.join(fx, name), "w", encoding="utf-8") as f:
                json.dump(data, f)
        state = os.path.join(self.tmp.name, "flags_state")
        os.makedirs(state, exist_ok=True)
        with open(os.path.join(state, "config.json"), "w", encoding="utf-8") as f:
            json.dump({"slots": [{"name": "slot1", "role": "code", "memory_gib": 20.4}], "models": {}}, f)
        env = dict(os.environ, LOCAILITY_STATE=state, LOCAILITY_KIT=ROOT,
                   LOCAILITY_HARDWARE_JSON=self.hw_file, LOCAILITY_HF_FIXTURES=fx,
                   HOME=self.home, USERPROFILE=self.home)
        py_env = dict(env, LOCAILITY_FORCE_PYTHON="1")
        launcher = os.path.join(ROOT, "bin", "llm-find")

        def run_rs(args):
            return subprocess.run([self.rust, "find"] + args, cwd=ROOT, env=env,
                                  capture_output=True, text=True, check=False)

        def run_py(args):
            return subprocess.run([sys.executable, launcher] + args, cwd=ROOT, env=py_env,
                                  capture_output=True, text=True, check=False)

        bad = [
            ["status", "--bogus"], ["installed", "--bogus"], ["caps", "--bogus"],
            ["pending", "--bogus"], ["run-pending", "--bogus"], ["remove", "x", "--bogus"],
            ["need", "code", "--bogus"], ["status", "extra"], ["remove", "x", "y"],
        ]
        for args in bad:
            rs = run_rs(args)
            py = run_py(args)
            self.assertEqual(rs.returncode, 2, f"rust {args}: {rs.stdout}{rs.stderr}")
            self.assertEqual(py.returncode, 2, f"python {args}: {py.stdout}{py.stderr}")

        for args in (["status", "--json"], ["caps", "--json"], ["pending", "--json"]):
            self.assertEqual(run_rs(args).returncode, 0, args)

        rs = run_rs(["need", "code", "--explain"])
        py = run_py(["need", "code", "--explain"])
        self.assertEqual(rs.returncode, 0, rs.stderr)
        self.assertEqual(py.returncode, 0, py.stderr)
        self.assertIn("score ", rs.stdout)
        self.assertNotIn("Some(", rs.stdout)
        self.assertEqual(rs.stdout, py.stdout)

if __name__ == "__main__":
    unittest.main()
