//! The game as a WebAssembly module for the web/ site on GitHub Pages. It runs the engine on the
//! `web` renderer. Mods are native libraries the engine loads at run time, which a browser can't
//! do, so the game mod is built into this module (see `prepare`), with the game's files.

#![cfg(target_arch = "wasm32")]

use wasm_bindgen::prelude::*;
use weft_engine::{Options, Renderers};
use weft_render::{Backend, BackendDesc, Error};

// The game mod is linked in for its `weft_mod` export alone; this keeps rustc from dropping it
// as a crate nothing here names.
extern crate base;

fn web(desc: &BackendDesc) -> Result<Box<dyn Backend>, Error> {
    weft_web::WebBackend::new(desc)
}
const RENDERERS: Renderers = &[("web", web)];

/// The game's files: every mod's assets and the engine's, as build.rs packed them.
static GAME: &[u8] = include_bytes!(env!("GAME_ZIP"));

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = weftSave)]
    fn save_file(path: &str, data: Option<&[u8]>);
}

#[wasm_bindgen]
pub fn restore_save(path: &str, data: &[u8]) {
    weft_engine::files::restore_save(path, data);
}
unsafe extern "C" {
    /// The game mod's entry, as a loaded library would export it.
    #[link_name = "weft_mod"]
    fn weft_mod() -> *const weft_abi::ModDecl;
}

/// The game mod's entry, as a loaded library would export it.
unsafe fn base_entry() -> *const weft_abi::ModDecl {
    unsafe { weft_mod() }
}

/// Waits for the page's GPU before the game starts: in a browser, wgpu's setup waits on the page's
/// promises, which the game's start can't wait for. Call it before `start`.
#[wasm_bindgen]
pub async fn prepare() -> Result<(), JsValue> {
    console_error_panic_hook::set_once();
    // The engine's log goes to the page's console (no file to write in a browser).
    weft_engine::log::init(None, false, "");
    // The game's files, and the game mod built into this module: a browser can't load libraries.
    weft_engine::files::mount(GAME).map_err(|e| JsValue::from_str(&format!("the game's files: {e}")))?;
    let _ = weft_engine::files::SAVE_WRITE.set(|path, data| save_file(path, data));
    weft_engine::modloader::add_builtin("base", std::path::PathBuf::from("mods/base"), base_entry);
    weft_web::prepare()
        .await
        .map_err(|e| JsValue::from_str(&e.0))
}

/// Starts the game in the page's canvas, after `prepare`; call it from a click, pointer lock
/// needs a gesture.
#[wasm_bindgen]
pub fn start() -> Result<(), JsValue> {
    console_error_panic_hook::set_once();
    let opts = Options {
        run_dir: "weft".into(), // relative paths: no real filesystem in a browser
        cache_dir: "weft/cache".into(),
        mod_dirs: vec!["mods".into()],
        mods_off: Vec::new(),
        gpu_debug: false,
        world: None,
        seed: None,
        screen: None,
        size: (0, 0),
        dev: true,
        automated: false,
        no_vsync: false,
        view: None,
        renderer: Some("web".into()),
    };
    weft_engine::init_workers();
    weft_engine::run(RENDERERS, opts).map_err(|e| JsValue::from_str(&e))
}

/// Starts the game in a world of its own, as `weft --world <name> --seed <n>` does on a desktop:
/// skips the menu, creating the world if it is missing. A test can't click through the menus.
#[wasm_bindgen]
pub fn start_world(world: &str, seed: &str) -> Result<(), JsValue> {
    console_error_panic_hook::set_once();
    let opts = Options {
        run_dir: "weft".into(),
        cache_dir: "weft/cache".into(),
        mod_dirs: vec!["mods".into()],
        mods_off: Vec::new(),
        gpu_debug: false,
        world: Some(world.into()),
        seed: seed.parse().ok(),
        screen: None,
        size: (0, 0),
        dev: true,
        automated: false,
        no_vsync: false,
        view: None,
        renderer: Some("web".into()),
    };
    weft_engine::init_workers();
    weft_engine::run(RENDERERS, opts).map_err(|e| JsValue::from_str(&e))
}

/// A test of what survives a reload: saves the game's settings as the game does, then adds a
/// setting it doesn't know, which the next visit's log (config::load) reports having read.
#[wasm_bindgen]
pub fn mark_settings() -> Result<(), JsValue> {
    let run_dir = std::path::PathBuf::from("weft");
    weft_engine::config::save(&run_dir, "core");
    let path = weft_engine::paths::config(&run_dir).join("core.txt");
    let mut text = weft_engine::files::read_to_string(&path).map_err(|e| JsValue::from_str(&e.to_string()))?;
    text.push_str("zzz_marker = kept\n");
    weft_engine::files::write(&path, text.as_bytes()).map_err(|e| JsValue::from_str(&e.to_string()))
}

/// The text the page read from the system's clipboard for the paste it hands on: a page may read
/// it only during a gesture, and asynchronously, while the game asks for its clipboard as a key
/// is pressed. Call it before the page passes that key on (Ctrl+V in a text field).
#[wasm_bindgen]
pub fn paste(text: &str) {
    weft_engine::clipboard::from_page(text);
}
