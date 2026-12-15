#!/usr/bin/env node
// Writes the third-party notices for the desktop front end's runtime npm
// packages: licenses/MapLibre-GL-JS-and-npm-dependencies.txt at the
// repository root.
//
// Usage, from apps/desktop:
//   node scripts/third-party-notices.mjs           write the file
//   node scripts/third-party-notices.mjs --check   exit 1 if the file on disk differs
//
// The package list is the closure of the `dependencies` in package.json
// (not `devDependencies`), followed through `dependencies` and
// `optionalDependencies` in pnpm-lock.yaml. Each package's license text is
// read from the installed copy under node_modules, so run `pnpm install`
// first. The script reads only the parts of the lock file it needs, without
// a YAML library, and stops with an error when a package cannot be resolved.
// It never writes license text that the package does not ship. When a package
// ships no license file, the "License" section of its README is copied and
// labeled as such; with no such section, only package.json is cited.
//
// Plain Node 24, no packages.

import { existsSync, readdirSync, readFileSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url));
const APP_DIR = resolve(SCRIPT_DIR, "..");
const REPO_ROOT = resolve(APP_DIR, "../..");
const OUTPUT_REL = "licenses/MapLibre-GL-JS-and-npm-dependencies.txt";
const OUTPUT = join(REPO_ROOT, OUTPUT_REL);
const STORE = join(APP_DIR, "node_modules", ".pnpm");
const LICENSE_FILE = /^(licen[cs]e|copying|notice)/i;
const RULE = "=".repeat(80);
const THIN_RULE = "-".repeat(80);

class NoticeError extends Error {}

function fail(message) {
  throw new NoticeError(message);
}

// Code-point order, so the output does not depend on the machine's locale.
function byCodePoint(a, b) {
  return a < b ? -1 : a > b ? 1 : 0;
}

function toLf(text) {
  return text.replace(/\r\n?/g, "\n");
}

// ---------------------------------------------------------------------------
// pnpm-lock.yaml, read without a YAML parser.
//
// pnpm 11 and later can write two YAML documents into one lock file: first
// the package manager's own pin (importer "." holds `packageManagerDependencies`),
// then the project. Only block mappings, scalars, and one-line flow values
// appear in the sections read here (`importers` and `snapshots`).
// ---------------------------------------------------------------------------

function unquote(raw) {
  const s = raw.trim();
  if (s.length >= 2 && s.startsWith("'") && s.endsWith("'")) {
    return s.slice(1, -1).replace(/''/g, "'");
  }
  if (s.length >= 2 && s.startsWith('"') && s.endsWith('"')) {
    return JSON.parse(s);
  }
  return s;
}

// Splits "key: value" or "key:" into [key, value-or-null]. Handles quoted keys.
function splitKey(content, lineNo) {
  let key;
  let rest;
  if (content.startsWith("'") || content.startsWith('"')) {
    const q = content[0];
    let i = 1;
    for (; i < content.length; i++) {
      if (content[i] === q) {
        if (q === "'" && content[i + 1] === "'") {
          i++;
          continue;
        }
        if (q === '"' && content[i - 1] === "\\") continue;
        break;
      }
    }
    if (i >= content.length) fail(`pnpm-lock.yaml line ${lineNo}: unterminated quoted key`);
    key = unquote(content.slice(0, i + 1));
    rest = content.slice(i + 1);
    if (!rest.startsWith(":")) fail(`pnpm-lock.yaml line ${lineNo}: expected ':' after key`);
    rest = rest.slice(1);
  } else {
    const m = /^([^:]+?):(?:\s+(.*))?$/.exec(content);
    if (!m) fail(`pnpm-lock.yaml line ${lineNo}: cannot read "${content}"`);
    key = m[1].trim();
    rest = m[2] === undefined ? "" : " " + m[2];
  }
  const value = rest.trim();
  return [key, value === "" ? null : value];
}

// Parses the block mapping in lines[start..end) into nested objects. Scalar
// values stay strings; "{}" becomes an empty object.
function parseBlock(lines, start, end) {
  const root = {};
  const stack = [{ indent: -1, obj: root }];
  for (let i = start; i < end; i++) {
    const line = lines[i];
    if (line.trim() === "" || line.trimStart().startsWith("#")) continue;
    const indent = line.length - line.trimStart().length;
    const content = line.trim();
    if (content.startsWith("- ")) {
      fail(`pnpm-lock.yaml line ${i + 1}: block lists are not expected in this section`);
    }
    while (stack.length > 1 && indent <= stack[stack.length - 1].indent) stack.pop();
    const parent = stack[stack.length - 1].obj;
    const [key, value] = splitKey(content, i + 1);
    if (value === null) {
      const child = {};
      parent[key] = child;
      stack.push({ indent, obj: child });
    } else if (value === "{}") {
      parent[key] = {};
    } else {
      parent[key] = unquote(value);
    }
  }
  return root;
}

// Returns { lockfileVersion, importers, snapshots } for each YAML document.
function readLockDocuments(text) {
  const lines = toLf(text).split("\n");
  const docs = [];
  let docStart = 0;
  const flush = (docEnd) => {
    const doc = { lockfileVersion: null, sections: {} };
    const tops = [];
    for (let i = docStart; i < docEnd; i++) {
      const line = lines[i];
      if (line === "" || line.startsWith(" ") || line.startsWith("#")) continue;
      tops.push(i);
    }
    tops.forEach((lineIdx, n) => {
      const next = n + 1 < tops.length ? tops[n + 1] : docEnd;
      const [key, value] = splitKey(lines[lineIdx], lineIdx + 1);
      if (key === "lockfileVersion") doc.lockfileVersion = value === null ? null : unquote(value);
      if (key === "importers" || key === "snapshots") {
        doc.sections[key] = parseBlock(lines, lineIdx + 1, next);
      }
    });
    if (tops.length > 0) docs.push(doc);
  };
  lines.forEach((line, i) => {
    if (line === "---") {
      flush(i);
      docStart = i + 1;
    }
  });
  flush(lines.length);
  return docs;
}

function projectDocument(docs) {
  const candidates = docs.filter((d) => {
    const root = d.sections.importers && d.sections.importers["."];
    return root && (root.dependencies || root.devDependencies) && !root.packageManagerDependencies;
  });
  if (candidates.length !== 1) {
    fail(
      `pnpm-lock.yaml: expected one document whose importer "." lists the project's ` +
        `dependencies, found ${candidates.length}`,
    );
  }
  const doc = candidates[0];
  if (!doc.lockfileVersion || !/^9\./.test(doc.lockfileVersion)) {
    fail(
      `pnpm-lock.yaml: lockfileVersion ${doc.lockfileVersion ?? "(missing)"} is not 9.x, ` +
        `the format this script reads. Check the parser before trusting its output.`,
    );
  }
  if (!doc.sections.snapshots) fail("pnpm-lock.yaml: the project document has no snapshots section");
  return doc;
}

// "1.2.6(@emnapi/core@2.0.0)" -> "1.2.6"
function plainVersion(ref) {
  const paren = ref.indexOf("(");
  return paren === -1 ? ref : ref.slice(0, paren);
}

function resolveClosure(pkgJson, doc) {
  const roots = Object.keys(pkgJson.dependencies ?? {}).sort(byCodePoint);
  if (roots.length === 0) fail("package.json has no dependencies; nothing to list");
  const lockDeps = doc.sections.importers["."].dependencies ?? {};
  const snapshots = doc.sections.snapshots;

  const queue = [];
  for (const name of roots) {
    const entry = lockDeps[name];
    if (!entry || typeof entry !== "object" || typeof entry.version !== "string") {
      fail(`pnpm-lock.yaml does not list "${name}" under importers "." dependencies. Run pnpm install.`);
    }
    if (entry.specifier !== pkgJson.dependencies[name]) {
      fail(
        `"${name}" is "${pkgJson.dependencies[name]}" in package.json but "${entry.specifier}" ` +
          `in pnpm-lock.yaml. The lock file is out of date; run pnpm install.`,
      );
    }
    queue.push({ name, ref: entry.version, from: "package.json" });
  }

  const seen = new Map(); // "name@version" -> { name, version }
  const visited = new Set(); // snapshot keys
  while (queue.length > 0) {
    const { name, ref, from } = queue.shift();
    if (/^(link|file|workspace):/.test(ref)) {
      fail(`"${name}" (needed by ${from}) resolves to "${ref}", not a registry package`);
    }
    const key = `${name}@${ref}`;
    if (visited.has(key)) continue;
    visited.add(key);
    const snap = snapshots[key];
    if (snap === undefined) {
      fail(`pnpm-lock.yaml has no snapshot "${key}" (needed by ${from})`);
    }
    const version = plainVersion(ref);
    seen.set(`${name}@${version}`, { name, version });
    for (const field of ["dependencies", "optionalDependencies"]) {
      const deps = snap[field];
      if (deps === undefined) continue;
      if (typeof deps !== "object") fail(`pnpm-lock.yaml: ${field} of "${key}" is not a mapping`);
      for (const dep of Object.keys(deps).sort(byCodePoint)) {
        queue.push({ name: dep, ref: deps[dep], from: key });
      }
    }
  }
  return [...seen.values()].sort(
    (a, b) => byCodePoint(a.name, b.name) || byCodePoint(a.version, b.version),
  );
}

// ---------------------------------------------------------------------------
// Installed packages
// ---------------------------------------------------------------------------

function readJson(path) {
  return JSON.parse(readFileSync(path, "utf8"));
}

function findInstalled(name, version, storeDirs) {
  const matches = (dir) => {
    const pkgDir = join(STORE, dir, "node_modules", ...name.split("/"));
    const manifest = join(pkgDir, "package.json");
    if (!existsSync(manifest)) return null;
    const pkg = readJson(manifest);
    return pkg.name === name && pkg.version === version ? { pkgDir, pkg } : null;
  };
  // pnpm names the folder "<name with / as +>@<version>", plus a peer suffix
  // after "_"; very long names are hashed, so fall back to a full scan.
  const prefix = `${name.replace("/", "+")}@${version}`;
  const likely = storeDirs.filter((d) => d === prefix || d.startsWith(prefix + "_"));
  for (const dir of [...likely, ...storeDirs.filter((d) => !likely.includes(d))]) {
    const hit = matches(dir);
    if (hit) return hit;
  }
  fail(
    `${name}@${version} is in the lock file but not installed under ` +
      `apps/desktop/node_modules/.pnpm. Run pnpm install. If it is an optional ` +
      `package for another platform, this script needs a rule for it.`,
  );
}

function declaredLicense(pkg) {
  if (typeof pkg.license === "string") return pkg.license;
  if (pkg.license && typeof pkg.license.type === "string") return pkg.license.type;
  if (Array.isArray(pkg.licenses)) {
    const types = pkg.licenses.map((l) => (typeof l === "string" ? l : l && l.type)).filter(Boolean);
    if (types.length > 0) return types.join(" OR ");
  }
  return "not declared in package.json";
}

function sourceUrl(pkg) {
  const repo = pkg.repository;
  let url = typeof repo === "string" ? repo : repo && typeof repo.url === "string" ? repo.url : null;
  if (url === null) {
    return typeof pkg.homepage === "string" ? `${pkg.homepage} (homepage)` : "not declared in package.json";
  }
  const hosts = { github: "github.com", gitlab: "gitlab.com", bitbucket: "bitbucket.org" };
  let m = /^(github|gitlab|bitbucket):([^/\s]+\/[^/\s]+)$/.exec(url);
  if (m) url = `https://${hosts[m[1]]}/${m[2]}`;
  else if (/^[^/:\s@]+\/[^/:\s]+$/.test(url)) url = `https://github.com/${url}`;
  else {
    url = url.replace(/^git\+/, "");
    m = /^git@([^:]+):(.+)$/.exec(url);
    if (m) url = `https://${m[1]}/${m[2]}`;
    url = url.replace(/^git:\/\//, "https://").replace(/^ssh:\/\/git@/, "https://");
    url = url.replace(/\.git$/, "");
  }
  if (repo && typeof repo === "object" && typeof repo.directory === "string") {
    url += ` (directory ${repo.directory})`;
  }
  return url;
}

function author(pkg) {
  const a = pkg.author;
  if (typeof a === "string") return a.trim() === "" ? null : a.trim();
  if (a && typeof a === "object" && typeof a.name === "string" && a.name.trim() !== "") {
    let s = a.name;
    if (typeof a.email === "string") s += ` <${a.email}>`;
    if (typeof a.url === "string") s += ` (${a.url})`;
    return s;
  }
  return null;
}

function licenseFiles(pkgDir) {
  return readdirSync(pkgDir)
    .filter((f) => LICENSE_FILE.test(f) && statSync(join(pkgDir, f)).isFile())
    .sort(byCodePoint)
    .map((f) => ({ file: f, text: toLf(readFileSync(join(pkgDir, f), "utf8")).replace(/^﻿/, "") }));
}

// Markdown heading level and text for lines[i], or null. Reads ATX headings
// ("## License") and setext headings (a line underlined with === or ---).
function headingAt(lines, i) {
  const atx = /^ {0,3}(#{1,6})(?:[ \t]+(.*?))?[ \t]*#*[ \t]*$/.exec(lines[i]);
  if (atx) return { level: atx[1].length, text: (atx[2] ?? "").trim(), lines: 1 };
  const next = lines[i + 1];
  if (lines[i].trim() !== "" && next !== undefined && /^ {0,3}(=+|-+)[ \t]*$/.test(next)) {
    return { level: next.trim()[0] === "=" ? 1 : 2, text: lines[i].trim(), lines: 2 };
  }
  return null;
}

// When a package ships no license file: the first README section whose
// heading starts with "License" or "Licence", copied verbatim from its heading
// to the next heading of the same or higher level, or to the end of the file.
// Headings inside fenced code blocks are ignored.
function readmeLicenseSection(pkgDir) {
  const readmes = readdirSync(pkgDir)
    .filter((f) => /^readme(\.md|\.txt)?$/i.test(f) && statSync(join(pkgDir, f)).isFile())
    .sort(byCodePoint);
  for (const file of readmes) {
    const lines = toLf(readFileSync(join(pkgDir, file), "utf8")).replace(/^﻿/, "").split("\n");
    let fence = null;
    let start = -1;
    let level = 0;
    let end = lines.length;
    for (let i = 0; i < lines.length; i++) {
      const f = /^ {0,3}(`{3,}|~{3,})/.exec(lines[i]);
      if (f) {
        if (fence === null) fence = f[1][0];
        else if (f[1][0] === fence) fence = null;
        continue;
      }
      if (fence !== null) continue;
      const h = headingAt(lines, i);
      if (h === null) continue;
      if (start === -1) {
        if (/^licen[cs]e/i.test(h.text)) {
          start = i;
          level = h.level;
        }
      } else if (h.level <= level) {
        end = i;
        break;
      }
      i += h.lines - 1;
    }
    if (start !== -1) {
      const text = lines.slice(start, end).join("\n").replace(/\n+$/, "");
      return { file, heading: lines[start].trim(), text };
    }
  }
  return null;
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

function licenseCounts(entries) {
  const counts = new Map();
  for (const e of entries) counts.set(e.license, (counts.get(e.license) ?? 0) + 1);
  return [...counts.entries()].sort((a, b) => b[1] - a[1] || byCodePoint(a[0], b[0]));
}

function render(entries) {
  const counts = licenseCounts(entries);
  const noFile = entries.filter((e) => e.files.length === 0);
  const out = [];
  out.push("Third-party notices: MapLibre GL JS and its npm dependencies");
  out.push("");
  out.push("This file lists the npm packages that the desktop app's front end");
  out.push("(apps/desktop) uses at run time, with the license text each package ships.");
  out.push("Vite bundles their code into the front end that ships with the app.");
  out.push("");
  out.push("The list is every package reachable from the `dependencies` in");
  out.push("apps/desktop/package.json through apps/desktop/pnpm-lock.yaml, following");
  out.push("each package's dependencies and optional dependencies. Because it follows");
  out.push("the lock file, it can include a package that adds no code to the bundle.");
  out.push("License text appears as the package ships it, with line endings changed");
  out.push("to LF. Where a package offers a choice of licenses, every license file it");
  out.push("ships is included. When a package ships no license file, the section of");
  out.push("its README whose heading starts with \"License\" or \"Licence\" is copied");
  out.push("instead, and its section here says so.");
  out.push("");
  out.push("This file is generated by apps/desktop/scripts/third-party-notices.mjs.");
  out.push("Do not edit it by hand. To regenerate it, run `pnpm notices` in");
  out.push("apps/desktop. `node scripts/third-party-notices.mjs --check` exits 1 when");
  out.push("this file is out of date.");
  out.push("");
  out.push(`Packages: ${entries.length}`);
  out.push("");
  out.push("Packages by declared license:");
  for (const [license, n] of counts) out.push(`  ${license}: ${n}`);
  out.push("");
  out.push("Packages that ship no license file:");
  if (noFile.length === 0) out.push("  none");
  for (const e of noFile) {
    const note = e.readme
      ? `license section copied from its ${e.readme.file}`
      : "no license text found; only package.json is cited";
    out.push(`  ${e.name} ${e.version} (${note})`);
  }
  out.push("");
  out.push("Packages:");
  for (const e of entries) out.push(`  ${e.name} ${e.version} (${e.license})`);

  for (const e of entries) {
    out.push("");
    out.push(RULE);
    out.push(`Package: ${e.name}`);
    out.push(`Version: ${e.version}`);
    out.push(`Declared license: ${e.license}`);
    out.push(`Source: ${e.source}`);
    if (e.author !== null) out.push(`Author: ${e.author}`);
    if (e.files.length === 0 && e.readme) {
      out.push(`License files: none`);
      out.push(THIN_RULE);
      out.push("This package ships no license file. The text below is the license");
      out.push(`section of the package's ${e.readme.file}, copied as shipped.`);
      out.push(THIN_RULE);
      out.push(`File: ${e.readme.file}, section "${e.readme.heading}"`);
      out.push("");
      out.push(e.readme.text);
      continue;
    }
    if (e.files.length === 0) {
      out.push(`License files: none`);
      out.push(THIN_RULE);
      out.push("This package ships no license file. The only license information");
      out.push("available is what its package.json declares, shown above.");
      continue;
    }
    out.push(`License files: ${e.files.map((f) => f.file).join(", ")}`);
    for (const f of e.files) {
      out.push(THIN_RULE);
      out.push(`File: ${f.file}`);
      out.push("");
      out.push(f.text.replace(/\n+$/, ""));
    }
  }
  out.push("");
  return out.join("\n");
}

function main() {
  const args = process.argv.slice(2);
  const check = args.includes("--check");
  const unknown = args.filter((a) => a !== "--check");
  if (unknown.length > 0) fail(`unknown argument ${unknown.join(" ")}; the only option is --check`);

  const pkgJson = readJson(join(APP_DIR, "package.json"));
  const lockPath = join(APP_DIR, "pnpm-lock.yaml");
  if (!existsSync(lockPath)) fail("apps/desktop/pnpm-lock.yaml not found");
  const doc = projectDocument(readLockDocuments(readFileSync(lockPath, "utf8")));
  const closure = resolveClosure(pkgJson, doc);

  if (!existsSync(STORE)) fail("apps/desktop/node_modules/.pnpm not found. Run pnpm install.");
  const storeDirs = readdirSync(STORE).sort(byCodePoint);
  const entries = closure.map(({ name, version }) => {
    const { pkgDir, pkg } = findInstalled(name, version, storeDirs);
    const files = licenseFiles(pkgDir);
    return {
      name,
      version,
      license: declaredLicense(pkg),
      source: sourceUrl(pkg),
      author: author(pkg),
      files,
      readme: files.length === 0 ? readmeLicenseSection(pkgDir) : null,
    };
  });

  const text = render(entries);
  console.log(`Packages: ${entries.length}`);
  for (const [license, n] of licenseCounts(entries)) console.log(`  ${license}: ${n}`);
  const fromReadme = entries.filter((e) => e.files.length === 0 && e.readme);
  if (fromReadme.length > 0) {
    console.log("Packages with no license file, license section copied from the README:");
    for (const e of fromReadme) console.log(`  ${e.name} ${e.version} (${e.readme.file}, "${e.readme.heading}")`);
  }
  const missing = entries.filter((e) => e.files.length === 0 && !e.readme);
  if (missing.length > 0) {
    console.log("Packages with no license text at all (follow up by hand):");
    for (const e of missing) console.log(`  ${e.name} ${e.version} (declares ${e.license})`);
  } else {
    console.log("Every package has license text in the output.");
  }

  if (check) {
    const current = existsSync(OUTPUT) ? readFileSync(OUTPUT) : null;
    if (current === null || !current.equals(Buffer.from(text, "utf8"))) {
      console.error(
        `${OUTPUT_REL} is ${current === null ? "missing" : "out of date"}. ` +
          `Run "pnpm notices" in apps/desktop and commit the result.`,
      );
      process.exit(1);
    }
    console.log(`${OUTPUT_REL} is up to date.`);
    return;
  }
  writeFileSync(OUTPUT, text, "utf8");
  console.log(`Wrote ${OUTPUT_REL}`);
}

try {
  main();
} catch (e) {
  if (e instanceof NoticeError) {
    console.error(`third-party-notices: ${e.message}`);
    process.exit(2);
  }
  throw e;
}
