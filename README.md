<p align="center"><img src="docs/img/banner.png" alt="notWeft"></p>

<p align="center">
  <a href="https://github.com/Weft-Rust/Weft"><img src="https://img.shields.io/badge/fork%20of-Weft--Rust%2FWeft-B7410E?logo=github&logoColor=white" alt="Fork of Weft-Rust/Weft"></a>
  <img src="https://img.shields.io/badge/Rust-1.95%2B-B7410E?logo=rust&logoColor=white" alt="Rust 1.95+">
  <img src="https://img.shields.io/badge/graphics-Vulkan%20%7C%20wgpu%20%7C%20DX12%20%7C%20WebGPU%2FWebGL2-A41E22" alt="Vulkan, wgpu, DX12, WebGPU/WebGL2">
  <img src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS%20%7C%20Android%20%7C%20Browser-2A6CB0" alt="Windows, Linux, macOS, Android, browser">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MPL--2.0-3B2F7FE" alt="MPL-2.0"></a>
  <a href="https://github.com/notBlubbll/notWeft/actions/workflows/pages.yml"><img src="https://github.com/notBlubbll/notWeft/actions/workflows/pages.yml/badge.svg" alt="Web build"></a>
</p>

<p align="center">
  <a href="https://github.com/notBlubbll/notWeft/releases"><b>Download</b></a> ·
  <a href="https://notblubbll.github.io/notWeft/"><b>Play in the browser</b></a> ·
  <a href="README.upstream.md"><b>Upstream's README</b></a> ·
  <a href="docs"><b>Documentation</b></a>
</p>

**notWeft** is a fork of [Weft](https://github.com/Weft-Rust/Weft), a voxel sandbox engine written in Rust by [VortexSo4](https://github.com/VortexSo4), that lets you choose the graphics API the game runs on. Upstream plays through Vulkan (with a wgpu fallback for machines without it); this fork adds two more engines you can pick by name: **`dx12`** (DirectX 12) and **`web`** (WebGPU or WebGL2 in a browser, OpenGL on a desktop), plus a browser build of the game that runs on the `web` engine and is published to GitHub Pages.

The game itself is unchanged: Weft is not a Minecraft clone and does not read Minecraft worlds; it plays like one and borrows its numbers where that makes sense. Everything below "What is different" describes upstream unless stated otherwise; the full description of the game is in [README.upstream.md](README.upstream.md).

> Not an official Minecraft product. Not approved by or associated with Mojang or Microsoft. Weft contains no Minecraft code or assets.

## What is different from upstream

| | Upstream (`Weft-Rust/Weft`) | This fork (`notBlubbll/notWeft`) |
|---|---|---|
| Render engines | `vulkan`, `wgpu` | `vulkan`, `wgpu`, **`dx12`**, **`web`** |
| Choosing one | `--renderer`, `core:renderer` | same, with two more names in the list |
| wgpu backend | picks DX12, Metal or Vulkan by platform, falls back silently | can be pinned to one API: `WgpuBackend::with_backends(desc, backends)` |
| Browser | none (Vulkan only on Android) | `crates/web` builds the engine to WebAssembly on the `web` engine; `web/` is the page; `.github/workflows/pages.yml` publishes it to GitHub Pages |

The changes are small on purpose; everything else follows upstream's `master` (see [Following upstream](#following-upstream)). The new code lives in:

- [`backends/wgpu/src/lib.rs`](backends/wgpu/src/lib.rs) — `WgpuBackend::with_backends(desc, backends)`: the same backend on the wgpu APIs you name, tried in order, with no fallback to another. `new` uses it with the platform's own API first, as before. `ready(backends, debug).await` and `with_ready(desc, ready)` let a browser wait for its GPU before the engine starts. In a browser, where wgpu's backends report no bindless features, the renderer uses a table of 16 textures ([`weft_render::set_texture_table`](crates/render/src/lib.rs), set by `weft_web::prepare` before shaders are parsed).
- [`backends/dx12`](backends/dx12) — `weft_dx12`: DirectX 12 only, through wgpu. If it cannot run, nothing else is tried: you asked for DX12.
- [`backends/web`](backends/web) — `weft_web`: in a browser, WebGPU first (`prepare()` waits for it ahead of the engine's start, since wgpu's setup there waits on the page's promises), then WebGL2; on a desktop, wgpu's OpenGL path, which is what WebGL2 is.
- [`crates/web`](crates/web) — `weft_web_app`: the game as a WebAssembly module (wasm-bindgen), the engine on the `web` engine, with the game mod `base` linked in and every mod's and the engine's files packed into an archive the module carries (`build.rs`): `prepare()` then `start()`. It mirrors [`crates/android`](crates/android).
- [`web/`](web) — the page the module runs in (a canvas, a "Click to play" button and a status line), and [`pages.yml`](.github/workflows/pages.yml) that builds the module and deploys the page.
- [`crates/engine`](crates/engine) — `files.rs` reads the engine's files (disk everywhere; in a browser the mounted archive, plus what it wrote, which it keeps in the page's storage when small, so settings survive a reload), and a few `#[cfg(target_arch = "wasm32")]` guards where a library has no API for a plain wasm target (tokio's sockets, mimalloc, arboard, kira's streaming sounds, libloading, iroh's socket binding, and `std::time::Instant`, which panics in a browser — the engine uses [`web-time`](https://crates.io/crates/web-time) instead, which is `std` on every other target). There the window's canvas is put in the page, the log goes to the console, and the work pools run on the page's one thread.

## Render engines

Pick one at start: `weft --renderer dx12`, or in Settings under the renderer choice (taken at the next start). If the chosen one cannot run on the machine, the game logs why and tries the others in turn.

| Engine | What it is | Status here |
|---|---|---|
| `vulkan` | Upstream's own backend (ash), the default | unchanged |
| `wgpu` | wgpu 30: DX12 on Windows, Metal on macOS, Vulkan elsewhere | unchanged, plus `with_backends` |
| `dx12` | wgpu pinned to DirectX 12 | **runs**: on the test machine (Windows, GeForce GTX 1080) the game started on `wgpu dx12` and rendered a world at about 56 fps in a 45 s run, with no renderer errors |
| `web` | WebGPU first, then WebGL2 in a browser; OpenGL (wgpu's GL backend) on a desktop | **desktop**: wgpu 30's GL backend reports neither bindless feature the game needs (see below), so on the test machine the game logged why and fell back to Vulkan as designed — it will do the same on any desktop until wgpu's GL backend grows them. **browser**: where the GPU reports no bindless features the engine uses a table of 16 textures. Tested in an embedded Chromium (WebGL2 through ANGLE/D3D11), Chrome Beta 161 and Edge 155 (headless) on the same machine: the module loads, the game mod loads, the engine starts with its canvas and console log, and the renderer gets a device — but nothing is drawn yet (see [Play in the browser](#play-in-the-browser)) |

The game needs two GPU features that not every backend has: a bindless table of 65 536 textures and per-draw immediates. The `web` engine reports exactly which one is missing when it cannot start. With wgpu 30 that rules out its GL backend (WebGL2 and desktop OpenGL), which reports neither; on the test machine that meant the game fell back to Vulkan, and in the browser the renderer could not start. The wgpu backend can only do what wgpu reports, so this improves with wgpu.

## Build and run

Requires Rust 1.95 or newer.

```sh
git clone https://github.com/notBlubbll/notWeft.git
cd notWeft
cargo run --release --workspace          # the game and every mod
cargo run --release -- --renderer dx12   # DirectX 12
cargo run --release -- --renderer web    # OpenGL (what the browser build uses)
```

Run it from the repository root. Release builds pack each mod in `mods/` into `run/mods/` on start; settings, saves and logs go to `run/`. The build, the run folders and the other commands (`dist`, `server`, `pack-mod`, `--mod-abi`, …) are the same as upstream's; see [README.upstream.md](README.upstream.md#build-from-source) and `weft help`.

To use only one engine when it is available, pick it in the game's settings (`core:renderer`), which offers `vulkan`, `wgpu`, `dx12` and `web`.

## Play in the browser

The browser build runs at **https://notblubbll.github.io/notWeft/** — the game mod built into the module, with its files, on the `web` engine.

How it is built: GitHub Actions ([`pages.yml`](.github/workflows/pages.yml)) builds `weft_web_app` for `wasm32-unknown-unknown`, runs `wasm-bindgen` on it and publishes [`web/`](web) to GitHub Pages. This happens on every push to `master` that touches the engine, a backend or the page, or by hand from the Actions tab. The module carries the game: [`crates/web/build.rs`](crates/web/build.rs) packs every mod's assets and the engine's own into an archive that is embedded in it, and the game mod `base` is linked into it (a browser can't load libraries), so the engine starts with the game's content.

To build it yourself:

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown -p weft_web_app
wasm-bindgen --target web --out-dir web/pkg target/wasm32-unknown-unknown/release/weft_web_app.wasm
python -m http.server -d web          # then open http://localhost:8000 and click Play
```

`wasm-bindgen` must be the version in [`Cargo.lock`](Cargo.lock) (0.2.129 today): `cargo install wasm-bindgen-cli --version 0.2.129`.

What works and what does not in a browser today:

- **Works**: loading the page and the module, the game's files (the archive is mounted: 1,518 files), the game mod `base` built into it (the log says `1 mods, 641 blocks …`), waiting for the page's GPU (`prepare()`), the engine's start: its canvas, input and the log in the browser console, and the game's settings: what it writes through the engine's `files` (`config::save`) is kept in the page's storage and read back on the next visit. Verified in the embedded Chromium of the desktop app: after saving, a reload logs `mounted 1519 files from the archive, 1 kept from an earlier visit` and the settings loader reports the saved file (`config/core.txt: no setting zzz_marker`, a line the test added). The mod and files were also verified in Chrome Beta 161 and Edge 155 (headless).
- **Does not work yet**: the renderer. In the test browsers wgpu 30's browser backends report neither bindless feature the game's shaders are built on, so the `web` engine falls back to a table of 16 textures (WebGL2's guaranteed count, the rest blank): on WebGL2 wgpu then refuses the table's layout for want of the feature it didn't report (`Validation Error … In Device::create_bind_group_layout`), and on WebGPU it gets a device (`GPU: (wgpu webgpu)`) but hands the browser shader text with the table's WGSL extension, which its parser rejects (`expected extension … enable wgpu_binding_array`). In both cases the canvas stays blank. A shader variant without texture tables, or a wgpu whose browser backends report the features, is what would draw the game in a browser. Also not kept between visits: world saves (they bypass `files` and would be too large for the page's storage anyway). Sound, the clipboard and direct connections to an address (`host:port`) need a desktop; peer-to-peer tickets go through iroh's relay. The build is single-threaded (plain `wasm32-unknown-unknown`, no shared memory): it works in every browser, but the engine's worker threads do not run there, and every pool runs on the page's one thread.

Bringing the renderer up in a browser depends on wgpu: with wgpu 30 its browser backends don't report the bindless features the game's shaders are built on (see the table above), so on the test machines the engine started and loaded the game, and only the renderer could not.

To publish to your own GitHub Pages: fork the repo, open Settings → Pages and set the source to **GitHub Actions**, then push to `master` (or run "Web build (GitHub Pages)" from the Actions tab).

## Following upstream

This fork tracks upstream's `master` and is merged from it regularly. Upstream's own README is kept as [README.upstream.md](README.upstream.md) (it was renamed, not changed, so links inside it still work); when merging upstream, its changes to `README.md` belong there, and this file stays the fork's. The fork's changes are confined to the files listed under [What is different](#what-is-different-from-upstream) plus a few lines in `crates/app` and `crates/engine/src/config.rs` that register the two new names, so conflicts are rare.

## License — [MPL-2.0](LICENSE)

Weft is made by [VortexSo4](https://github.com/VortexSo4) and its contributors under the Mozilla Public License 2.0; this fork keeps the license. The fork's changes were made with the help of AI coding agents (OpenCode) and were run on the test machine described above; where this README says something was not verified, it was not.
