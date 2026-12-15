import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";

const source = (name) => readFileSync(new URL(name, import.meta.url), "utf8");
const config = JSON.parse(source("../src-tauri/tauri.conf.json"));

test("upgrades and saved runs retain the approved Windows identity", () => {
  assert.equal(config.productName, "Travel Model");
  assert.equal(config.identifier, "io.github.nfredmond.travel-model");
  assert.equal(config.mainBinaryName, "travel-model");
  assert.equal(config.bundle.publisher, "nfredmond");
  assert.equal(config.bundle.windows.nsis.installMode, "currentUser");
  assert.equal(config.bundle.windows.wix.upgradeCode, "ebaa37c8-2d4b-5560-b2a7-1690bddd8f58");
  assert.equal(config.app.windows.find((w) => w.label === "main").title, config.productName);
  assert.match(source("../index.html"), /<title>Travel Model<\/title>/);
  assert.match(source("../../../.github/workflows/release.yml"), /^  PRODUCT_NAME: Travel Model\r?$/m);
  const cli = source("../../../crates/tm-run/src/bin/travel-model.rs");
  assert.ok(cli.includes('base.join("' + config.identifier + '")'), "CLI and desktop must use the same cache root");
});
