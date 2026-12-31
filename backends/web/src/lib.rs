//! The game in a browser: WebGPU, or WebGL2 where the browser has no WebGPU. The same code as
//! the `wgpu` backend over wgpu's browser API; on a desktop it is that API's OpenGL path, which
//! is what WebGL2 is, so `--renderer web` tries it there too.

use weft_render::{Backend, BackendDesc, Error};
use weft_wgpu::WgpuBackend;

#[cfg(target_arch = "wasm32")]
const BACKENDS: &[wgpu::Backends] = &[wgpu::Backends::BROWSER_WEBGPU, wgpu::Backends::GL];

#[cfg(not(target_arch = "wasm32"))]
const BACKENDS: &[wgpu::Backends] = &[wgpu::Backends::GL];

/// WebGPU or WebGL2 in a browser, OpenGL on a desktop.
pub struct WebBackend;

impl WebBackend {
    /// Starts on the browser's WebGPU, else its WebGL2 (OpenGL on a desktop).
    pub fn new(desc: &BackendDesc) -> Result<Box<dyn Backend>, Error> {
        Ok(Box::new(WgpuBackend::with_backends(desc, BACKENDS.to_vec())?))
    }
}
