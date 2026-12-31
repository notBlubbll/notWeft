//! The game in a browser: WebGL2 first, then WebGPU. The same code as the `wgpu` backend over
//! wgpu's browser API; on a desktop it is that API's OpenGL path, which is what WebGL2 is, so
//! `--renderer web` tries it there too.

use weft_render::{Backend, BackendDesc, Error};
use weft_wgpu::WgpuBackend;

// WebGL2 is set up synchronously, so the game can start on it; the browser's WebGPU is set up
// through a JS promise, which cannot be waited on synchronously.
#[cfg(target_arch = "wasm32")]
const BACKENDS: &[wgpu::Backends] = &[wgpu::Backends::GL, wgpu::Backends::BROWSER_WEBGPU];

#[cfg(not(target_arch = "wasm32"))]
const BACKENDS: &[wgpu::Backends] = &[wgpu::Backends::GL];

/// WebGL2 or WebGPU in a browser, OpenGL on a desktop.
pub struct WebBackend;

impl WebBackend {
    /// Starts on the browser's WebGL2 (OpenGL on a desktop), else its WebGPU.
    pub fn new(desc: &BackendDesc) -> Result<Box<dyn Backend>, Error> {
        Ok(Box::new(WgpuBackend::with_backends(desc, BACKENDS.to_vec())?))
    }
}
