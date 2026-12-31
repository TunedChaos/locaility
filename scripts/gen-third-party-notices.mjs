// scripts/gen-third-party-notices.mjs
// SPDX-License-Identifier: AGPL-3.0-or-later
// Deterministic zero-Python generator and drift checker for THIRD_PARTY_NOTICES.md,
// the ATTRIBUTIONS.md cataloged-harnesses table, and catalog licensing fields in
// rules/harnesses.json and rules/model_profiles.json.

import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

const ALLOWED_MODEL_LICENSES = new Set([
  'apache-2.0', 'mit', 'bsd-2-clause', 'bsd-3-clause', 'cc0-1.0', 'unlicense', 'zlib',
  'cc-by-4.0', 'cc-by-sa-4.0', 'cc-by-nc-4.0', 'cc-by-nc-sa-4.0',
  'llama3', 'llama3.1', 'llama3.2', 'llama3.3', 'llama4',
  'gemma', 'tongyi-qianwen', 'deepseek', 'mistral-research',
  'nvidia-open-model', 'msr', 'falcon-tii', 'rail-m', 'rail-nc',
  'proprietary-api', 'custom-review',
]);
const ALLOWED_COMMERCIAL = new Set([
  'allowed', 'threshold_or_conditions', 'non_commercial', 'proprietary_api', 'custom_review',
]);
const ALLOWED_REDIST = new Set(['permissive', 'with_notice', 'restricted', 'prohibited']);

const RUNTIME_FRONTEND_PKGS = new Set([
  'svelte',
  '@sveltejs/kit',
  'tailwindcss',
  'daisyui',
]);

export function sanitizeCell(raw) {
  const s = String(raw ?? '')
    .replace(/[\u0000-\u001f\u007f]/g, ' ')
    .replace(/[\u2013\u2014]/g, '-')
    .replace(/\|/g, '\\|')
    .replace(/\s+/g, ' ')
    .trim();
  if (/\/home\/[a-z]|\/Users\/[a-zA-Z]/i.test(s)) {
    throw new Error(`scrub violation in metadata cell: ${s}`);
  }
  return s || '-';
}

function stripAuthorEmails(authors) {
  if (!Array.isArray(authors) || authors.length === 0) return '-';
  const cleaned = authors
    .map((a) => String(a).replace(/<[^>]*>/g, '').trim())
    .filter(Boolean)
    .slice(0, 3);
  if (cleaned.length === 0) return '-';
  const suffix = authors.length > 3 ? ' et al.' : '';
  return sanitizeCell(`${cleaned.join(', ')}${suffix}`);
}

export function validateCatalogs(rootDir = ROOT) {
  const errs = [];
  const harnessesPath = path.join(rootDir, 'rules', 'harnesses.json');
  const harnessesObj = JSON.parse(fs.readFileSync(harnessesPath, 'utf8'));
  const harnesses = Array.isArray(harnessesObj.harnesses) ? harnessesObj.harnesses : [];
  if (harnesses.length === 0) errs.push('rules/harnesses.json: empty harnesses list');

  for (const h of harnesses) {
    const lic = h.licensing;
    if (!lic || typeof lic !== 'object') {
      errs.push(`rules/harnesses.json (${h.id}): missing licensing block`);
      continue;
    }
    if (typeof lic.spdx_id !== 'string' || !lic.spdx_id.trim()) {
      errs.push(`rules/harnesses.json (${h.id}): licensing.spdx_id required`);
    }
    if (typeof lic.copyright_owner !== 'string' || !lic.copyright_owner.trim()) {
      errs.push(`rules/harnesses.json (${h.id}): licensing.copyright_owner required`);
    }
    if (lic.redistribution_policy !== 'user_fetched_only') {
      errs.push(`rules/harnesses.json (${h.id}): licensing.redistribution_policy must be "user_fetched_only"`);
    }
    const cls = h.rubric && h.rubric.license_class;
    const isCopyleftOrSpecial =
      cls !== 'open_source' ||
      String(lic.spdx_id || '').startsWith('AGPL') ||
      String(lic.spdx_id || '').startsWith('GPL');
    if (isCopyleftOrSpecial && (typeof lic.tos_notice !== 'string' || !lic.tos_notice.trim())) {
      errs.push(`rules/harnesses.json (${h.id}): non-permissive harness requires licensing.tos_notice`);
    }
  }

  const profilesPath = path.join(rootDir, 'rules', 'model_profiles.json');
  const profilesObj = JSON.parse(fs.readFileSync(profilesPath, 'utf8'));
  const profiles = profilesObj.profiles || {};
  for (const [pat, entry] of Object.entries(profiles)) {
    const lic = entry.licensing;
    if (!lic || typeof lic !== 'object') {
      errs.push(`rules/model_profiles.json (${pat}): missing licensing block`);
      continue;
    }
    if (!ALLOWED_MODEL_LICENSES.has(lic.license_id)) {
      errs.push(`rules/model_profiles.json (${pat}): invalid license_id "${lic.license_id}"`);
    }
    if (!ALLOWED_COMMERCIAL.has(lic.commercial_use)) {
      errs.push(`rules/model_profiles.json (${pat}): invalid commercial_use "${lic.commercial_use}"`);
    }
    if (!ALLOWED_REDIST.has(lic.redistribution)) {
      errs.push(`rules/model_profiles.json (${pat}): invalid redistribution "${lic.redistribution}"`);
    }
    if (typeof lic.attribution_required !== 'boolean') {
      errs.push(`rules/model_profiles.json (${pat}): attribution_required boolean required`);
    }
  }

  return { errs, harnesses };
}

export function renderHarnessAttributionsBlock(harnesses) {
  const lines = [
    '<!-- BEGIN HARNESS_ATTRIBUTIONS -->',
    '| Harness ID | Name | Tier | Upstream Repository | Publisher / Copyright | License | Boundary |',
    '|---|---|---|---|---|---|---|',
  ];
  for (const h of harnesses) {
    const name = sanitizeCell(h.name || h.id);
    const tier = sanitizeCell(h.tier || 'verified');
    const repo = h.source_repo
      ? `[${sanitizeCell(h.source_repo)}](https://github.com/${sanitizeCell(h.source_repo)})`
      : '-';
    const lic = h.licensing || {};
    const owner = sanitizeCell(lic.copyright_owner || h.source_repo || '-');
    const spdx = `\`${sanitizeCell(lic.spdx_id || 'Unknown')}\``;
    const boundary = lic.tos_notice
      ? 'User-fetched subprocess (subject to upstream license/ToS)'
      : 'User-fetched subprocess (not bundled)';
    lines.push(`| \`${sanitizeCell(h.id)}\` | ${name} | \`${tier}\` | ${repo} | ${owner} | ${spdx} | ${boundary} |`);
  }
  lines.push('<!-- END HARNESS_ATTRIBUTIONS -->');
  return lines.join('\n');
}

function loadCargoPackages(rootDir) {
  const manifest = path.join(rootDir, 'gateway', 'Cargo.toml');
  const raw = execFileSync(
    'cargo',
    ['metadata', '--format-version', '1', '--locked', '--manifest-path', manifest],
    { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 },
  );
  const meta = JSON.parse(raw);
  const ws = new Set(meta.workspace_members || []);
  const seen = new Map();
  for (const p of meta.packages || []) {
    if (ws.has(p.id)) continue;
    const key = `${p.name}@${p.version}`;
    if (!seen.has(key)) {
      seen.set(key, {
        name: p.name,
        version: p.version,
        license: p.license || 'UNKNOWN',
        repository: p.repository || '',
        authors: stripAuthorEmails(p.authors),
      });
    }
  }
  return [...seen.values()].sort((a, b) =>
    a.name === b.name ? a.version.localeCompare(b.version) : a.name.localeCompare(b.name),
  );
}

function loadDashboardPackages(rootDir) {
  const lockPath = path.join(rootDir, 'dashboard', 'package-lock.json');
  const lock = JSON.parse(fs.readFileSync(lockPath, 'utf8'));
  const runtime = [];
  const tooling = [];
  for (const [pkgPath, info] of Object.entries(lock.packages || {})) {
    if (!pkgPath) continue;
    const name = pkgPath.replace(/^.*node_modules\//, '');
    const item = {
      name,
      version: info.version || '-',
      license: info.license || 'UNKNOWN',
    };
    if (RUNTIME_FRONTEND_PKGS.has(name)) runtime.push(item);
    else tooling.push(item);
  }
  const cmp = (a, b) =>
    a.name === b.name ? a.version.localeCompare(b.version) : a.name.localeCompare(b.name);
  const dedup = (arr) => {
    const m = new Map();
    for (const x of arr.sort(cmp)) m.set(`${x.name}@${x.version}`, x);
    return [...m.values()];
  };
  return { runtime: dedup(runtime), tooling: dedup(tooling) };
}

export function renderThirdPartyNotices(rootDir = ROOT) {
  const crates = loadCargoPackages(rootDir);
  const js = loadDashboardPackages(rootDir);

  const lines = [
    '# Third-Party Software Notices',
    '',
    '`SPDX-License-Identifier: Apache-2.0`',
    '',
    'This file lists third-party open-source software libraries compiled or bundled into prebuilt **LocAIlity** binaries (`locaility-gateway` and its embedded static Dashboard frontend). It is generated deterministically by `scripts/gen-third-party-notices.mjs` and verified in CI.',
    '',
    '- For external datasets, intelligence feeds, user-space coding harnesses, inference runtimes, and open-weight model family notices, see [ATTRIBUTIONS.md](ATTRIBUTIONS.md).',
    '- For LocAIlity dual-licensing terms and warranty disclaimers, see [NOTICE](NOTICE), [LICENSE](LICENSE), [LICENSE-APACHE](LICENSE-APACHE), and [DISCLAIMER.md](DISCLAIMER.md).',
    '',
    '## Multi-Licensing Election & Permissive Supply-Chain Policy',
    '',
    'Every third-party dependency compiled into `locaility-gateway` is verified in CI by `cargo-deny check licenses` against a strict permissive-only allowlist (`gateway/deny.toml`). Where a dependency offers a disjunctive dual or triple license (for example `MIT OR Apache-2.0`, `Apache-2.0 OR BSL-1.0`, or `MIT OR Apache-2.0 OR LGPL-2.1-or-later`), Tuned Chaos LLC elects the permissive **MIT** or **Apache-2.0** license option.',
    '',
    '## 1. Bundled C Libraries',
    '',
    '| Component | Source | License | Notes |',
    '|---|---|---|---|',
    '| SQLite (amalgamation via `libsqlite3-sys` / `rusqlite` `bundled`) | [https://sqlite.org](https://sqlite.org) | Public Domain ([https://sqlite.org/copyright.html](https://sqlite.org/copyright.html)) | Dedicated to the public domain by D. Richard Hipp and contributors |',
    '',
    `## 2. Rust Gateway Dependencies (${crates.length} Resolved Crates)`,
    '',
    '| Crate | Version | SPDX License Expression | Authors / Maintainers | Upstream Repository |',
    '|---|---|---|---|---|',
  ];

  for (const c of crates) {
    const repo = c.repository
      ? `[${sanitizeCell(c.repository.replace(/^https?:\/\//, ''))}](${sanitizeCell(c.repository)})`
      : '-';
    lines.push(
      `| \`${sanitizeCell(c.name)}\` | \`${sanitizeCell(c.version)}\` | \`${sanitizeCell(c.license)}\` | ${c.authors} | ${repo} |`,
    );
  }

  lines.push(
    '',
    `## 3. Embedded Dashboard Frontend Runtime Libraries (${js.runtime.length} Direct Runtime Packages)`,
    '',
    'The SvelteKit static bundle embedded at build time includes runtime client code and CSS styles from the following permissive packages:',
    '',
    '| Package | Version | SPDX License | Registry |',
    '|---|---|---|---|',
  );

  for (const p of js.runtime) {
    lines.push(
      `| \`${sanitizeCell(p.name)}\` | \`${sanitizeCell(p.version)}\` | \`${sanitizeCell(p.license)}\` | [npmjs.com/package/${sanitizeCell(p.name)}](https://www.npmjs.com/package/${sanitizeCell(p.name)}) |`,
    );
  }

  lines.push(
    '',
    `## 4. Dashboard Build-Time Toolchain Inventory (${js.tooling.length} Lockfile Dev Packages)`,
    '',
    'The packages below are development-time compiler, minifier, and type-checking tools from `dashboard/package-lock.json` (`devDependencies`). Build-time tools (including `MPL-2.0` CSS minifier binaries such as `lightningcss`) are invoked only during static asset compilation and are not linked into or distributed inside `locaility-gateway` binaries.',
    '',
    '| Package | Version | SPDX License |',
    '|---|---|---|',
  );

  for (const p of js.tooling) {
    lines.push(`| \`${sanitizeCell(p.name)}\` | \`${sanitizeCell(p.version)}\` | \`${sanitizeCell(p.license)}\` |`);
  }

  lines.push(
    '',
    '## 5. Standard Permissive License References',
    '',
    '- **Apache-2.0 / Apache-2.0 WITH LLVM-exception:** Full text included in [LICENSE-APACHE](LICENSE-APACHE) and [https://spdx.org/licenses/Apache-2.0.html](https://spdx.org/licenses/Apache-2.0.html) ([LLVM-exception](https://spdx.org/licenses/LLVM-exception.html)).',
    '- **MIT:** [https://spdx.org/licenses/MIT.html](https://spdx.org/licenses/MIT.html) (provided "AS IS" without warranty of any kind; upstream copyright notices preserved per crate/package repository above).',
    '- **BSD-2-Clause & BSD-3-Clause:** [https://spdx.org/licenses/BSD-2-Clause.html](https://spdx.org/licenses/BSD-2-Clause.html) and [https://spdx.org/licenses/BSD-3-Clause.html](https://spdx.org/licenses/BSD-3-Clause.html).',
    '- **ISC & 0BSD:** [https://spdx.org/licenses/ISC.html](https://spdx.org/licenses/ISC.html) and [https://spdx.org/licenses/0BSD.html](https://spdx.org/licenses/0BSD.html).',
    '- **Zlib:** [https://spdx.org/licenses/Zlib.html](https://spdx.org/licenses/Zlib.html).',
    '- **Unicode-3.0:** [https://spdx.org/licenses/Unicode-3.0.html](https://spdx.org/licenses/Unicode-3.0.html).',
    '- **BSL-1.0:** [https://spdx.org/licenses/BSL-1.0.html](https://spdx.org/licenses/BSL-1.0.html).',
    '- **Unlicense:** [https://spdx.org/licenses/Unlicense.html](https://spdx.org/licenses/Unlicense.html).',
    '',
  );

  return lines.join('\n');
}

function syncAttributionsText(attrText, harnesses) {
  const startMarker = '<!-- BEGIN HARNESS_ATTRIBUTIONS -->';
  const endMarker = '<!-- END HARNESS_ATTRIBUTIONS -->';
  const sIdx = attrText.indexOf(startMarker);
  const eIdx = attrText.indexOf(endMarker);
  if (sIdx === -1 || eIdx === -1 || eIdx < sIdx) {
    throw new Error('ATTRIBUTIONS.md is missing HARNESS_ATTRIBUTIONS markers');
  }
  const replacement = renderHarnessAttributionsBlock(harnesses);
  return `${attrText.slice(0, sIdx)}${replacement}${attrText.slice(eIdx + endMarker.length)}`;
}

const isMain = process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isMain) {
  const checkOnly = process.argv.includes('--check');
  const { errs, harnesses } = validateCatalogs(ROOT);
  if (errs.length > 0) {
    for (const e of errs) console.error(`gen-third-party-notices: ERROR: ${e}`);
    process.exit(1);
  }

  const attrPath = path.join(ROOT, 'ATTRIBUTIONS.md');
  const curAttr = fs.readFileSync(attrPath, 'utf8');
  const nextAttr = syncAttributionsText(curAttr, harnesses);

  const tpnPath = path.join(ROOT, 'THIRD_PARTY_NOTICES.md');
  const nextTpn = renderThirdPartyNotices(ROOT);

  if (checkOnly) {
    let drift = false;
    if (curAttr !== nextAttr) {
      console.error('gen-third-party-notices: DRIFT in ATTRIBUTIONS.md harness table (run: node ./scripts/gen-third-party-notices.mjs --write)');
      drift = true;
    }
    const curTpn = fs.existsSync(tpnPath) ? fs.readFileSync(tpnPath, 'utf8') : '';
    if (curTpn !== nextTpn) {
      console.error('gen-third-party-notices: DRIFT in THIRD_PARTY_NOTICES.md (run: node ./scripts/gen-third-party-notices.mjs --write)');
      drift = true;
    }
    if (drift) process.exit(1);
    console.log(`third-party-notices: ok (${harnesses.length} harnesses, catalog licensing valid, notices in sync)`);
    process.exit(0);
  }

  fs.writeFileSync(attrPath, nextAttr, 'utf8');
  fs.writeFileSync(tpnPath, nextTpn, 'utf8');
  console.log(`third-party-notices: wrote THIRD_PARTY_NOTICES.md and updated ATTRIBUTIONS.md (${harnesses.length} harnesses)`);
}
