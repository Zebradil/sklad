# Changelog

## [0.3.6](https://github.com/Zebradil/sklad/compare/v0.3.5...v0.3.6) (2026-12-27)


### Fixes

* **deps:** update git2 to 0.22 for RUSTSEC-2026-0706 ([#31](https://github.com/Zebradil/sklad/issues/31)) ([21f8155](https://github.com/Zebradil/sklad/commit/21f8155e862098469e33e496697c782c384e8c88))

## [0.3.5](https://github.com/Zebradil/sklad/compare/v0.3.4...v0.3.5) (2026-12-18)


### Features

* **web:** show archived notes in search and the sidebar ([#25](https://github.com/Zebradil/sklad/issues/25)) ([42b9704](https://github.com/Zebradil/sklad/commit/42b97041bacccd2e1f9f4f90ae29f4a75afa7f92))

## [0.3.4](https://github.com/Zebradil/sklad/compare/v0.3.3...v0.3.4) (2026-12-11)


### Features

* **web:** sklad mark, wordmark and favicon ([#20](https://github.com/Zebradil/sklad/issues/20)) ([2eaa328](https://github.com/Zebradil/sklad/commit/2eaa32894f8672eeb91b5f2535af468772624a0a))


### Documentation

* apply the sklad brand to the docs site ([#19](https://github.com/Zebradil/sklad/issues/19)) ([882a235](https://github.com/Zebradil/sklad/commit/882a235e562bcf42cea459a1d3288ef371472707))
* show nix run as the default install tab ([#22](https://github.com/Zebradil/sklad/issues/22)) ([9d36bcf](https://github.com/Zebradil/sklad/commit/9d36bcfe81125c4484e49e3ea59eb2ef6751a474))

## [0.3.3](https://github.com/Zebradil/sklad/compare/v0.3.2...v0.3.3) (2026-12-10)


### Documentation

* account for unpushed KB backups ([#17](https://github.com/Zebradil/sklad/issues/17)) ([7e97933](https://github.com/Zebradil/sklad/commit/7e97933a458da936b25bf2533e155f87bfdf4c11))
* describe undocumented sklad options ([#16](https://github.com/Zebradil/sklad/issues/16)) ([a9d0a33](https://github.com/Zebradil/sklad/commit/a9d0a334e44960aaf5dea30b8706a548baa90e37))

## [0.3.2](https://github.com/Zebradil/sklad/compare/v0.3.1...v0.3.2) (2026-12-09)


### Features

* **cli:** style sklad next for humans ([#11](https://github.com/Zebradil/sklad/issues/11)) ([41c40cf](https://github.com/Zebradil/sklad/commit/41c40cfe9fcebbff509c941b769fc7d39a9c36f9))
* **next:** rank tasks by their owner's priority ([#14](https://github.com/Zebradil/sklad/issues/14)) ([c8c34ab](https://github.com/Zebradil/sklad/commit/c8c34ab0bb9cc85a2a82a6acf24a60e6d6d9dbc8))

## [0.3.1](https://github.com/Zebradil/sklad/compare/v0.3.0...v0.3.1) (2026-12-04)


### Fixes

* **ci:** reuse shared Nix store for OCI image ([1fe08aa](https://github.com/Zebradil/sklad/commit/1fe08aa9aeac998555b941a746f1f63b52d060e1))


### Documentation

* write the user docs for the docs site ([#7](https://github.com/Zebradil/sklad/issues/7)) ([d309241](https://github.com/Zebradil/sklad/commit/d309241ab0d4efb3311cc4b184d1dad77ea3c588))

## [0.3.0](https://github.com/Zebradil/sklad/compare/v0.2.0...v0.3.0) (2026-12-04)


### chore

* release 0.3.0 ([7ece053](https://github.com/Zebradil/sklad/commit/7ece05354de00f0db362594671d9f761dffef28f))

## [0.2.0](https://github.com/Zebradil/sklad/compare/v0.1.0...v0.2.0) (2026-12-04)


### ⚠ BREAKING CHANGES

* finish sklad rename and onboard docs-kit ([#3](https://github.com/Zebradil/sklad/issues/3))

### Refactoring

* finish sklad rename and onboard docs-kit ([#3](https://github.com/Zebradil/sklad/issues/3)) ([600a02e](https://github.com/Zebradil/sklad/commit/600a02ec9613140b4082f8d9beac96d6958a53c7))

## 0.1.0 (2026-12-03)


### ⚠ BREAKING CHANGES

* rename project to sklad and harden CI for public repo
* KB redesign — core, framework, retrieval, kb CLI, server and MCP
* **domain:** treat folder projects as one project
* **tools:** tool names now use `_` instead of `.`. Existing Claude Code MCP configs calling `kb.ping` must switch to `kb_ping`.

### chore

* rename project to sklad and harden CI for public repo ([b2af3ba](https://github.com/Zebradil/sklad/commit/b2af3ba3c35e205acbae54e5f5e98819c56864ed))


### Features

* **cli:** pick share page interactively when path omitted ([33c06d9](https://github.com/Zebradil/sklad/commit/33c06d94ded2bedad999a5f1cffb69f183b82802))
* **domain:** treat folder projects as one project ([f255d2e](https://github.com/Zebradil/sklad/commit/f255d2ec581c74d8724d98aac639e474762bf6e6))
* **git:** add periodic auto-pull with rebase/ff-only strategies ([5d1a3c7](https://github.com/Zebradil/sklad/commit/5d1a3c7684d2c1e768bbedb1dd66b79b44aec23b))
* KB redesign — core, framework, retrieval, kb CLI, server and MCP ([59309dd](https://github.com/Zebradil/sklad/commit/59309ddd1de51bd94392eb5ee16cb3e920af37ce))
* read-only web UI with owner browse and share links ([5e93a8b](https://github.com/Zebradil/sklad/commit/5e93a8b4a020c4322ee14d15390e0b6c34c4eae1))
* redesign home page with task dashboard and new styling ([45674ee](https://github.com/Zebradil/sklad/commit/45674eea5ea1d03a77be6e80f64501df8abd637e))
* **tools:** implement 12 post-launch tool stubs ([b8fdf53](https://github.com/Zebradil/sklad/commit/b8fdf53ea9b1e2d2bb6440dd169ec7ba2664ab25))
* **tools:** self-document task tool schemas ([33a08c5](https://github.com/Zebradil/sklad/commit/33a08c5e470bab1af8eecc5589f634dd9c87b3c5))
* **web:** add sidebar tree, home dashboard, and search ([dd99ca1](https://github.com/Zebradil/sklad/commit/dd99ca1837e91fa6345d21cb37467c9f8a5d7655))
* **web:** add theme and width switches to share pages ([ed911fb](https://github.com/Zebradil/sklad/commit/ed911fb154247bc339518142d1b0a1ab7ce2705b))
* **web:** add theme switch, wide mode, and code highlighting ([3906bc8](https://github.com/Zebradil/sklad/commit/3906bc8bc8b1e70b9133f1ed1a57eaf079ebcceb))
* **web:** share button and link list in the owner view ([1f55849](https://github.com/Zebradil/sklad/commit/1f5584968445beb6ac393dfc89b1a80d1e9b8a0a))
* **write:** report push status and explain where writes land ([c953eab](https://github.com/Zebradil/sklad/commit/c953eab4117c1b931e336b8958d7119ccdc4f055))


### Fixes

* auth for desktop clients ([6022fa1](https://github.com/Zebradil/sklad/commit/6022fa1b903d93acb232ed149382383113d0c19a))
* **auth:** accept `scp` array scope claim (Authelia, Azure AD) ([53b250d](https://github.com/Zebradil/sklad/commit/53b250dd65ce9dc28ef764edced9c295d6ad93c4))
* **auto-pull:** give rebase a committer identity ([da28449](https://github.com/Zebradil/sklad/commit/da284499ce3a356b540c6aa43d879daf4e8ff8de))
* cap MCP commit subjects at 100 chars ([6d4d141](https://github.com/Zebradil/sklad/commit/6d4d14104ae210a25b359fa3ae6bfbf34626e51e))
* **deploy:** seed Logto DB schema on first boot ([ebd73a7](https://github.com/Zebradil/sklad/commit/ebd73a768139902f3131401e2dfaf8f90a607a20))
* **deps:** bump git2 to 0.21 to resolve unsound advisories ([445f6a1](https://github.com/Zebradil/sklad/commit/445f6a1fdefe29f5208a0deec406fc737f47f589))
* **deps:** bump rustls to 0.23.45 for RUSTSEC-2026-0285 ([3f68b03](https://github.com/Zebradil/sklad/commit/3f68b03f63f63b9470ebfdf992d152580d5fed82))
* **deps:** pin dependencies ([714aa1d](https://github.com/Zebradil/sklad/commit/714aa1dc62a33785822fa4b810e8ad5af5ca76c5))
* **deps:** replace serde_yaml with serde_norway ([23b405a](https://github.com/Zebradil/sklad/commit/23b405a1ed1bc913d739bb0b650c8ea7f8167ad1))
* **deps:** update all rust dependencies ([aa1472c](https://github.com/Zebradil/sklad/commit/aa1472c45e66aba8237255e12b1a872a76d25ba0))
* **deps:** update flake inputs ([f5906dc](https://github.com/Zebradil/sklad/commit/f5906dc8ffa034d4038a0dcf888d9482c4b33201))
* **deps:** update rust crate toml ([cbc90ec](https://github.com/Zebradil/sklad/commit/cbc90ec8c59accf42145611ecfacc5792f1de93f))
* **deps:** update rust dependencies ([fb644dc](https://github.com/Zebradil/sklad/commit/fb644dc52b8c6e13b98a75a02a02ac892fbde0f1))
* **deps:** update rust dependencies ([c511fa7](https://github.com/Zebradil/sklad/commit/c511fa76a69b20999d4d1a0446967624b0351be0))
* **deps:** update rust dependencies ([108af60](https://github.com/Zebradil/sklad/commit/108af60e273ea8e9359504a408aa73d9b99fe033))
* **deps:** update rust dependencies (major) ([3d26f11](https://github.com/Zebradil/sklad/commit/3d26f111ee4f4ff944d90e16b19feced85a10142))
* **docker:** allow git on volume-mounted KB owned by another user ([fc2a88b](https://github.com/Zebradil/sklad/commit/fc2a88b89dd8e26facf7fcf67e77f10acf5f0a92))
* **docker:** install perl/make for vendored OpenSSL build ([4dc9915](https://github.com/Zebradil/sklad/commit/4dc99154b76e81049f5dab4b637baeb65d8ae1a3))
* **docker:** ship CLI binary so `kb-mcp init` bootstraps the KB ([fa99523](https://github.com/Zebradil/sklad/commit/fa995233e30b2a04b2ce51b28c4ba0263084aaa0))
* **image:** ship /bin/sh and coreutils ([d037605](https://github.com/Zebradil/sklad/commit/d03760529d4fd31cf06c777ba18c112d853badd9))
* keep create args a template has no placeholder for ([aa48d96](https://github.com/Zebradil/sklad/commit/aa48d962375066b3652af9a1c7b565b8f2413150))
* **oci:** drop Harbor registry layer cache (Cloudflare 413) ([50a0575](https://github.com/Zebradil/sklad/commit/50a05754ddc11914ff2566f8ab0ea3536f65acdf))
* **oci:** lowercase IMAGE_NAME for registry cache ref ([297e32b](https://github.com/Zebradil/sklad/commit/297e32b12603eccf5c516104ec48112ff27b32d6))
* **oci:** make Harbor cache export non-fatal ([093d976](https://github.com/Zebradil/sklad/commit/093d976a599b0f8fce82d22dfe96e93c9b9d1aaa))
* **policy:** stop flagging commit-pinned URLs as secrets ([75cd939](https://github.com/Zebradil/sklad/commit/75cd9395a20e823b383b56b3effdeb2d8f129532))
* **release:** bump kbmcp-migrate in Cargo.lock on release ([884eae4](https://github.com/Zebradil/sklad/commit/884eae4b2c5748feb09add918fdfef9a0425e574))
* replace deprecated function ([9d54d5f](https://github.com/Zebradil/sklad/commit/9d54d5fe0a14a8e50cc9fa3e32bed9edeff3ccd5))
* silence CI cargo lint noise and unstarve racing rebuild test ([5ca5661](https://github.com/Zebradil/sklad/commit/5ca56619f452dc5beb81c6b260a73944d91b8aea))
* **storage:** stop warning on non-KB files during watch/reindex ([dc7683d](https://github.com/Zebradil/sklad/commit/dc7683d1184bdd0bc3b0f7b5999fcbc1796b04c0))
* streamline flow and bugfixes ([8cb8950](https://github.com/Zebradil/sklad/commit/8cb895018d17d1db623b9e6262f79c52fbae78bd))
* **tools:** emit ttlMs/cacheScope cache hints on tools/list ([eedf25b](https://github.com/Zebradil/sklad/commit/eedf25b4eb37cd4034468626923b71f5cfbf85cb))
* **tools:** inline JSON-Schema $defs in list_tools for all tools ([df970de](https://github.com/Zebradil/sklad/commit/df970de5dfe5335bec4f2d718ba94f72ca08ce68))
* **tools:** rename tools to underscore separator for Claude.ai ([1e5fd51](https://github.com/Zebradil/sklad/commit/1e5fd519b5b3becfbbb6f8cbae7ed56851fef8cc))
* **transport:** allow public Host header behind reverse proxy ([15ba8bc](https://github.com/Zebradil/sklad/commit/15ba8bce5e0f0b25007148b55569a291a6b27944))
* update Cargo dependencies ([28f8579](https://github.com/Zebradil/sklad/commit/28f8579da67fc49796b9e80ec6eed04281ac8f4c))


### Performance

* **nix:** keep deps hash stable across version bumps ([b3f2115](https://github.com/Zebradil/sklad/commit/b3f2115ffe595908b9c1be2a0951e353e2a599d8))
* **oci:** cache cargo across CI runs via mount caches + Harbor ([0df6623](https://github.com/Zebradil/sklad/commit/0df6623fb89d03ade82705408befdcc0362a349a))
* **watcher:** skip no-op reindex on unchanged files; add watch toggle ([b8eb74c](https://github.com/Zebradil/sklad/commit/b8eb74c4aefb212040ea0f7fafc16c843f0a278d))


### Documentation

* add Claude.ai release smoke-test prompt ([a55400e](https://github.com/Zebradil/sklad/commit/a55400e45c9176d8be27967dd8dcad16250a9177))
* **test-plan:** full procedure for Layer 3 option 2 (local Logto) ([b9582f2](https://github.com/Zebradil/sklad/commit/b9582f2543476bc44cf339ab1862a5c90a9924c9))
