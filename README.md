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

- [`backends/wgpu/src/lib.rs`](backends/wgpu/src/lib.rs) — `WgpuBackend::with_backends(desc, backends)`: the same backend on the wgpu APIs you name, tried in order, with no fallback to another. `new` uses it with the platform's own API first, as before. `ready(backends, debug).await` and `with_ready(desc, ready)` let a browser wait for its GPU before the engine starts. In a browser, where wgpu's backends report no bindless features, the renderer stacks textures as layers of array textures (see [`weft_render::set_texture_layers`](crates/render/src/lib.rs), set by `weft_web::prepare` before shaders are parsed) and, where the GPU reports no immediates, writes each draw's immediates into a buffer itself ([`set_software_immediates`](crates/render/src/lib.rs)).
- [`backends/dx12`](backends/dx12) — `weft_dx12`: DirectX 12 only, through wgpu. If it cannot run, nothing else is tried: you asked for DX12.
- [`backends/web`](backends/web) — `weft_web`: in a browser, WebGPU first (`prepare()` waits for it ahead of the engine's start, since wgpu's setup there waits on the page's promises), then WebGL2; on a desktop, wgpu's OpenGL path, which is what WebGL2 is.
- [`crates/web`](crates/web) — `weft_web_app`: the game as a WebAssembly module (wasm-bindgen), the engine on the `web` engine, with the game mod `base` linked in and every mod's and the engine's files packed into an archive the module carries (`build.rs`): `prepare()` then `start()`. It mirrors [`crates/android`](crates/android).
- [`web/`](web) — the page the module runs in (a canvas, a "Click to play" button and a status line), and [`pages.yml`](.github/workflows/pages.yml) that builds the module and deploys the page.
- [`crates/render`](crates/render) — with layers, a shader's sampling of textures goes through small accessors the crate generates for the three forms the game's shaders use (`textureSample`, `textureSampleLevel`, `textureSampleGrad`), so no binding array is needed; with software immediates, `var<immediate>` becomes a storage buffer in group 0. Both are set before shaders are parsed.
- [`crates/engine`](crates/engine) — `files.rs` reads the engine's files (disk everywhere; in a browser the mounted archive, plus what it wrote, which it keeps in the page's storage when small, so settings survive a reload); the language, model, shader and pack files go through it too. A few `#[cfg(target_arch = "wasm32")]` guards cover what a library has no API for on a plain wasm target (tokio's sockets, mimalloc, arboard, kira's streaming sounds, libloading, iroh's socket binding, and `std::time::Instant`, which panics in a browser — the engine uses [`web-time`](https://crates.io/crates/web-time) instead, which is `std` on every other target). There the window's canvas is put in the page, the log goes to the console, and the work pools run on the page's one thread.

## Render engines

Pick one at start: `weft --renderer dx12`, or in Settings under the renderer choice (taken at the next start). If the chosen one cannot run on the machine, the game logs why and tries the others in turn.

| Engine | What it is | Status here |
|---|---|---|
| `vulkan` | Upstream's own backend (ash), the default | unchanged |
| `wgpu` | wgpu 30: DX12 on Windows, Metal on macOS, Vulkan elsewhere | unchanged, plus `with_backends` |
| `dx12` | wgpu pinned to DirectX 12 | **runs**: on the test machine (Windows, GeForce GTX 1080) the game started on `wgpu dx12` and rendered a world at about 56 fps in a 45 s run, with no renderer errors |
| `web` | WebGPU first, then WebGL2 in a browser; OpenGL (wgpu's GL backend) on a desktop | **desktop**: wgpu 30's GL backend reports neither bindless feature the game needs (see below), so on the test machine the game logged why and fell back to Vulkan as designed — it will do the same on any desktop until wgpu's GL backend grows them. **browser**: where the GPU reports no bindless features the engine stacks textures as layers of array textures. In headless Chrome Beta 161 on the test machine (WebGPU) the game draws: the capture shows its title, menu and background. WebGL2 is the fallback where a browser has no usable WebGPU; on the test machine wgpu's WebGL2 backend then rejects the game's per-draw buffers, which its shaders read in the vertex stage (wgpu reports no vertex-stage storage for a browser's GL device), so nothing is drawn there |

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

Two tools are in [`web/`](web): `gputest.html` clears a WebGPU canvas to red (open it where the game stays dark, to see whether the browser's WebGPU canvas shows at all), and `headless.mjs` opens the game in headless Chrome, waits, saves a screenshot and prints what the page logged:

```sh
node web/headless.mjs "http://localhost:8000/?auto=1" menu.png 45     # CHROME=<path> for another Chrome
```

`?auto=1` starts the game without a click (a click asks for pointer lock, which a script can't), `?gl=1` starts on WebGL2 even where the browser has WebGPU, and `?world=name&seed=n` opens a world directly, as `weft --world` does on a desktop. On a machine with several keyboard layouts a browser may name a key from a layout other than the one you type with (a `:` typed as `Ü`): the page notices from the browser's own layout map (where it has one, as Chrome does) and the keys typed, and then names each key from its position on the keyboard the machine types with (US or German); `?keys=us` or `?keys=de` forces one. Ctrl+V pastes the system's clipboard into a text field and Ctrl+C/X copy to it (the page reads and writes it with the browser's leave).

What works and what does not in a browser today:

- **Works**: loading the page and the module, the game's files (the archive is mounted: 1,518 files), the game mod `base` built into it (the log says `1 mods, 641 blocks …`), waiting for the page's GPU (`prepare()`), the engine's start: its canvas, input and the log in the browser console, and the game's settings: what it writes through the engine's `files` (`config::save`) is kept in the page's storage and read back on the next visit (after saving, a reload logs `1 kept from an earlier visit`). On WebGPU the game is drawn: headless Chrome Beta 161 on the test machine shows the title, the menu and the textured background. A world opens there too (`?world=name&seed=n` starts in one): the world's server and its terrain, which the engine gives threads of their own on a desktop, are stepped by the game's frame instead, and the capture shows the sky, the terrain with its blocks and trees textured, the crosshair and the HUD, the log `Player joined`; the inventory (E) shows the character.
- **Rendering**: use WebGPU. The desktop and browser shaders use the same reversed depth range (1 at the near plane, 0 at infinity). The browser waits for GPU readbacks before reusing a frame slot, and unpacks terrain in smaller batches on the page thread. It uses separate buffers for the occlusion counters and groups textures into arrays by size. The console reports `textures without a place` if a pack exceeds the available classes.
- **Saves**: the browser stores worlds and player inventories in IndexedDB for this site and browser profile. Use Save and Quit before closing the tab. Open a world in only one tab at a time. Clearing site data removes these saves.
- **Limitations**: WebGL2 lacks the storage buffers these shaders require. Click to play so the browser can enable audio and mouse capture. The single-threaded WebAssembly build runs the server and terrain generation on the page thread, so loading can take longer.

New browser profiles start with a 100° field of view, a view distance of 10 cubes, and GUI scale 2. Saved settings take precedence. The renderer requests 2× MSAA and falls back to 1× when WebGPU lacks 2× support. Select 4× in Video Settings for antialiasing on those devices.

### Browser multiplayer

Start the normal dedicated server and the WebSocket gateway in separate terminals:

```sh
weft server --world myworld --port 27182
cargo run --release -p weft-ws -- 127.0.0.1:27183 127.0.0.1:27182
```

In **Multiplayer**, join `ws://127.0.0.1:27183` or open [the local gateway from Pages](https://notblubbll.github.io/notWeft/?server=ws%3A%2F%2F127.0.0.1%3A27183) and click Play. Allow local network access if prompted. For another computer, use `wss://play.example.org/` or `play.example.org:443`. Bare remote hosts use WSS; loopback defaults to WS on 27183. `?server=` takes a URL-encoded gateway address. Saved servers are local to the browser profile.

The gateway accepts one fixed upstream. Weft serves its ticket over TCP and the game over QUIC/UDP on the same port. Keep both reachable from the gateway on a trusted network. Use matching game versions and mods. Native clients still use the original address or ticket.

For public hosting, terminate TLS at a reverse proxy forwarding WebSocket upgrades to `127.0.0.1:27183/`. The gateway accepts origins `https://notblubbll.github.io` and `http://127.0.0.1:8765` by default. Extra positional arguments after the upstream **replace** that list with exact page origins. Origin checks are not access control; use a server whitelist for private games.

Each browser profile stores a random credential per gateway URL. The gateway uses it to establish a separate iroh player identity. Only join trusted gateways: they can act as that player on their upstream. Clearing site data or changing the gateway URL gives you a new identity. The browser does not host games or join raw iroh tickets.

Bringing the renderer up in a browser depends on wgpu: with wgpu 30 its browser backends don't report the bindless features the game's shaders are built on (see the table above), so on the test machines the engine started and loaded the game, and only the renderer could not.

To publish to your own GitHub Pages: fork the repo, open Settings → Pages and set the source to **GitHub Actions**, then push to `master` (or run "Web build (GitHub Pages)" from the Actions tab).

## Following upstream

This fork tracks upstream's `master` and is merged from it regularly. Upstream's own README is kept as [README.upstream.md](README.upstream.md) (it was renamed, not changed, so links inside it still work); when merging upstream, its changes to `README.md` belong there, and this file stays the fork's. The fork's changes are confined to the files listed under [What is different](#what-is-different-from-upstream) plus a few lines in `crates/app` and `crates/engine/src/config.rs` that register the two new names, so conflicts are rare.

## License — [MPL-2.0](LICENSE)

Weft is made by [VortexSo4](https://github.com/VortexSo4) and its contributors under the Mozilla Public License 2.0; this fork keeps the license. The fork's changes were made with the help of AI coding agents (OpenCode) and were run on the test machine described above; where this README says something was not verified, it was not.
