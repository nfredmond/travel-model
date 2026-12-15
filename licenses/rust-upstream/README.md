# Upstream Rust notices omitted from crate archives

These files reproduce the upstream license bytes at the commits recorded in
the published crates' `.cargo_vcs_info.json` files. They supply notices for
`alloc-stdlib` 0.3.0, `webview2-com` 0.39.1, `webview2-com-macros` 0.8.1, and
`webview2-com-sys` 0.39.1. They do not replace notices already in the crate cache.

`../rust-upstream-notices.json` records each crate's repository, version,
declared license, commit, source directory, original manifest hash, license
SHA-256, and upstream Git blob ID. Manifest hashes use UTF-8 with LF line
endings; license hashes use the original bytes. `.gitattributes` preserves
those license bytes during checkout.

The generator checks the records against locked, offline Cargo metadata,
cached `.cargo_vcs_info.json`, cached `Cargo.toml.orig`, and these local files.
It does not download notices or infer copyright ownership from crate authors.
A changed crate version or source requires a fresh source review.

Primary sources checked December 11, 2026:

- Dropbox BSD 3-Clause notice, Copyright (c) 2016 Dropbox, Inc.:
  https://github.com/dropbox/rust-alloc-no-stdlib/blob/0a81fd6928ea3b33c8cd484aa4575d50ffb98012/LICENSE
- Bill Avery MIT notice, Copyright (c) 2021 Bill Avery, for the two 0.39.1 crates:
  https://github.com/wravery/webview2-rs/blob/edc2caf886175ccaebe86078c9cfe1ae2a187328/LICENSE
- Bill Avery MIT notice at the macros crate's separate source commit:
  https://github.com/wravery/webview2-rs/blob/dffa41a8a46d3f5565eefbff2de57d38d399f158/LICENSE

The upstream crate manifests at the corresponding `pathInVcs` directories
match the cached `Cargo.toml.orig` files after LF normalization. WebView2's
workspace manifests declare MIT at both commits. The macros crate declares
version 0.8.1 itself, independent of the workspace version.

Generate with `node apps/desktop/scripts/rust-notices.mjs`. Check freshness
and completeness with
`node apps/desktop/scripts/rust-notices.mjs --check --require-complete`.
Run the scratch controls with
`node --test apps/desktop/scripts/rust-notices.test.mjs`.
