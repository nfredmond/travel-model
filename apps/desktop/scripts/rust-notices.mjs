// Generate notices from Cargo's locked, offline Windows dependency graph.
// Node built-ins only. Includes build dependencies; excludes dev-only edges.
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, isAbsolute, join, relative, resolve, sep } from 'node:path';
import { fileURLToPath } from 'node:url';

const repo = resolve(dirname(fileURLToPath(import.meta.url)), '../../..');
const output = join(repo, 'licenses/Rust-crates.txt');
const lf = text => text.replace(/\r\n?/g, '\n');
const order = (a, b) => a < b ? -1 : a > b ? 1 : 0;
const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');

function reviewedNotices(noticesDir) {
  const manifest = JSON.parse(readFileSync(join(noticesDir, 'rust-upstream-notices.json'), 'utf8'));
  if (manifest.schemaVersion !== 1 || !Array.isArray(manifest.entries)) {
    throw new Error('Unsupported upstream notice manifest');
  }
  const entries = new Map();
  for (const entry of manifest.entries) {
    const key = `${entry.name} ${entry.version}`;
    if (entries.has(key)) throw new Error(`Duplicate upstream notice: ${key}`);
    if (!/^[a-f0-9]{40}$/.test(entry.revision) || !entry.files?.length) {
      throw new Error(`Incomplete upstream notice: ${key}`);
    }
    entries.set(key, entry);
  }
  return entries;
}

function upstreamFiles(p, dir, vcs, entry, noticesDir) {
  const key = `${p.name} ${p.version}`;
  if (p.repository !== entry.repository || p.license !== entry.license ||
      vcs?.git?.sha1 !== entry.revision || vcs?.path_in_vcs !== entry.pathInVcs) {
    throw new Error(`Upstream notice provenance mismatch: ${key}`);
  }
  const original = lf(readFileSync(join(dir, 'Cargo.toml.orig'), 'utf8'));
  if (sha256(original) !== entry.crateManifestSha256) {
    throw new Error(`Upstream crate manifest hash mismatch: ${key}`);
  }
  return entry.files.map(f => {
    const path = resolve(noticesDir, f.path);
    const rel = relative(noticesDir, path);
    if (!rel || isAbsolute(rel) || rel === '..' || rel.startsWith(`..${sep}`)) {
      throw new Error(`Upstream notice outside licenses directory: ${key}`);
    }
    const bytes = readFileSync(path);
    const blob = createHash('sha1').update(`blob ${bytes.length}\0`).update(bytes).digest('hex');
    if (sha256(bytes) !== f.sha256 || blob !== f.gitBlob) {
      throw new Error(`Upstream notice hash mismatch: ${key} ${f.path}`);
    }
    return { name: `${f.upstreamPath} (vendored upstream notice)`, text: lf(bytes.toString('utf8')),
      source: `${entry.repository}/blob/${entry.revision}/${f.upstreamPath}`, sha256: f.sha256 };
  });
}

function licenseFiles(dir, prefix = '', inLicenseDir = false) {
  const files = [];
  for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) => order(a.name, b.name))) {
    const name = join(prefix, entry.name);
    const match = /^(licen[cs]e|copying|notice)([._-]|$)/i.test(entry.name);
    if (entry.isDirectory()) {
      // Include nested third-party notices (not just a crate's top-level license).
      files.push(...licenseFiles(join(dir, entry.name), name, inLicenseDir || match));
    } else if (entry.isFile() && (match || inLicenseDir)) {
      files.push({ name: name.replaceAll('\\', '/'), text: lf(readFileSync(join(dir, entry.name), 'utf8')) });
    }
  }
  return files;
}

export function collect(metadata, noticesDir = join(repo, 'licenses')) {
  if (!metadata.resolve?.root) throw new Error('Cargo metadata has no root dependency graph');
  const reviewed = reviewedNotices(noticesDir);
  const nodes = new Map(metadata.resolve.nodes.map(n => [n.id, n]));
  const reachable = new Set();
  function visit(id) {
    if (reachable.has(id)) return;
    reachable.add(id);
    if (!nodes.has(id)) throw new Error(`Missing Cargo dependency node: ${id}`);
    for (const dep of nodes.get(id).deps) {
      if (dep.dep_kinds.some(k => k.kind !== 'dev')) visit(dep.pkg);
    }
  }
  visit(metadata.resolve.root);
  return metadata.packages.filter(p => reachable.has(p.id) && p.source).map(p => {
    if (!p.source.startsWith('registry+')) throw new Error(`Review non-registry dependency: ${p.id}`);
    if (!p.license) throw new Error(`No declared license: ${p.name} ${p.version}`);
    const dir = dirname(p.manifest_path);
    const files = licenseFiles(dir);
    if (p.license_file) {
      const path = resolve(dir, p.license_file);
      if (relative(dir, path).startsWith('..')) throw new Error(`License outside cached crate: ${p.name}`);
      const name = relative(dir, path).replaceAll('\\', '/');
      if (!files.some(f => f.name === name)) files.push({ name, text: lf(readFileSync(path, 'utf8')) });
    }
    let fallback = null;
    if (p.name === 'selectors' && p.version === '0.38.0' && files.length === 0) {
      const header = lf(readFileSync(join(dir, 'lib.rs'), 'utf8')).split('\n').slice(0, 3).join('\n');
      if (!header.includes('Mozilla Public') || !header.includes('License, v. 2.0')) {
        throw new Error('selectors MPL header changed; review its notice');
      }
      const donor = metadata.packages.find(q => q.name === 'cssparser' && q.version === '0.37.0');
      if (!donor) throw new Error('Cached cssparser MPL text not found');
      fallback = 'MPL-2.0 text copied from cssparser 0.37.0/LICENSE; selectors ships its MPL header only.';
      files.push({ name: 'lib.rs (license header)', text: header });
      files.push({ name: 'cssparser 0.37.0/LICENSE (MPL-2.0 text)', text: lf(readFileSync(join(dirname(donor.manifest_path), 'LICENSE'), 'utf8')) });
    }
    const vcsPath = join(dir, '.cargo_vcs_info.json');
    const vcs = existsSync(vcsPath) ? JSON.parse(readFileSync(vcsPath, 'utf8')) : null;
    const upstream = reviewed.get(`${p.name} ${p.version}`);
    if (upstream) files.push(...upstreamFiles(p, dir, vcs, upstream, noticesDir));
    return { name: p.name, version: p.version, license: p.license, authors: p.authors,
      repository: p.repository, revision: vcs?.git?.sha1, files, fallback };
  }).sort((a, b) => order(`${a.name} ${a.version}`, `${b.name} ${b.version}`));
}

export function render(entries) {
  const missing = entries.filter(e => e.files.length === 0);
  const lines = [
    'Rust dependency notices for the Windows x64 desktop package', '',
    'Generated by apps/desktop/scripts/rust-notices.mjs. Do not edit by hand.',
    'Sources: locked Cargo metadata for x86_64-pc-windows-msvc, cached crate files,',
    'and reviewed commit-pinned upstream notices in licenses/rust-upstream/.',
    'Includes dependencies reachable from the desktop root, including build tools and',
    'procedural macros. Excludes dev-only edges. This is a conservative source inventory,',
    'not a claim that every listed crate contributes code to the executable.',
    'License files are copied as supplied, with LF line endings. All offered license',
    'texts and nested third-party notices found in the cached crates are retained.',
    'Crate archives provide the corresponding source at the versioned URLs below.',
    'The MPL entries require source availability for their covered files.',
    'This inventory does not cover the Rust toolchain, Windows, WebView2 runtime,',
    'installer bootstrapper, or npm packages. See the other shipped notices.', '',
    `Crates: ${entries.length}`, `Entries with no local license text: ${missing.length}`,
    ...missing.map(e => `  ${e.name} ${e.version} (${e.license}): metadata only; obtain upstream notice before public distribution.`), '',
    ...entries.map(e => `  ${e.name} ${e.version} (${e.license})`),
  ];
  for (const e of entries) {
    lines.push('', '='.repeat(80), `Crate: ${e.name} ${e.version}`, `Declared license: ${e.license}`,
      `Authors (Cargo metadata): ${(e.authors ?? []).join('; ') || 'not supplied'}`,
      `Repository: ${e.repository || 'not supplied'}`, `Source archive: https://crates.io/api/v1/crates/${e.name}/${e.version}/download`);
    if (e.revision) lines.push(`Source revision (crate metadata): ${e.revision}`);
    if (e.fallback) lines.push(e.fallback);
    if (!e.files.length) lines.push('NO LOCAL LICENSE TEXT. Only the declaration above is available.');
    for (const f of e.files) {
      lines.push('-'.repeat(80), `File: ${f.name}`);
      if (f.source) lines.push(`Upstream source: ${f.source}`, `Source SHA-256: ${f.sha256}`);
      lines.push('', f.text.replace(/\n+$/, ''));
    }
  }
  return lines.join('\n') + '\n';
}

function inlineNotices() {
  const lines = ['', '='.repeat(80), 'Notices retained in this repository\'s ported Rust source',
    'These notices also apply to the shipped binary. Text below removes Rust',
    'documentation prefixes and retains the notice contents.', ''];
  for (const name of ['crates/tm-net/src/heap.rs', 'crates/tm-net/src/vdf.rs']) {
    const source = lf(readFileSync(join(repo, name), 'utf8'));
    const match = /\/\/! ```text\n([\s\S]*?)\/\/! ```/.exec(source);
    if (!match || !match[1].includes('Copyright')) throw new Error(`Ported notice not found: ${name}`);
    lines.push(`Source file: ${name}`, '', match[1].replace(/^\/\/! ?/gm, '').trimEnd(), '');
  }
  return lines.join('\n') + '\n';
}

function main() {
  const args = process.argv.slice(2);
  if (args.some(a => !['--check', '--require-complete'].includes(a))) throw new Error('Options: --check, --require-complete');
  const result = spawnSync('cargo', ['metadata', '--locked', '--offline', '--format-version', '1',
    '--filter-platform', 'x86_64-pc-windows-msvc', '--manifest-path', join(repo, 'apps/desktop/src-tauri/Cargo.toml')],
    { encoding: 'utf8', maxBuffer: 64 * 1024 * 1024, cwd: repo });
  if (result.error || result.status !== 0) throw new Error(result.error?.message || result.stderr);
  const entries = collect(JSON.parse(result.stdout));
  const text = render(entries) + inlineNotices();
  if (args.includes('--check')) {
    if (!existsSync(output) || !readFileSync(output).equals(Buffer.from(text))) throw new Error('licenses/Rust-crates.txt is missing or stale; run node apps/desktop/scripts/rust-notices.mjs');
  } else writeFileSync(output, text);
  const missing = entries.filter(e => !e.files.length);
  console.log(`Rust notices: ${entries.length} crates, ${missing.length} missing local license texts.`);
  if (missing.length) {
    console.warn(`License follow-up: ${missing.map(e => `${e.name} ${e.version}`).join(', ')}`);
    if (args.includes('--require-complete')) throw new Error('Public distribution blocked by missing license texts');
  }
}
if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try { main(); } catch (error) { console.error(`rust-notices: ${error.message}`); process.exitCode = 1; }
}
