// Node built-ins only. All destructive controls use fresh scratch copies.
// Run from any directory: node --test apps/desktop/scripts/rust-notices.test.mjs
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { appendFileSync, cpSync, mkdirSync, mkdtempSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import { collect, render } from './rust-notices.mjs';

const repo = resolve(dirname(fileURLToPath(import.meta.url)), '../../..');
const evidence = join(repo, 'target/review-licenses');
mkdirSync(evidence, { recursive: true });
const scratch = mkdtempSync(join(evidence, 'notice-tests-'));
const log = join(scratch, 'results.txt');
const record = text => appendFileSync(log, text + '\n');
const source = readFileSync(join(repo, 'apps/desktop/scripts/rust-notices.mjs'), 'utf8');
const originalRegistry = JSON.parse(readFileSync(join(repo, 'licenses/rust-upstream-notices.json'), 'utf8'));

function fixture(name) {
  const root = join(scratch, name);
  const licenses = join(root, 'licenses');
  mkdirSync(root, { recursive: true });
  cpSync(join(repo, 'licenses'), licenses, { recursive: true });
  const registryFile = join(licenses, 'rust-upstream-notices.json');
  const registry = structuredClone(originalRegistry);
  const save = () => writeFileSync(registryFile, JSON.stringify(registry) + '\n');
  return { root, licenses, registry, save };
}

function graphFixture() {
  const root = join(scratch, 'graph-crate');
  mkdirSync(root, { recursive: true });
  writeFileSync(join(root, 'LICENSE'), 'fixture license\n');
  mkdirSync(join(root, 'nested/third-party'), { recursive: true });
  writeFileSync(join(root, 'nested/third-party/NOTICE'), 'nested notice\n');
  const pkg = id => ({ id, name: id, version: '1.0.0', source: 'registry+fixture',
    license: 'MIT', manifest_path: join(root, 'Cargo.toml'), authors: [] });
  const dep = (id, kind) => ({ pkg: id, dep_kinds: [{ kind }] });
  return { packages: [{ id: 'root', source: null }, ...['runtime', 'build', 'dev'].map(pkg)],
    resolve: { root: 'root', nodes: [{ id: 'root', deps: [dep('runtime', null), dep('build', 'build'), dep('dev', 'dev')] },
      ...['runtime', 'build', 'dev'].map(id => ({ id, deps: [] }))] } };
}

test('graph controls retain runtime, build, nested notices, and all existing rejection checks', () => {
  const m = graphFixture();
  assert.deepEqual(collect(m).map(e => e.name), ['build', 'runtime']);
  assert(collect(m)[0].files.some(f => f.text === 'nested notice\n'));
  const noOp = structuredClone(m);
  noOp.unknown = 'unrelated metadata';
  assert.equal(render(collect(noOp)), render(collect(m)));
  noOp.resolve.nodes = noOp.resolve.nodes.filter(n => n.id !== 'dev');
  assert.equal(render(collect(noOp)), render(collect(m)));
  record('SURVIVED: unrelated metadata and absent unreachable dev node');
  const runtime = structuredClone(m);
  runtime.resolve.nodes[0].deps[2].dep_kinds[0].kind = null;
  assert(collect(runtime).some(e => e.name === 'dev'));
  record('DETECTED: dev edge changed to runtime enters inventory');
  for (const [name, mutate, expected] of [
    ['missing graph', a => delete a.resolve, /no root dependency graph/],
    ['missing reachable node', a => { a.resolve.nodes = a.resolve.nodes.filter(n => n.id !== 'runtime'); }, /Missing Cargo dependency node/],
    ['absent license', a => { a.packages[1].license = null; }, /No declared license/],
    ['git source', a => { a.packages[1].source = 'git+fixture'; }, /Review non-registry dependency/],
  ]) {
    const a = structuredClone(m);
    mutate(a);
    assert.throws(() => collect(a), expected);
    record(`KILLED: ${name}`);
  }
});

test('reviewed upstream notices verify cached provenance and reject each damaged field', () => {
  for (const [index, entry] of originalRegistry.entries.entries()) {
    const f = fixture(`upstream-${index}`);
    const dir = join(f.root, 'crate');
    mkdirSync(dir);
    // These fixtures verify the guards independently of Cargo's shared cache.
    // The positive CLI test below also verifies all four against the real cache.
    // Bind a synthetic manifest to an independently hashed record.
    const manifest = '[package]\nname = "fixture"\n';
    writeFileSync(join(dir, 'Cargo.toml.orig'), manifest);
    f.registry.entries[index].crateManifestSha256 = createHash('sha256').update(manifest).digest('hex');
    f.save();
    const vcs = { git: { sha1: entry.revision }, path_in_vcs: entry.pathInVcs };
    const vcsFile = join(dir, '.cargo_vcs_info.json');
    const saveVcs = () => writeFileSync(vcsFile, JSON.stringify(vcs));
    saveVcs();
    const p = { id: 'crate', name: entry.name, version: entry.version, source: 'registry+fixture',
      repository: entry.repository, license: entry.license, manifest_path: join(dir, 'Cargo.toml') };
    const m = { packages: [p], resolve: { root: p.id, nodes: [{ id: p.id, deps: [] }] } };
    const result = collect(m, f.licenses);
    assert.equal(result[0].files.length, 1);
    assert(result[0].files[0].text.includes(index === 0 ? '2016 Dropbox, Inc.' : '2021 Bill Avery'));
    assert(result[0].files[0].source.includes(entry.revision));
    // A packaged license that appears later must also survive, not replace the reviewed notice.
    writeFileSync(join(dir, 'LICENSE'), 'new packaged license\n');
    assert(collect(m, f.licenses)[0].files.some(x => x.text === 'new packaged license\n'));
    record(`PASS: exact upstream notice and additional cached text retained for ${entry.name}`);
    vcs.git.sha1 = '0'.repeat(40);
    saveVcs();
    assert.throws(() => collect(m, f.licenses), /provenance mismatch/);
    vcs.git.sha1 = entry.revision;
    vcs.path_in_vcs = 'wrong/path';
    saveVcs();
    assert.throws(() => collect(m, f.licenses), /provenance mismatch/);
    vcs.path_in_vcs = entry.pathInVcs;
    saveVcs();
    for (const field of ['license', 'repository']) {
      const before = p[field];
      p[field] = 'wrong';
      assert.throws(() => collect(m, f.licenses), /provenance mismatch/);
      p[field] = before;
    }
    appendFileSync(join(dir, 'Cargo.toml.orig'), '# changed\n');
    assert.throws(() => collect(m, f.licenses), /manifest hash mismatch/);
    writeFileSync(join(dir, 'Cargo.toml.orig'), manifest);
    const file = f.registry.entries[index].files[0];
    const path = join(f.licenses, file.path);
    const bytes = readFileSync(path);
    appendFileSync(path, 'altered owner\n');
    assert.throws(() => collect(m, f.licenses), /notice hash mismatch/);
    writeFileSync(path, bytes);
    file.gitBlob = '0'.repeat(40);
    f.save();
    assert.throws(() => collect(m, f.licenses), /notice hash mismatch/);
    file.gitBlob = entry.files[0].gitBlob;
    file.path = '../outside-license';
    f.save();
    assert.throws(() => collect(m, f.licenses), /outside licenses directory/);
    record(`KILLED: revision, source path, license, repository, manifest, notice bytes, blob hash, traversal for ${entry.name}`);
  }
});

test('real offline Cargo CLI passes, survives a no-op, and rejects incomplete and damaged scratch copies', () => {
  const f = fixture('cli');
  const output = join(f.root, 'Rust-crates.txt');
  const script = join(f.root, 'rust-notices-copy.mjs');
  const copiedSource = source
    .replace(/^const repo = .*$/m, `const repo = ${JSON.stringify(repo)};`)
    .replace(/^const output = .*$/m, `const output = ${JSON.stringify(output)};`)
    .replace("noticesDir = join(repo, 'licenses')", `noticesDir = ${JSON.stringify(f.licenses)}`);
  assert.notEqual(copiedSource, source);
  writeFileSync(script, copiedSource + '\n// no-op control comment\n');
  const run = (name, args, expected) => {
    const r = spawnSync(process.execPath, [script, ...args], { cwd: repo, encoding: 'utf8', timeout: 120000 });
    if (r.error) throw r.error;
    const text = r.stdout + r.stderr;
    record(`${name}: exit ${r.status}\n${text.trim()}`);
    if (expected) {
      assert.notEqual(r.status, 0, name);
      assert(text.includes(expected), `${name}: wrong failure: ${text}`);
    } else assert.equal(r.status, 0, `${name}: ${text}`);
    return text;
  };
  run('positive generation with completeness required', ['--require-complete']);
  const complete = readFileSync(output);
  assert(complete.toString().includes('Entries with no local license text: 0'));
  assert(complete.equals(readFileSync(join(repo, 'licenses/Rust-crates.txt'))));
  run('freshness and completeness, no-op comment', ['--check', '--require-complete']);
  const beforeNoOp = readFileSync(output);
  run('repeat generation', ['--require-complete']);
  assert(readFileSync(output).equals(beforeNoOp));
  appendFileSync(output, 'negative control\n');
  run('stale notice', ['--check', '--require-complete'], 'missing or stale');
  renameSync(output, join(f.root, 'stale-output.txt'));
  run('missing output', ['--check', '--require-complete'], 'missing or stale');
  writeFileSync(output, complete);
  const notice = join(f.licenses, f.registry.entries[0].files[0].path);
  const noticeBytes = readFileSync(notice);
  appendFileSync(notice, 'altered license\n');
  run('altered upstream notice', ['--check', '--require-complete'], 'Upstream notice hash mismatch');
  writeFileSync(notice, noticeBytes);
  renameSync(notice, notice + '.missing');
  run('missing upstream notice', ['--check', '--require-complete'], 'ENOENT');
  renameSync(notice + '.missing', notice);
  f.registry.entries[0].revision = '0'.repeat(40);
  f.save();
  run('wrong source revision', ['--check', '--require-complete'], 'provenance mismatch');
  f.registry.entries[0].revision = originalRegistry.entries[0].revision;
  f.registry.entries = f.registry.entries.filter(e => e.name !== 'alloc-stdlib');
  f.save();
  const warning = run('incomplete inventory may be generated for review', []);
  assert(warning.includes('287 crates, 1 missing local license texts'));
  run('incomplete current inventory passes freshness alone', ['--check']);
  run('incomplete current inventory fails strict gate', ['--check', '--require-complete'], 'Public distribution blocked by missing license texts');
  // Mutation control: removing the strict guard must make the rejection assertion fail.
  const mutant = copiedSource.replace("if (args.includes('--require-complete')) throw new Error('Public distribution blocked by missing license texts');", "// disabled strict guard");
  assert.notEqual(mutant, copiedSource);
  writeFileSync(script, mutant);
  assert.throws(() => run('disabled strict gate mutant', ['--check', '--require-complete'], 'Public distribution blocked by missing license texts'), /disabled strict gate mutant/);
  record('KILLED: disabling the require-complete guard makes the negative assertion fail');
  writeFileSync(script, copiedSource);
  f.registry.entries = structuredClone(originalRegistry.entries);
  f.save();
  writeFileSync(output, complete);
  run('restored scratch baseline', ['--check', '--require-complete']);
  console.log(`Notice control evidence: ${scratch}`);
});
