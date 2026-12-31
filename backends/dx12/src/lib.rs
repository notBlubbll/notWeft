//! DirectX 12 through wgpu, the API Windows' own GPU drivers are best at. The same code as the
//! `wgpu` backend, pinned to one API: it is what `--renderer dx12` starts, and nothing else is
//! tried if it cannot run.

use weft_render::{Backend, BackendDesc, Error};
use weft_wgpu::WgpuBackend;

/// DirectX 12 only, with no fallback to another API.
pub struct Dx12Backend;

impl Dx12Backend {
    /// Starts the game on DirectX 12, or says why it can't.
    pub fn new(desc: &BackendDesc) -> Result<Box<dyn Backend>, Error> {
        Ok(Box::new(WgpuBackend::with_backends(desc, vec![wgpu::Backends::DX12])?))
    }
}
