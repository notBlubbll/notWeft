//! The game in a browser: WebGPU first, then WebGL2. The same code as the `wgpu` backend over
//! wgpu's browser API; on a desktop it is that API's OpenGL path, which is what WebGL2 is, so
//! `--renderer web` tries it there too.
//!
//! In a browser, wgpu's WebGPU setup waits on the page's promises, which the engine's start can't
//! wait for: `prepare` does that ahead of it, and the renderer starts on what it got.

use weft_render::{Backend, BackendDesc, Error};
use weft_wgpu::WgpuBackend;

#[cfg(not(target_arch = "wasm32"))]
const BACKENDS: &[wgpu::Backends] = &[wgpu::Backends::GL];

/// The browser's WebGPU first: a canvas holds one context, so WebGL2 is tried only where WebGPU
/// could not be used (in the engine's start, on the canvas alone).
#[cfg(target_arch = "wasm32")]
static READY: std::sync::Mutex<Option<weft_wgpu::Ready>> = std::sync::Mutex::new(None);

/// Waits for the browser's WebGPU before the engine starts; where there is none, the renderer
/// starts on WebGL2 instead (a warning in the log says why).
#[cfg(target_arch = "wasm32")]
pub async fn prepare() -> Result<(), Error> {
    let got = WgpuBackend::ready(&[wgpu::Backends::BROWSER_WEBGPU], false).await;
    match got {
        Ok(ready) => *READY.lock().unwrap() = Some(ready),
        Err(e) => log::warn!("the browser's WebGPU, so WebGL2 it is: {e}"),
    }
    Ok(())
}

/// Nothing to wait for before the engine starts.
#[cfg(not(target_arch = "wasm32"))]
pub async fn prepare() -> Result<(), Error> {
    Ok(())
}

/// WebGPU or WebGL2 in a browser, OpenGL on a desktop.
pub struct WebBackend;

impl WebBackend {
    /// Starts on the GPU `prepare` waited for in a browser, else on the desktop's OpenGL.
    pub fn new(desc: &BackendDesc) -> Result<Box<dyn Backend>, Error> {
        #[cfg(not(target_arch = "wasm32"))]
        {
            Ok(Box::new(WgpuBackend::with_backends(desc, BACKENDS.to_vec())?))
        }
        #[cfg(target_arch = "wasm32")]
        {
            // The canvas holds one context: where WebGPU had none, WebGL2 takes it.
            match READY.lock().unwrap().take() {
                Some(ready) => Ok(Box::new(WgpuBackend::with_ready(desc, ready)?)),
                None => Ok(Box::new(WgpuBackend::with_backends(desc, vec![wgpu::Backends::GL])?)),
            }
        }
    }
}
