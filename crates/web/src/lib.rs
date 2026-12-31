//! The game as a WebAssembly module for the web/ site on GitHub Pages. It runs the engine on the
//! `web` renderer. Mods are native libraries the engine loads at run time, which a browser can't
//! do, so this build starts the engine alone, without the game mod.

#![cfg(target_arch = "wasm32")]

use wasm_bindgen::prelude::*;
use weft_engine::{Options, Renderers};
use weft_render::{Backend, BackendDesc, Error};

fn web(desc: &BackendDesc) -> Result<Box<dyn Backend>, Error> {
    weft_web::WebBackend::new(desc)
}
const RENDERERS: Renderers = &[("web", web)];

/// Starts the game in the page's canvas; call it from a click, pointer lock needs a gesture.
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
