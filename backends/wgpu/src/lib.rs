//! wgpu backend: Metal, DX12 or Vulkan through one API, for machines the Vulkan backend can't
//! run on (macOS, drivers without Vulkan 1.3). The same model as the Vulkan backend: textures in
//! one table (group 0), per-draw buffers in group 1, push constants as immediates.
//! Named single-API variants live in `backends/dx12` and `backends/web`.
//!
//! What wgpu doesn't have is made here: buffers the CPU writes keep a copy that goes up whole when
//! it changed, buffers it reads are copied out after the frames that used them, and the per-draw
//! buffers become bind groups, kept while they are in use.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use weft_render::*;

const FRAMES: usize = 2;
/// Timestamp queries per frame: start, after uploads, marks, end.
const MAX_MARKS: u32 = 16;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// Bind groups not used for this many frames are dropped (a buffer bound at offsets that move).
const KEEP_GROUPS: u64 = 120;

/// What the CPU sees of a `usage::HOST` or `usage::READBACK` buffer, which the Vulkan backend
/// keeps in memory both share. A frame that may have written it copies it into this slot's
/// staging, and from there it comes into `bytes` once the slot comes round.
struct Mirror {
    bytes: Vec<u8>,
    /// `usage::HOST`: the CPU writes `bytes`, sent whole at the end of a frame they changed in.
    host: bool,
    dirty: bool,
    staging: [Option<wgpu::Buffer>; FRAMES],
    /// Where a slot's staging is still mapped, its mapping not yet done: a browser's callbacks
    /// only run between frames. Nothing is copied into it until it has been read.
    pending: [bool; FRAMES],
}

struct Buffer {
    raw: wgpu::Buffer,
    mirror: Option<Mirror>,
}

struct Texture {
    raw: wgpu::Texture,
    view: wgpu::TextureView,
    desc: TextureDesc,
    /// Index into the texture table, `u32::MAX` for depth.
    index: u32,
    /// Its layer, where textures are layers of array textures (see `Layers`).
    layer: u32,
    /// The mip levels its texture has: a layer of a class's has as many as the class, which is
    /// as many as the first texture placed in it asked for.
    levels: u32,
}

enum Kind {
    Render(wgpu::RenderPipeline),
    Compute(wgpu::ComputePipeline),
}

struct Pipeline {
    kind: Kind,
    /// Group 1, when the shader has buffers.
    group: Option<wgpu::BindGroupLayout>,
    buffers: Vec<u32>,
    /// Of those, the ones it may write.
    writes: Vec<u32>,
    immediates: u32,
    label: String,
}

/// Every sampled texture by index, and the bind groups made of them. A pass drawing into one of
/// them gets a group with a blank in its place: wgpu refuses a texture bound while drawn to.
struct Table {
    layout: wgpu::BindGroupLayout,
    samplers: [wgpu::Sampler; SAMPLER_COUNT],
    blank: wgpu::TextureView,
    views: Vec<Option<wgpu::TextureView>>,
    free: Vec<u32>,
    /// By the index left out (`u32::MAX`: none); emptied when a texture comes or goes.
    groups: HashMap<u32, wgpu::BindGroup>,
    /// The device takes fewer views than the layout has; otherwise blanks fill the rest.
    partial: bool,
    /// The textures a group binds: the size of the shaders' table.
    size: usize,
    /// The classes the groups bound, by [`Layers::version`]: one made since has them made again.
    layers_version: u64,
}

impl Table {
    fn group(&mut self, device: &wgpu::Device, without: u32, immediates: Option<&wgpu::Buffer>) -> wgpu::BindGroup {
        if let Some(g) = self.groups.get(&without) {
            return g.clone();
        }
        let n = if self.partial && self.size == MAX_TEXTURES as usize { self.views.len().max(1) } else { self.size };
        let views: Vec<&wgpu::TextureView> = (0..n)
            .map(|i| match self.views.get(i) {
                Some(Some(v)) if i as u32 != without => v,
                _ => &self.blank,
            })
            .collect();
        let mut entries = vec![wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureViewArray(&views) }];
        for (i, s) in self.samplers.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry { binding: 1 + i as u32, resource: wgpu::BindingResource::Sampler(s) });
        }
        if let Some(raw) = immediates {
            entries.push(wgpu::BindGroupEntry {
                binding: weft_render::IMMEDIATE_BINDING,
                resource: wgpu::BindingResource::Buffer(immediate_binding(raw)),
            });
        }
        let g = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("textures"), layout: &self.layout, entries: &entries });
        self.groups.insert(without, g.clone());
        g
    }
}

/// Textures as layers of array textures, for a GPU that binds few at once (a browser's, see
/// `weft_render::set_texture_layers`): those of one format and mip count near one size in the
/// layers of one array texture, a class; shaders find them through the entries buffer. Each
/// texture is still its own: its layer has at least its size and its mips, and its entry says
/// how big it is there.
struct Layers {
    /// Class 0 is the blank: one layer of nothing, where every texture without a place is.
    classes: Vec<Option<Class>>,
    blank: wgpu::TextureView,
    /// The blank as one layer: what a texture without a place is drawn as, when drawn into.
    blank_layer: wgpu::TextureView,
    /// Which layer of which class a texture is: an entry per texture, a texel each, in a
    /// texture, as a GPU may not let the vertex stage read a buffer.
    entries: wgpu::Texture,
    entry_view: wgpu::TextureView,
    /// Each texture's own size, the same way: a layer may be larger than its texture.
    extent: wgpu::Texture,
    extent_view: wgpu::TextureView,
    /// The entries as last written: `class << 16 | layer`, and each texture's own
    /// `width | height << 16`.
    table: Vec<u32>,
    sizes: Vec<u32>,
    free: Vec<u32>,
    /// Layers a class holds at most: the device's limit on a texture's third dimension.
    limit: u32,
    /// Textures that found no place, and are drawn as the blank.
    misses: u32,
    /// What those were, for the log: each kind once, with how many.
    missed: Vec<(String, u32)>,
    /// Misses as last reported.
    reported: u32,
    /// Entries of the table given out so far: the table itself is made whole, up front.
    used: u32,
    /// The class the last texture drawn into of a size took: the next one takes another, as a
    /// pass can't read the class of what it draws into, and chains of passes read the one before.
    last_target: std::collections::HashMap<(u32, u32, u32, wgpu::TextureFormat), usize>,
    /// Grows with every class made: a group made before bound the blank in its place.
    version: u64,
}

struct Class {
    raw: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
    mips: u32,
    format: wgpu::TextureFormat,
    capacity: u32,
    next: u32,
    free: Vec<u32>,
    /// Whether it holds textures the game draws into, which a pass can't read the class of.
    target: bool,
}

impl Layers {
    /// What one class holds at most, in bytes: a browser's memory is not the desktop's, but a
    /// class is made whole up front, so it must hold what the game loads into one.
    const BUDGET: u64 = 64 << 20;

    fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Layers {
        let blank = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("blank textures"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        // The table sees it as an array, as the classes; a texture without a place is its layer.
        let view =
            blank.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        let blank_layer = blank.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2),
            base_array_layer: 0,
            array_layer_count: Some(1),
            ..Default::default()
        });
        let empty = Class {
            raw: blank,
            view: view.clone(),
            width: 1,
            height: 1,
            mips: 1,
            format: wgpu::TextureFormat::Rgba8Unorm,
            capacity: 1,
            next: 1,
            free: Vec::new(),
            target: false,
        };
        let entries = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("texture entries"),
            size: wgpu::Extent3d { width: Self::ENTRY_ROW, height: MAX_TEXTURES / Self::ENTRY_ROW, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let entry_view = entries.create_view(&Default::default());
        // Each texture's own size, alongside: see `write_row`.
        let extent = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("texture extents"),
            size: wgpu::Extent3d { width: Self::ENTRY_ROW, height: MAX_TEXTURES / Self::ENTRY_ROW, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Uint,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let extent_view = extent.create_view(&Default::default());
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &extent, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &vec![0u8; MAX_TEXTURES as usize * 4],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(Self::ENTRY_ROW * 4), rows_per_image: None },
            wgpu::Extent3d { width: Self::ENTRY_ROW, height: MAX_TEXTURES / Self::ENTRY_ROW, depth_or_array_layers: 1 },
        );
        // Every entry is the blank's until a texture takes it.
        queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &entries, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &vec![0u8; MAX_TEXTURES as usize * 4],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(Self::ENTRY_ROW * 4), rows_per_image: None },
            wgpu::Extent3d { width: Self::ENTRY_ROW, height: MAX_TEXTURES / Self::ENTRY_ROW, depth_or_array_layers: 1 },
        );
        let classes = std::iter::once(Some(empty))
            .chain((1..weft_render::LAYER_CLASSES).map(|_| None))
            .collect();
        Layers {
            classes,
            blank: view,
            blank_layer,
            entries,
            entry_view,
            extent,
            extent_view,
            table: vec![0; MAX_TEXTURES as usize],
            sizes: vec![0; MAX_TEXTURES as usize],
            free: Vec::new(),
            limit: device.limits().max_texture_array_layers,
            misses: 0,
            missed: Vec::new(),
            reported: 0,
            // Entry zero is returned for a missing texture and skips uploads.
            used: 1,
            last_target: Default::default(),
            version: 0,
        }
    }

    /// Entries per row of the entries texture, and so per copy: a row is 2,048 bytes.
    const ENTRY_ROW: u32 = 256;

    /// The size of a texture's layer. One the game draws into keeps its own size, which the
    /// passes into it fit; any other up to 2048 a side shares a class with everything else whose
    /// longer edge rounds up to the same power of two (16 at least): each sits at the top-left
    /// of its layer, which shaders scale coordinates to (see `shader::accessors`). A browser
    /// binds few classes at once, so fewer shapes means the game's textures fit them.
    fn layer_size(desc: &TextureDesc) -> (u32, u32) {
        let long = desc.width.max(desc.height);
        if desc.render_target || long > 2048 {
            (desc.width, desc.height)
        } else {
            let side = long.next_power_of_two().max(16);
            (side, side)
        }
    }

    /// A class whose layers are `width` by `height`: as many as the budget, and the device, hold.
    fn class(
        device: &wgpu::Device,
        (width, height): (u32, u32),
        bytes_per_pixel: u32,
        mips: u32,
        target: bool,
        format: wgpu::TextureFormat,
        limit: u32,
    ) -> Class {
        let bytes: u64 = (0..mips)
            .map(|m| u64::from((width >> m).max(1)) * u64::from((height >> m).max(1)))
            .sum::<u64>()
            * u64::from(bytes_per_pixel);
        // Full-screen targets alternate between classes. Avoid reserving an
        // entire texture budget for each of the two post-processing images.
        let capacity = (Self::BUDGET / bytes).clamp(1, u64::from(if target { limit.min(4) } else { limit })) as u32;
        // A class holds as many mip levels as the first texture placed in it asks for: what a
        // pass draws into needs its own. The game uploads each of a texture's (see
        // `write_texture`).
        let raw = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("textures of one size"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: capacity },
            mip_level_count: mips,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        // Even a single large layer must match the shader's texture_2d_array.
        let view =
            raw.create_view(&wgpu::TextureViewDescriptor { dimension: Some(wgpu::TextureViewDimension::D2Array), ..Default::default() });
        Class { view, width, height, mips, format, capacity, next: 0, free: Vec::new(), target, raw }
    }

    /// The blank, for a texture that found no place: counted, with what it was.
    fn blank(&mut self, desc: &TextureDesc, format: wgpu::TextureFormat, why: &str) -> (wgpu::Texture, wgpu::TextureView, u32, u32) {
        self.misses += 1;
        let kind = format!(
            "{why}: {}x{} mips {} {format:?}{}",
            desc.width,
            desc.height,
            desc.mips,
            if desc.render_target { " target" } else { "" }
        );
        // Kinds are kept for the log, a few: beyond those only the count.
        let room = self.missed.len() < 64;
        match self.missed.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, n)) => *n += 1,
            None if room => self.missed.push((kind, 1)),
            None => {}
        }
        (self.classes[0].as_ref().unwrap().raw.clone(), self.blank_layer.clone(), 0, 0)
    }

    /// A texture's class, which a pass drawing into it leaves out of the table.
    fn class_of(&self, entry: u32) -> u32 {
        self.table[entry as usize] >> 16
    }

    /// A place for a texture of `desc`: its class's texture, the view of its layer, its entry
    /// and the layer. A texture without a place is the blank, which is drawn as nothing.
    fn place(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        desc: &TextureDesc,
        format: wgpu::TextureFormat,
    ) -> (wgpu::Texture, wgpu::TextureView, u32, u32) {
        // Textures the game draws into are a class of their own from those it reads, and take
        // turns between two, as a pass can't read the class of the texture it draws into.
        let target = desc.render_target;
        let (width, height) = Self::layer_size(desc);
        let same = |c: &Class| (c.width, c.height, c.mips, c.format, c.target) == (width, height, desc.mips, format, target);
        let room = |c: &Class| !c.free.is_empty() || c.next < c.capacity;
        let key = (width, height, desc.mips, format);
        let last = if target { self.last_target.get(&key).copied() } else { None };
        let class = if let Some(class) = self.classes.iter().enumerate().position(|(k, c)| {
            c.as_ref()
                .is_some_and(|c| same(c) && room(c) && Some(k) != last)
        }) {
            class
        } else if let Some(free) = self.classes.iter().position(Option::is_none) {
            let class = Self::class(device, (width, height), desc.format.bytes_per_pixel(), desc.mips, target, format, self.limit);
            self.classes[free] = Some(class);
            self.version += 1;
            free
        } else {
            return self.blank(desc, format, "no class slot");
        };
        let c = self.classes[class].as_mut().unwrap();
        let free = c.free.pop();
        let Some(layer) = free.or_else(|| {
            (c.next < c.capacity).then(|| {
                c.next += 1;
                c.next - 1
            })
        }) else {
            return self.blank(desc, format, "no layer");
        };
        let entry = match self.free.pop() {
            Some(entry) => entry,
            None if self.used < MAX_TEXTURES => {
                self.used += 1;
                self.used - 1
            }
            // The table is full: nothing more can be told apart.
            None => return self.blank(desc, format, "no entry"),
        };
        self.table[entry as usize] = ((class as u32) << 16) | layer;
        self.sizes[entry as usize] = desc.width | desc.height << 16;
        if target {
            self.last_target.insert(key, class);
        }
        let view = c.raw.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2),
            base_array_layer: layer,
            array_layer_count: Some(1),
            ..Default::default()
        });
        let raw = c.raw.clone();
        self.write_row(queue, entry);
        (raw, view, entry, layer)
    }

    /// The table as a pass binds it: the classes' arrays, a class a pass draws into left out and
    /// the blank in its place, as wgpu refuses a texture bound while drawn to.
    fn group(&mut self, device: &wgpu::Device, table: &mut Table, without: u32, immediates: Option<&wgpu::Buffer>) -> wgpu::BindGroup {
        // A class made since the groups were bound the blank in its place: they are made again.
        if table.layers_version != self.version {
            table.groups.clear();
            table.layers_version = self.version;
        }
        if let Some(g) = table.groups.get(&without) {
            return g.clone();
        }
        let mut entries = Vec::with_capacity(weft_render::LAYER_CLASSES as usize + 2 + SAMPLER_COUNT);
        for (k, class) in self.classes.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry {
                binding: k as u32,
                resource: wgpu::BindingResource::TextureView(match class {
                    Some(c) if k as u32 != without => &c.view,
                    _ => &self.blank,
                }),
            });
        }
        entries.push(wgpu::BindGroupEntry {
            binding: weft_render::LAYER_CLASSES,
            resource: wgpu::BindingResource::TextureView(&self.entry_view),
        });
        for (i, s) in table.samplers.iter().enumerate() {
            entries.push(wgpu::BindGroupEntry {
                binding: weft_render::LAYER_CLASSES + 1 + i as u32,
                resource: wgpu::BindingResource::Sampler(s),
            });
        }
        entries.push(wgpu::BindGroupEntry {
            binding: weft_render::LAYER_EXTENT_BINDING,
            resource: wgpu::BindingResource::TextureView(&self.extent_view),
        });
        if let Some(raw) = immediates {
            entries.push(wgpu::BindGroupEntry {
                binding: weft_render::IMMEDIATE_BINDING,
                resource: wgpu::BindingResource::Buffer(immediate_binding(raw)),
            });
        }
        let g = device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("textures"), layout: &table.layout, entries: &entries });
        table.groups.insert(without, g.clone());
        g
    }

    /// Gives a texture back its entry and its layer.
    fn release(&mut self, queue: &wgpu::Queue, entry: u32) {
        let e = self.table[entry as usize];
        if e == 0 {
            return;
        }
        let (class, layer) = (e >> 16, e & 0xffff);
        self.table[entry as usize] = 0;
        self.sizes[entry as usize] = 0;
        self.write_row(queue, entry);
        self.free.push(entry);
        if class != 0 {
            let k = class as usize;
            let c = self.classes[k].as_mut().unwrap();
            c.free.push(layer);
            // Resizing the viewport or a preview must not permanently consume
            // a new class for each size.
            if c.free.len() == c.next as usize {
                self.classes[k] = None;
                self.last_target.retain(|_, v| *v != k);
                self.version += 1;
            }
        }
    }

    /// Writes the row of the entries texture an entry is in, and of the sizes'.
    fn write_row(&self, queue: &wgpu::Queue, entry: u32) {
        fn write(queue: &wgpu::Queue, texture: &wgpu::Texture, row: u32, bytes: Vec<u8>) {
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: row, z: 0 },
                    aspect: wgpu::TextureAspect::All,
                },
                &bytes,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(Layers::ENTRY_ROW * 4), rows_per_image: None },
                wgpu::Extent3d { width: Layers::ENTRY_ROW, height: 1, depth_or_array_layers: 1 },
            );
        }
        let row = entry >> 8;
        let (a, b) = (row as usize * Self::ENTRY_ROW as usize, (row as usize + 1) * Self::ENTRY_ROW as usize);
        write(
            queue,
            &self.entries,
            row,
            self.table[a..b]
                .iter()
                .flat_map(|e| e.to_le_bytes())
                .collect(),
        );
        write(
            queue,
            &self.extent,
            row,
            self.sizes[a..b]
                .iter()
                .flat_map(|e| e.to_le_bytes())
                .collect(),
        );
    }
}

/// The immediates of every draw where the GPU has none of its own: one buffer, a region per frame
/// slot, each draw's values at an offset (256-byte aligned, as a binding's offset must be) that
/// the pass binds the buffer at.
struct Immediates {
    raw: wgpu::Buffer,
    /// Reused staging area for one frame. Queue::write_buffer copies it before returning.
    pending: Vec<u8>,
}

/// The immediates a frame has room for.
const IMMEDIATE_REGION: u64 = 16 << 20;

// Binding the entire buffer would make any nonzero dynamic offset overrun it.
const IMMEDIATE_SLOT: u64 = 256;
fn immediate_binding(raw: &wgpu::Buffer) -> wgpu::BufferBinding<'_> {
    wgpu::BufferBinding { buffer: raw, offset: 0, size: std::num::NonZeroU64::new(IMMEDIATE_SLOT) }
}

/// A frame slot: its last submission and what to read back once that is done.
#[derive(Default)]
struct Frame {
    submission: Option<wgpu::SubmissionIndex>,
    waited: bool,
    /// Readback buffers whose staging for this slot is being mapped.
    maps: Vec<(u32, Arc<AtomicBool>)>,
    marks: u32,
    times: Option<Arc<AtomicBool>>,
}

/// Timestamps, when the device can write them anywhere in a frame.
struct Timer {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    read: [wgpu::Buffer; FRAMES],
    period: f32,
}

/// Small pipelines of the backend's own, for what wgpu can't do directly.
struct Internal {
    /// Depth into a tightly packed buffer (`Cmd::CopyDepthToBuffer`).
    depth: wgpu::ComputePipeline,
    depth_msaa: Option<wgpu::ComputePipeline>,
    /// Indirect draws past the count zeroed into `scratch`, where draws with a count don't work.
    /// With an empty group 0: its buffers are group 1, where every shader has them.
    compact: Option<(wgpu::ComputePipeline, wgpu::BindGroup)>,
    scratch: Option<(wgpu::Buffer, u64)>,
}

/// A pipeline and its buffers: binding, buffer, offset, size.
type GroupKey = (u32, Vec<(u32, u32, u64, u64)>);

/// A GPU wgpu picked, with its device: what a browser has to wait for before the engine starts,
/// since its promises can't be waited for from inside the engine's start.
pub struct Ready {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub info: wgpu::AdapterInfo,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// The textures its table holds (`weft_render::set_texture_table` is called with it).
    pub table: u32,
}

pub struct WgpuBackend {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// What the surface is drawn as: its format, with sRGB if it lacks it.
    view_format: wgpu::TextureFormat,
    want_size: (u32, u32),
    dirty_surface: bool,
    current: Option<wgpu::SurfaceTexture>,
    frames: Vec<Frame>,
    slot: usize,
    buffers: Slab<Buffer>,
    textures: Slab<Texture>,
    pipelines: Slab<Pipeline>,
    // WebGPU translates the entire Naga module even for a single entry point.
    // Share it across passes, sample counts and subsequent world loads.
    #[cfg(target_arch = "wasm32")]
    shader_modules: HashMap<u64, wgpu::ShaderModule>,
    variants: PipelineVariants,
    msaa_mask: u32,
    table: Table,
    /// Textures as layers of array textures, where the GPU binds few (see `weft_render::set_texture_layers`).
    layers: Option<Layers>,
    /// The immediates of every draw where the GPU has none of its own (see
    /// `weft_render::set_software_immediates`).
    immediates: Option<Immediates>,
    /// Group 1 bind groups by what is in them, with the frame they were last used in.
    groups: HashMap<GroupKey, (wgpu::BindGroup, u64)>,
    frame_no: u64,
    internal: Internal,
    timer: Option<Timer>,
    gpu_times: Vec<f32>,
    capture_requested: bool,
    capture: Option<(wgpu::Buffer, u32, u32, u32)>,
    device_name: String,
    /// `wgpu` and the API under it.
    name: String,
    present_modes: Vec<wgpu::PresentMode>,
}

fn err<E: std::fmt::Display>(what: &str) -> impl FnOnce(E) -> Error + '_ {
    move |e| Error(format!("{what}: {e}"))
}

/// The backends tried, in order: the platform's own API first, any after it. `WGPU_BACKEND`
/// chooses instead.
fn backends() -> Vec<wgpu::Backends> {
    if let Some(b) = wgpu::Backends::from_env() {
        return vec![b];
    }
    let own = if cfg!(windows) {
        wgpu::Backends::DX12
    } else if cfg!(target_os = "macos") {
        wgpu::Backends::METAL
    } else {
        wgpu::Backends::VULKAN
    };
    vec![own, wgpu::Backends::PRIMARY]
}

fn wgsl(name: &str, source: &str) -> Result<naga::Module, Error> {
    naga::front::wgsl::parse_str(source).map_err(|e| Error(format!("{name}: {}", e.emit_to_string(source))))
}

impl WgpuBackend {
    pub fn new(desc: &BackendDesc) -> Result<WgpuBackend, Error> {
        Self::with_backends(desc, backends())
    }

    /// The same backend on the given APIs of wgpu's only, tried in order, with no fallback to another.
    pub fn with_backends(desc: &BackendDesc, backends: Vec<wgpu::Backends>) -> Result<WgpuBackend, Error> {
        let display = desc
            .window
            .display_handle()
            .map_err(err("display handle"))?
            .as_raw();
        let window = desc
            .window
            .window_handle()
            .map_err(err("window handle"))?
            .as_raw();
        let mut tried = Vec::new();
        for backends in backends {
            let instance = Self::instance(backends, desc.debug);
            // SAFETY: the window outlives the backend, which the engine drops first.
            let target = wgpu::SurfaceTargetUnsafe::RawHandle { raw_display_handle: Some(display), raw_window_handle: window };
            let surface = match unsafe { instance.create_surface_unsafe(target) } {
                Ok(surface) => surface,
                // A canvas holds one context, so an API tried after another may not get one: the
                // next is tried, and the reason is kept with the others.
                Err(e) => {
                    tried.push(format!("{backends:?}: creating surface: {e}"));
                    continue;
                }
            };
            let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                ..Default::default()
            }));
            match adapter
                .map_err(|e| e.to_string())
                .and_then(|a| Self::open(desc, surface, a))
            {
                Ok(b) => return Ok(b),
                Err(e) => tried.push(format!("{backends:?}: {e}")),
            }
        }
        Err(Error(tried.join("; ")))
    }

    /// The instance of the wgpu API `backends` names.
    fn instance(backends: wgpu::Backends, debug: bool) -> wgpu::Instance {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            // Indirect calls checked: on DX12 that is also what puts `first_instance` and
            // `base_vertex` into the shaders' builtins.
            flags: if debug { wgpu::InstanceFlags::debugging() } else { wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL },
            ..wgpu::InstanceDescriptor::new_without_display_handle_from_env()
        })
    }

    /// What a device of `adapter` is asked for, and the textures its table holds. `Err` says what
    /// it lacks; in a browser, a GPU that binds few textures gets a small table instead.
    fn request(adapter: &wgpu::Adapter, ask: bool) -> Result<(wgpu::DeviceDescriptor<'static>, wgpu::AdapterInfo, u32), String> {
        #[cfg(not(target_arch = "wasm32"))]
        let _ = ask;
        use wgpu::Features as F;
        let info = adapter.get_info();
        let device_name = info.name.clone();
        let has = adapter.features();
        let bindless = F::TEXTURE_BINDING_ARRAY | F::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING;
        let needed = bindless | F::IMMEDIATES | F::INDIRECT_FIRST_INSTANCE;
        let limits = adapter.limits();
        // On a desktop the GPU must have what the game needs; in a browser, a small table does instead.
        #[cfg(not(target_arch = "wasm32"))]
        if !has.contains(needed) {
            return Err(format!("{device_name} lacks what the game needs: {:?}", needed - has));
        }
        #[cfg(not(target_arch = "wasm32"))]
        if limits.max_binding_array_elements_per_shader_stage < MAX_TEXTURES {
            return Err(format!(
                "{device_name} can bind {} textures at once, the game needs {MAX_TEXTURES}",
                limits.max_binding_array_elements_per_shader_stage
            ));
        }
        #[cfg(target_arch = "wasm32")]
        let _ = device_name;
        let timing = F::TIMESTAMP_QUERY | F::TIMESTAMP_QUERY_INSIDE_ENCODERS | F::TIMESTAMP_QUERY_INSIDE_PASSES;
        let wanted = F::PARTIALLY_BOUND_BINDING_ARRAY
            | F::MULTI_DRAW_INDIRECT_COUNT
            | F::VERTEX_WRITABLE_STORAGE
            | F::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
            | timing;
        let (features, table) = Self::few_textures(&has, &limits, needed, wanted, ask);
        Ok((
            wgpu::DeviceDescriptor { label: Some("weft"), required_features: features, required_limits: limits, ..Default::default() },
            info,
            table,
        ))
    }

    /// The features to ask for and the textures of the table: on a desktop the GPU's own, when it
    /// has what the game needs; in a browser, where wgpu's backends report no bindless features,
    /// a table of what WebGL2 guarantees. The features are asked for only where wgpu's device
    /// request takes them as given (its WebGPU backend): its GL one refuses what the adapter
    /// didn't report.
    #[allow(clippy::too_many_arguments)]
    fn few_textures(
        has: &wgpu::Features,
        limits: &wgpu::Limits,
        needed: wgpu::Features,
        wanted: wgpu::Features,
        ask: bool,
    ) -> (wgpu::Features, u32) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = (has, limits, ask);
            (needed | (*has & wanted), MAX_TEXTURES)
        }
        #[cfg(target_arch = "wasm32")]
        {
            use wgpu::Features as F;
            let few = !(has.contains(F::TEXTURE_BINDING_ARRAY | F::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING)
                && limits.max_binding_array_elements_per_shader_stage >= MAX_TEXTURES);
            let bindless = if few && ask {
                needed & (F::TEXTURE_BINDING_ARRAY | F::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING)
            } else {
                F::empty()
            };
            let table = if few {
                limits
                    .max_binding_array_elements_per_shader_stage
                    .max(weft_render::MIN_TEXTURES)
                    .min(MAX_TEXTURES)
            } else {
                MAX_TEXTURES
            };
            (*has & (needed | wanted) | bindless, table)
        }
    }

    /// Waits for a GPU on `backends`, tried in order, and for its device.
    pub async fn ready(backends: &[wgpu::Backends], debug: bool) -> Result<Ready, Error> {
        let mut tried = Vec::new();
        for &backends in backends {
            let instance = Self::instance(backends, debug);
            let got = async move {
                let adapter = instance
                    .request_adapter(&wgpu::RequestAdapterOptions {
                        power_preference: wgpu::PowerPreference::HighPerformance,
                        ..Default::default()
                    })
                    .await
                    .map_err(|e| e.to_string())?;
                let (request, info, table) = Self::request(&adapter, true)?;
                let (device, queue) = adapter
                    .request_device(&request)
                    .await
                    .map_err(|e| e.to_string())?;
                Ok::<_, String>(Ready { instance, adapter, info, device, queue, table })
            }
            .await;
            match got {
                Ok(ready) => return Ok(ready),
                Err(e) => tried.push(format!("{backends:?}: {e}")),
            }
        }
        Err(Error(tried.join("; ")))
    }

    /// Starts on a GPU `ready` got, on the window.
    pub fn with_ready(desc: &BackendDesc, ready: Ready) -> Result<WgpuBackend, Error> {
        let display = desc
            .window
            .display_handle()
            .map_err(err("display handle"))?
            .as_raw();
        let window = desc
            .window
            .window_handle()
            .map_err(err("window handle"))?
            .as_raw();
        // SAFETY: the window outlives the backend, which the engine drops first.
        let target = wgpu::SurfaceTargetUnsafe::RawHandle { raw_display_handle: Some(display), raw_window_handle: window };
        let surface = unsafe { ready.instance.create_surface_unsafe(target) }.map_err(err("creating surface"))?;
        let Ready { instance: _, adapter, info, device, queue, table } = ready;
        Self::open_device(desc, surface, adapter, info, device, queue, table).map_err(Error)
    }

    /// Opens `adapter`'s device, asked for as this is called.
    fn open(desc: &BackendDesc, surface: wgpu::Surface<'static>, adapter: wgpu::Adapter) -> Result<WgpuBackend, String> {
        let (request, info, table) = Self::request(&adapter, false)?;
        let (device, queue) = pollster::block_on(adapter.request_device(&request)).map_err(|e| e.to_string())?;
        Self::open_device(desc, surface, adapter, info, device, queue, table)
    }

    /// Opens a device that was asked for: its errors are logged from here on.
    fn open_device(
        desc: &BackendDesc,
        surface: wgpu::Surface<'static>,
        adapter: wgpu::Adapter,
        info: wgpu::AdapterInfo,
        device: wgpu::Device,
        queue: wgpu::Queue,
        table: u32,
    ) -> Result<WgpuBackend, String> {
        use wgpu::Features as F;
        // Shaders were parsed for the table the browser build chose (see weft_web::prepare).
        #[cfg(target_arch = "wasm32")]
        let table = {
            let _ = table;
            weft_render::texture_table()
        };
        let (device_name, name) = (info.name.clone(), format!("wgpu {}", info.backend.to_str()));
        let features = device.features();
        if table < MAX_TEXTURES {
            log::warn!("{device_name}: shaders' tables hold {table} textures, the rest is blank");
        }
        let timing = F::TIMESTAMP_QUERY | F::TIMESTAMP_QUERY_INSIDE_ENCODERS | F::TIMESTAMP_QUERY_INSIDE_PASSES;
        device.on_uncaptured_error(Arc::new(|e| match e {
            wgpu::Error::Validation { description, .. } => log::error!(target: "wgpu", "{description}"),
            e => log::error!(target: "wgpu", "{e}"),
        }));
        log::info!("GPU: {device_name} ({name})");

        let caps = surface.get_capabilities(&adapter);
        let format = [wgpu::TextureFormat::Bgra8UnormSrgb, wgpu::TextureFormat::Rgba8UnormSrgb]
            .into_iter()
            .find(|f| caps.formats.contains(f))
            .or_else(|| caps.formats.first().copied())
            .ok_or("the surface has no formats")?;
        let view_format = format.add_srgb_suffix();
        let format_flags = |format: wgpu::TextureFormat| {
            if features.contains(F::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES) {
                adapter.get_texture_format_features(format).flags
            } else {
                format.guaranteed_format_features(features).flags
            }
        };
        let color_flags = format_flags(view_format);
        let depth_flags = format_flags(DEPTH);
        use wgpu::TextureFormatFeatureFlags as Flags;
        let mut msaa_mask = 1;
        if color_flags.contains(Flags::MULTISAMPLE_RESOLVE) {
            for (count, flag) in [(2, Flags::MULTISAMPLE_X2), (4, Flags::MULTISAMPLE_X4), (8, Flags::MULTISAMPLE_X8)] {
                if (color_flags & depth_flags).contains(flag) {
                    msaa_mask |= count;
                }
            }
        }
        let mut usage = wgpu::TextureUsages::RENDER_ATTACHMENT;
        if caps.usages.contains(wgpu::TextureUsages::COPY_SRC) {
            usage |= wgpu::TextureUsages::COPY_SRC;
        }
        let config = wgpu::SurfaceConfiguration {
            usage,
            format,
            width: desc.width.max(1),
            height: desc.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            desired_maximum_frame_latency: FRAMES as u32,
            // Opaque where the surface can be: the game writes the picture's color, not a
            // transparency for the page behind it (a browser's default is premultiplied).
            alpha_mode: if caps.alpha_modes.contains(&wgpu::CompositeAlphaMode::Opaque) {
                wgpu::CompositeAlphaMode::Opaque
            } else {
                caps.alpha_modes
                    .first()
                    .copied()
                    .unwrap_or(wgpu::CompositeAlphaMode::Auto)
            },
            view_formats: if view_format == format { Vec::new() } else { vec![view_format] },
            color_space: Default::default(),
        };

        let all = wgpu::ShaderStages::VERTEX_FRAGMENT | wgpu::ShaderStages::COMPUTE;
        let mut entries = Vec::new();
        if weft_render::texture_layers() {
            // Layers of array textures, and the entries saying of which layer each texture is.
            for k in 0..weft_render::LAYER_CLASSES {
                entries.push(wgpu::BindGroupLayoutEntry {
                    binding: k,
                    visibility: all,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                    count: None,
                });
            }
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: weft_render::LAYER_CLASSES,
                visibility: all,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            });
        } else {
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: all,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: std::num::NonZeroU32::new(table),
            });
        }
        for _ in 0..SAMPLER_COUNT as u32 {
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: entries.len() as u32,
                visibility: all,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            });
        }
        if weft_render::texture_layers() {
            // Each texture's own size, where a layer may be larger than its texture.
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: weft_render::LAYER_EXTENT_BINDING,
                visibility: all,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Uint,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            });
        }
        if weft_render::software_immediates() {
            // Where the GPU has no immediates, they are a buffer each draw's values are written to.
            entries.push(wgpu::BindGroupLayoutEntry {
                binding: weft_render::IMMEDIATE_BINDING,
                visibility: all,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: true,
                    min_binding_size: None,
                },
                count: None,
            });
        }
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("textures"), entries: &entries });
        let sampler = |filter: wgpu::FilterMode, address: wgpu::AddressMode, mips: bool| {
            // The filtered sampler gets anisotropy: block faces at grazing angles stay sharp.
            let aniso = filter == wgpu::FilterMode::Linear && mips;
            device.create_sampler(&wgpu::SamplerDescriptor {
                address_mode_u: address,
                address_mode_v: address,
                mag_filter: filter,
                min_filter: filter,
                mipmap_filter: if mips { wgpu::MipmapFilterMode::Linear } else { wgpu::MipmapFilterMode::Nearest },
                lod_max_clamp: if mips { 32.0 } else { 0.0 },
                anisotropy_clamp: if aniso { 8 } else { 1 },
                ..Default::default()
            })
        };
        use wgpu::{AddressMode, FilterMode};
        let samplers = [
            sampler(FilterMode::Nearest, AddressMode::ClampToEdge, false),
            sampler(FilterMode::Linear, AddressMode::ClampToEdge, false),
            sampler(FilterMode::Nearest, AddressMode::ClampToEdge, true),
            sampler(FilterMode::Linear, AddressMode::ClampToEdge, true),
            sampler(FilterMode::Linear, AddressMode::Repeat, true),
        ];
        let blank = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("blank"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());

        // DX12 draws with a count leave `first_instance` out of `instance_index`, which every
        // world draw goes by (wgpu-hal 30 passes it only for draws without one).
        let count_draws = features.contains(F::MULTI_DRAW_INDIRECT_COUNT) && info.backend != wgpu::Backend::Dx12;
        // The immediates of every draw where the GPU has none of its own (see
        // `weft_render::set_software_immediates`): the compaction pass reads its from here too.
        let immediates = weft_render::software_immediates().then(|| Immediates {
            raw: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("immediates"),
                size: IMMEDIATE_REGION * FRAMES as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            pending: Vec::new(),
        });
        // wgpu exposes 0..1 depth on every backend. Keep reversed Z intact for
        // shadow comparisons, atmosphere reconstruction and hierarchical culling.
        let internal = Internal {
            depth: internal_pipeline(&device, "depth copy", DEPTH_COPY)?,
            depth_msaa: None,
            compact: if count_draws {
                None
            } else {
                let pipe = internal_pipeline(&device, "draw compaction", DRAW_COMPACTION)?;
                // The pipeline's group 0 is only the immediates where they are a buffer.
                let immediates = immediates
                    .iter()
                    .map(|i| wgpu::BindGroupEntry { binding: weft_render::IMMEDIATE_BINDING, resource: i.raw.as_entire_binding() });
                let empty = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &pipe.get_bind_group_layout(0),
                    entries: &immediates.collect::<Vec<_>>(),
                });
                Some((pipe, empty))
            },
            scratch: None,
        };
        let timer = features.contains(timing).then(|| {
            let read = |_| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("timestamps"),
                    size: MAX_MARKS as u64 * 8,
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            };
            Timer {
                queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                    label: Some("timestamps"),
                    ty: wgpu::QueryType::Timestamp,
                    count: MAX_MARKS * FRAMES as u32,
                }),
                resolve: device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("timestamps"),
                    size: FRAMES as u64 * wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT,
                    usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                }),
                read: std::array::from_fn(read),
                period: queue.get_timestamp_period(),
            }
        });
        let views = if table < MAX_TEXTURES { vec![Some(blank.clone())] } else { Vec::new() };
        let layers = weft_render::texture_layers().then(|| Layers::new(&device, &queue));
        let mut backend = WgpuBackend {
            device,
            queue,
            surface,
            config,
            view_format,
            want_size: (desc.width, desc.height),
            dirty_surface: true,
            current: None,
            frames: (0..FRAMES).map(|_| Frame::default()).collect(),
            slot: 0,
            buffers: Slab::default(),
            textures: Slab::default(),
            pipelines: Slab::default(),
            #[cfg(target_arch = "wasm32")]
            shader_modules: HashMap::new(),
            variants: PipelineVariants::default(),
            msaa_mask,
            table: Table {
                layout,
                samplers,
                blank,
                free: Vec::new(),
                groups: HashMap::new(),
                partial: features.contains(F::PARTIALLY_BOUND_BINDING_ARRAY),
                size: table as usize,
                views,
                layers_version: 0,
            },
            layers,
            immediates,
            groups: HashMap::new(),
            frame_no: 0,
            internal,
            timer,
            gpu_times: Vec::new(),
            capture_requested: false,
            capture: None,
            device_name,
            name,
            present_modes: caps.present_modes.clone(),
        };
        backend.set_vsync(desc.vsync);
        backend.configure();
        Ok(backend)
    }

    fn configure(&mut self) {
        let (w, h) = self.want_size;
        if w == 0 || h == 0 {
            return;
        }
        self.current = None;
        self.config.width = w;
        self.config.height = h;
        self.surface.configure(&self.device, &self.config);
        self.dirty_surface = false;
    }

    /// What a pass drawing into texture `index` leaves out of the table: the texture or, where
    /// textures are layers, its class (a pass can't read the texture it draws into).
    fn without(&self, index: u32) -> u32 {
        match &self.layers {
            Some(layers) if index != u32::MAX => layers.class_of(index),
            _ => index,
        }
    }

    /// The table as a pass binds it, the one a pass draws into left out.
    fn texture_group(&mut self, without: u32) -> wgpu::BindGroup {
        let immediates = self.immediates.as_ref().map(|i| &i.raw);
        match &mut self.layers {
            Some(layers) => layers.group(&self.device, &mut self.table, without, immediates),
            None => self.table.group(&self.device, without, immediates),
        }
    }

    /// Writes a draw's immediates to this frame slot's region of the buffer, and says where the
    /// pass binds it (see `Immediates`). `None` where the GPU has immediates of its own.
    fn push_immediates(&mut self, bytes: &[u8]) -> Option<u32> {
        let slot = self.slot;
        let immediates = self.immediates.as_mut()?;
        let base = IMMEDIATE_REGION * slot as u64;
        let at = immediates.pending.len() as u64;
        // A binding's offset is 256 bytes aligned.
        let start = at.next_multiple_of(IMMEDIATE_SLOT);
        if start + bytes.len() as u64 > IMMEDIATE_REGION {
            log::warn!("a frame asked for more immediates than a frame slot holds");
            return None;
        }
        immediates.pending.resize(start as usize, 0);
        immediates.pending.extend_from_slice(bytes);
        Some((base + start) as u32)
    }

    fn format(&self, f: Format) -> wgpu::TextureFormat {
        match f {
            Format::Rgba8Srgb => wgpu::TextureFormat::Rgba8UnormSrgb,
            Format::Rgba8Unorm => wgpu::TextureFormat::Rgba8Unorm,
            Format::R8Unorm => wgpu::TextureFormat::R8Unorm,
            Format::Rgba16Float => wgpu::TextureFormat::Rgba16Float,
            Format::Depth32 => DEPTH,
            Format::Surface => self.view_format,
        }
    }

    /// Waits for this slot's last frame and takes what it read back. Called lazily, so a read
    /// before `begin_frame` gets the finished frame's too.
    fn ensure_slot_ready(&mut self) {
        let slot = self.slot;
        let frame = &mut self.frames[slot];
        if frame.waited {
            return;
        }
        // A WebGPU mapping only completes between callbacks. Keep the slot's
        // jobs paired with their output until all the copies are available.
        #[cfg(target_arch = "wasm32")]
        if frame
            .maps
            .iter()
            .any(|(_, done)| !done.load(Ordering::Acquire))
            || frame
                .times
                .as_ref()
                .is_some_and(|done| !done.load(Ordering::Acquire))
        {
            return;
        }
        frame.waited = true;
        if let Some(index) = frame.submission.take() {
            let _ = self
                .device
                .poll(wgpu::PollType::Wait { submission_index: Some(index), timeout: None });
        }
        let maps = std::mem::take(&mut frame.maps);
        let times = frame.times.take();
        let marks = frame.marks;
        if maps.iter().any(|m| !m.1.load(Ordering::Acquire)) || times.as_ref().is_some_and(|t| !t.load(Ordering::Acquire)) {
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        }
        // A copy still being read (a browser's mapping only finishes between frames) waits:
        // a mapped buffer can't go into this frame.
        let again: Vec<(u32, Arc<AtomicBool>)> = maps
            .into_iter()
            .filter_map(|(id, done)| {
                let Some(Some(Buffer { mirror: Some(m), .. })) = self.buffers.items.get_mut(id as usize) else { return None };
                let s = m.staging[slot].as_ref()?;
                if !done.load(Ordering::Acquire) {
                    m.pending[slot] = true;
                    return Some((id, done));
                }
                if let Ok(view) = s.slice(..).get_mapped_range() {
                    let n = m.bytes.len();
                    m.bytes.copy_from_slice(&view[..n]);
                }
                s.unmap();
                m.pending[slot] = false;
                None
            })
            .collect();
        frame.maps = again;
        if let (Some(t), Some(done)) = (&self.timer, times) {
            let read = &t.read[slot];
            if done.load(Ordering::Acquire)
                && let Ok(view) = read.slice(..).get_mapped_range()
            {
                let ts: Vec<u64> = view[..marks as usize * 8]
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|c| u64::from_le_bytes(*c))
                    .collect();
                drop(view);
                read.unmap();
                let period = t.period as f64 / 1e6;
                self.gpu_times = ts
                    .windows(2)
                    .map(|w| (w[1].saturating_sub(w[0]) as f64 * period) as f32)
                    .collect();
            }
        }
    }

    fn shader_module(&mut self, shader: &Shader) -> wgpu::ShaderModule {
        #[cfg(target_arch = "wasm32")]
        if let Some(module) = self.shader_modules.get(&shader.hash) {
            return module.clone();
        }
        let module = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: None,
                source: wgpu::ShaderSource::Naga(std::borrow::Cow::Owned(shader.module.clone())),
            });
        #[cfg(target_arch = "wasm32")]
        {
            // Bound retained modules when switching shader packs. Live
            // pipelines keep their own references after cache eviction.
            if self.shader_modules.len() >= 64 {
                self.shader_modules.clear();
            }
            self.shader_modules.insert(shader.hash, module.clone());
        }
        module
    }

    /// Layouts for `shader` run from `entries`: the texture table, then the buffers they use, if
    /// any. Only those: wgpu wants all of a layout bound, and one file may hold several programs.
    fn layout_for(
        &self,
        shader: &Shader,
        entries: &[&str],
        label: &str,
    ) -> (wgpu::PipelineLayout, Option<(wgpu::BindGroupLayout, Vec<u32>, Vec<u32>)>) {
        let m = &shader.module;
        // Each buffer seen only by the stages that use it: a vertex stage may not write one on
        // every device.
        let mut used: BTreeMap<u32, wgpu::ShaderStages> = BTreeMap::new();
        for (i, e) in m
            .entry_points
            .iter()
            .enumerate()
            .filter(|(_, e)| entries.contains(&e.name.as_str()))
        {
            let stage = match e.stage {
                naga::ShaderStage::Vertex => wgpu::ShaderStages::VERTEX,
                naga::ShaderStage::Fragment => wgpu::ShaderStages::FRAGMENT,
                _ => wgpu::ShaderStages::COMPUTE,
            };
            let info = shader.info.get_entry_point(i);
            for (h, v) in m.global_variables.iter() {
                if let Some(b) = v
                    .binding
                    .as_ref()
                    .filter(|b| b.group == 1 && !info[h].is_empty())
                {
                    *used.entry(b.binding).or_insert(wgpu::ShaderStages::NONE) |= stage;
                }
            }
        }
        // A browser's WebGPU writes a buffer through one binding of a pass at most, and takes a
        // buffer declared read-write as written, whatever the pipeline's entry point does: the
        // layout has to say writable then. What a pass writes through two bindings all the same
        // is the game's to give a buffer of its own (see `weft_render::writable_aliases`).
        let bound: Vec<_> = shader
            .buffers
            .iter()
            .filter_map(|&(binding, kind)| Some((binding, kind, *used.get(&binding)?)))
            .map(|(binding, kind, visibility)| wgpu::BindGroupLayoutEntry {
                binding,
                visibility,
                ty: wgpu::BindingType::Buffer {
                    ty: match kind {
                        BufferKind::Uniform => wgpu::BufferBindingType::Uniform,
                        BufferKind::StorageRead => wgpu::BufferBindingType::Storage { read_only: true },
                        BufferKind::StorageWrite => wgpu::BufferBindingType::Storage { read_only: false },
                    },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            })
            .collect();
        let group = (!bound.is_empty()).then(|| {
            let layout = self
                .device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some(label), entries: &bound });
            let buffers = bound.iter().map(|e| e.binding).collect::<Vec<_>>();
            let writes = shader
                .buffers
                .iter()
                .filter(|b| b.1 == BufferKind::StorageWrite && used.contains_key(&b.0))
                .map(|b| b.0)
                .collect();
            (layout, buffers, writes)
        });
        let layouts = [Some(&self.table.layout), group.as_ref().map(|g| &g.0)];
        let layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts: &layouts[..if group.is_some() { 2 } else { 1 }],
                immediate_size: if weft_render::software_immediates() { 0 } else { shader.push_constant_size },
            });
        (layout, group)
    }

    /// Makes something with errors caught instead of logged, and returns the first. A browser's
    /// scope comes back later than a frame can wait: there the errors are logged as they come.
    fn checked<T>(&self, label: &str, make: impl FnOnce() -> T) -> Result<T, Error> {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = label;
            return Ok(make());
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
            let made = make();
            match pollster::block_on(scope.pop()) {
                Some(wgpu::Error::Validation { description, .. }) => Err(Error(format!("{label}: {description}"))),
                Some(e) => Err(Error(format!("{label}: {e}"))),
                None => Ok(made),
            }
        }
    }

    fn add_pipeline(
        &mut self,
        kind: Kind,
        shader: &Shader,
        group: Option<(wgpu::BindGroupLayout, Vec<u32>, Vec<u32>)>,
        label: &str,
    ) -> PipelineId {
        let (group, buffers, writes) = match group {
            Some((layout, buffers, writes)) => (Some(layout), buffers, writes),
            None => (None, Vec::new(), Vec::new()),
        };
        if weft_render::software_immediates() {
            assert!(u64::from(shader.push_constant_size) <= IMMEDIATE_SLOT, "{label}: oversized shader arguments");
        }
        let label = label.to_string();
        PipelineId(
            self.pipelines
                .insert(Pipeline { kind, group, buffers, writes, immediates: shader.push_constant_size, label }),
        )
    }

    /// The bind group of `pipeline`'s buffers as bound now, `None` if one it needs isn't.
    fn buffer_group(&mut self, pipeline: u32, bound: &BTreeMap<u32, (u32, u64, u64)>) -> Option<wgpu::BindGroup> {
        let p = self.pipelines.get(pipeline);
        let layout = p.group.as_ref()?;
        let mut key = Vec::with_capacity(p.buffers.len());
        for b in &p.buffers {
            let Some(&(buffer, offset, size)) = bound.get(b) else {
                log::warn!(target: "wgpu", "{}: nothing bound at {b}, skipped", p.label);
                return None;
            };
            key.push((*b, buffer, offset, size));
        }
        let key = (pipeline, key);
        if let Some((g, used)) = self.groups.get_mut(&key) {
            *used = self.frame_no;
            return Some(g.clone());
        }
        // A browser's WebGPU writes a buffer through one binding of a pass at most: where a
        // pipeline still binds one as two writable ones, the draw can't go, but the rest of the
        // frame does.
        #[cfg(target_arch = "wasm32")]
        {
            // What the writable bindings cover so far: (buffer, offset, end).
            let mut written: Vec<(u32, u64, u64)> = Vec::new();
            for &(binding, buffer, offset, size) in &key.1 {
                if !p.writes.contains(&binding) {
                    continue;
                }
                let end = if size == u64::MAX { u64::MAX } else { offset.saturating_add(size) };
                if written
                    .iter()
                    .any(|&(b, o, e)| b == buffer && o < end && offset < e)
                {
                    log::warn!(target: "wgpu", "{}: a buffer is bound as two writable ones, which WebGPU can't draw: the draw is skipped", p.label);
                    return None;
                }
                written.push((buffer, offset, end));
            }
        }
        let entries: Vec<_> = key
            .1
            .iter()
            .map(|&(binding, buffer, offset, size)| wgpu::BindGroupEntry {
                binding,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &self.buffers.get(buffer).raw,
                    offset,
                    size: if size == u64::MAX { None } else { std::num::NonZeroU64::new(size) },
                }),
            })
            .collect();
        let g = self
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor { label: None, layout, entries: &entries });
        self.groups.insert(key, (g.clone(), self.frame_no));
        Some(g)
    }

    /// Zeroes, for `Cmd::Draw*IndirectCount` where draws with a count don't work, the records of the
    /// pass starting at `cmds[0]` past their count, into `scratch`: where each one's copy starts.
    fn compact_draws(&mut self, enc: &mut wgpu::CommandEncoder, cmds: &[Cmd]) -> Vec<u64> {
        let Some((compact, empty)) = self.internal.compact.clone() else { return Vec::new() };
        let (draws, total) = count_draws(cmds);
        if draws.is_empty() {
            return Vec::new();
        }
        let total = total.max(16);
        if self.internal.scratch.as_ref().is_none_or(|s| s.1 < total) {
            let size = total.next_power_of_two();
            let raw = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("compacted draws"),
                size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::INDIRECT,
                mapped_at_creation: false,
            });
            self.internal.scratch = Some((raw, size));
        }
        let scratch = self.internal.scratch.as_ref().unwrap().0.clone();
        let immediates = self.immediates.as_ref().map(|i| i.raw.clone());
        let own = compact.get_bind_group_layout(0);
        let layout = compact.get_bind_group_layout(1);
        let mut pass = enc.begin_compute_pass(&Default::default());
        pass.set_pipeline(&compact);
        pass.set_bind_group(0, &empty, &[]);
        for d in &draws {
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: self.buffers.get(d.buffer.0).raw.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 1, resource: self.buffers.get(d.count_buffer.0).raw.as_entire_binding() },
                    wgpu::BindGroupEntry { binding: 2, resource: scratch.as_entire_binding() },
                ],
            });
            pass.set_bind_group(1, &group, &[]);
            // A browser's compute passes can't be given immediates: the buffer then (see
            // `Immediates`).
            if let Some(at) = self.push_immediates(bytes(&d.args)) {
                // The pipeline's layout has no dynamic offset: a group per draw.
                let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: None,
                    layout: &own,
                    entries: &[wgpu::BindGroupEntry {
                        binding: weft_render::IMMEDIATE_BINDING,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: immediates
                                .as_ref()
                                .expect("the immediates buffer: values were pushed to it"),
                            offset: at as u64,
                            size: None,
                        }),
                    }],
                });
                pass.set_bind_group(0, &group, &[]);
            } else if immediates.is_none() {
                pass.set_immediates(0, bytes(&d.args));
            }
            pass.dispatch_workgroups(d.max.div_ceil(64), 1, 1);
        }
        draws.iter().map(|d| d.at).collect()
    }
}

fn bytes(words: &[u32]) -> &[u8] {
    // SAFETY: plain integers, read as their bytes.
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 4) }
}

fn internal_pipeline(device: &wgpu::Device, label: &str, source: &str) -> Result<wgpu::ComputePipeline, String> {
    // Where the GPU has no immediates, they are a buffer at the table's binding, as the game's
    // shaders have them (see `Shader::from_wgsl`).
    let owned;
    let source = if weft_render::software_immediates() {
        owned = source.replace("var<immediate>", &format!("@group(0) @binding({}) var<storage, read>", weft_render::IMMEDIATE_BINDING));
        owned.as_str()
    } else {
        source
    };
    let module = wgsl(label, source).map_err(|e| e.0)?;
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(label),
        source: wgpu::ShaderSource::Naga(std::borrow::Cow::Owned(module)),
    });
    Ok(device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some(label),
        layout: None,
        module: &module,
        entry_point: Some("main"),
        compilation_options: Default::default(),
        cache: None,
    }))
}

const DEPTH_COPY: &str = r#"
@group(0) @binding(0) var depth: texture_depth_2d;
@group(0) @binding(1) var<storage, read_write> out: array<f32>;

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(depth);
    if id.x < size.x && id.y < size.y {
        out[id.y * size.x + id.x] = textureLoad(depth, vec2<i32>(id.xy), 0);
    }
}
"#;

/// What the command list has bound, applied to a pass just before it draws or dispatches.
#[derive(Default)]
struct Bound {
    pipeline: Option<u32>,
    buffers: BTreeMap<u32, (u32, u64, u64)>,
    immediates: Option<(u32, u32)>,
    index: Option<u32>,
    /// What the current pass lacks: pipeline, buffers, immediates, index buffer.
    stale: [bool; 4],
}

#[allow(clippy::large_enum_variant)]
enum Pass {
    None,
    Render { pass: wgpu::RenderPass<'static>, without: u32, size: (u32, u32) },
    Compute(wgpu::ComputePass<'static>),
}

impl Backend for WgpuBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn device_name(&self) -> &str {
        &self.device_name
    }

    fn frames_in_flight(&self) -> usize {
        FRAMES
    }

    fn surface_size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    fn resize(&mut self, width: u32, height: u32) {
        if self.want_size != (width, height) {
            self.want_size = (width, height);
            self.dirty_surface = true;
        }
    }

    fn set_vsync(&mut self, vsync: bool) {
        // Off is as many frames as come: mailbox caps them at the refresh rate on some drivers.
        use wgpu::PresentMode as P;
        let want = if vsync { [P::Fifo; 2] } else { [P::Immediate, P::Mailbox] };
        let mode = want
            .into_iter()
            .find(|m| self.present_modes.contains(m))
            .unwrap_or(P::Fifo);
        if self.config.present_mode != mode {
            self.config.present_mode = mode;
            self.dirty_surface = true;
        }
    }

    fn create_buffer(&mut self, size: u64, usage: u32, label: &str) -> BufferId {
        use wgpu::BufferUsages as U;
        let mut flags = U::COPY_DST | U::COPY_SRC;
        for (ours, theirs) in
            [(usage::STORAGE, U::STORAGE), (usage::INDEX, U::INDEX), (usage::INDIRECT, U::INDIRECT), (usage::UNIFORM, U::UNIFORM)]
        {
            if usage & ours != 0 {
                flags |= theirs;
            }
        }
        let size = size.max(16).next_multiple_of(4);
        let raw = self
            .device
            .create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage: flags, mapped_at_creation: false });
        let mirror = (usage & (usage::HOST | usage::READBACK) != 0).then(|| Mirror {
            bytes: vec![0; size as usize],
            host: usage & usage::HOST != 0,
            dirty: false,
            staging: Default::default(),
            pending: [false; FRAMES],
        });
        BufferId(self.buffers.insert(Buffer { raw, mirror }))
    }

    fn mapped(&mut self, buffer: BufferId) -> &mut [u8] {
        self.ensure_slot_ready();
        let m = self
            .buffers
            .get_mut(buffer.0)
            .mirror
            .as_mut()
            .expect("buffer is not host visible");
        m.dirty |= m.host;
        &mut m.bytes
    }

    fn write_buffer(&mut self, buffer: BufferId, offset: u64, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let b = self.buffers.get_mut(buffer.0);
        match &mut b.mirror {
            // It goes up whole at the end of the frame, which would undo a write sent apart.
            Some(m) if m.host => {
                m.bytes[offset as usize..offset as usize + data.len()].copy_from_slice(data);
                m.dirty = true;
            }
            _ => {
                debug_assert!(offset.is_multiple_of(4) && data.len().is_multiple_of(4), "wgpu writes buffers by whole words");
                self.queue.write_buffer(&b.raw, offset, data);
            }
        }
    }

    fn destroy_buffer(&mut self, buffer: BufferId) {
        if self.buffers.remove(buffer.0).is_some() {
            // Its slot may be reused at once: nothing may still point at it.
            self.groups
                .retain(|k, _| !k.1.iter().any(|e| e.1 == buffer.0));
            for f in &mut self.frames {
                f.maps.retain(|m| m.0 != buffer.0);
            }
        }
    }

    fn create_texture(&mut self, desc: &TextureDesc, label: &str) -> TextureId {
        use wgpu::TextureUsages as U;
        let depth = desc.format == Format::Depth32;
        let usage = if desc.samples > 1 {
            U::RENDER_ATTACHMENT | if depth { U::TEXTURE_BINDING } else { U::empty() }
        } else if depth {
            U::RENDER_ATTACHMENT | U::TEXTURE_BINDING | U::COPY_SRC
        } else if desc.render_target {
            U::TEXTURE_BINDING | U::COPY_DST | U::RENDER_ATTACHMENT | U::COPY_SRC
        } else {
            U::TEXTURE_BINDING | U::COPY_DST
        };
        let layered = self.layers.is_some() && !depth && desc.samples == 1;
        let format = self.format(desc.format);
        let (raw, view, index, layer) = if layered {
            self.layers
                .as_mut()
                .unwrap()
                .place(&self.device, &self.queue, desc, format)
        } else {
            let raw = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d { width: desc.width, height: desc.height, depth_or_array_layers: 1 },
                mip_level_count: desc.mips,
                sample_count: desc.samples,
                dimension: wgpu::TextureDimension::D2,
                format: self.format(desc.format),
                usage,
                view_formats: &[],
            });
            let view = raw.create_view(&Default::default());
            let index = if depth || desc.samples > 1 {
                u32::MAX
            } else {
                let t = &mut self.table;
                let index = t.free.pop().unwrap_or(t.views.len() as u32);
                if index >= t.size as u32 {
                    // A small table: slot 0 is the blank one, which every texture beyond it is.
                    0
                } else {
                    assert!(index < MAX_TEXTURES, "more than {MAX_TEXTURES} textures");
                    if index as usize == t.views.len() {
                        t.views.push(None);
                    }
                    t.views[index as usize] = Some(view.clone());
                    t.groups.clear();
                    index
                }
            };
            (raw, view, index, 0)
        };
        TextureId(
            self.textures
                .insert(Texture { raw, view, desc: desc.clone(), index, layer, levels: desc.mips }),
        )
    }

    fn write_texture(&mut self, texture: TextureId, mip: u32, data: &[u8]) {
        let t = self.textures.get(texture.0);
        // A texture without a place among the layers is the blank: nothing to upload into.
        if self.layers.is_some() && t.index == 0 {
            return;
        }
        let (w, h) = ((t.desc.width >> mip).max(1), (t.desc.height >> mip).max(1));
        let tight = w * t.desc.format.bytes_per_pixel();
        // A browser copies more than one row of a texture by rows a multiple of 256 bytes wide,
        // and the data comes packed tight: a mip level or a texture under 64 pixels wide (R8:
        // 256) goes through a padded copy, or its copy would be refused and the level left blank.
        if mip >= t.levels {
            return;
        }
        let (data, row) = if self.layers.is_some() && h > 1 && !tight.is_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) {
            let row = tight.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let mut padded = vec![0u8; row as usize * h as usize];
            for (to, from) in padded
                .chunks_exact_mut(row as usize)
                .zip(data.chunks_exact(tight as usize))
            {
                to[..from.len()].copy_from_slice(from);
            }
            (std::borrow::Cow::Owned(padded), row)
        } else {
            (std::borrow::Cow::Borrowed(data), tight)
        };
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &t.raw,
                mip_level: mip,
                // Its layer, where textures are layers of array textures.
                origin: wgpu::Origin3d { x: 0, y: 0, z: t.layer },
                aspect: wgpu::TextureAspect::All,
            },
            &data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }

    fn texture_index(&self, texture: TextureId) -> u32 {
        self.textures.get(texture.0).index
    }

    fn destroy_texture(&mut self, texture: TextureId) {
        if let Some(t) = self.textures.remove(texture.0)
            && t.index != u32::MAX
        {
            if let Some(layers) = &mut self.layers {
                layers.release(&self.queue, t.index);
            } else {
                self.table.views[t.index as usize] = None;
                self.table.free.push(t.index);
                self.table.groups.clear();
            }
        }
    }

    fn msaa_samples(&self, requested: u32) -> u32 {
        [8, 4, 2]
            .into_iter()
            .find(|&n| n <= requested && self.msaa_mask & n != 0)
            .unwrap_or(1)
    }

    fn pipeline_variants(&mut self) -> &mut PipelineVariants {
        &mut self.variants
    }

    fn create_graphics_pipeline(&mut self, desc: &PipelineDesc, samples: u32) -> Result<PipelineId, Error> {
        let module = self.shader_module(desc.shader);
        let stages: Vec<&str> = std::iter::once(desc.vertex).chain(desc.fragment).collect();
        let (layout, group) = self.layout_for(desc.shader, &stages, desc.label);
        let blend = |c: (wgpu::BlendFactor, wgpu::BlendFactor), a: (wgpu::BlendFactor, wgpu::BlendFactor)| wgpu::BlendState {
            color: wgpu::BlendComponent { src_factor: c.0, dst_factor: c.1, operation: wgpu::BlendOperation::Add },
            alpha: wgpu::BlendComponent { src_factor: a.0, dst_factor: a.1, operation: wgpu::BlendOperation::Add },
        };
        use wgpu::BlendFactor as B;
        let blend = match desc.blend {
            Blend::None => None,
            Blend::Alpha => Some(blend((B::SrcAlpha, B::OneMinusSrcAlpha), (B::One, B::OneMinusSrcAlpha))),
            Blend::Premultiplied => Some(blend((B::One, B::OneMinusSrcAlpha), (B::One, B::OneMinusSrcAlpha))),
            Blend::Additive => Some(blend((B::SrcAlpha, B::One), (B::Zero, B::One))),
        };
        let targets = [desc
            .color
            .map(|f| wgpu::ColorTargetState { format: self.format(f), blend, write_mask: wgpu::ColorWrites::ALL })];
        let compare = |c: Compare| match c {
            Compare::Always => wgpu::CompareFunction::Always,
            Compare::Greater => wgpu::CompareFunction::Greater,
            Compare::GreaterEqual => wgpu::CompareFunction::GreaterEqual,
            Compare::Less => wgpu::CompareFunction::Less,
            Compare::LessEqual => wgpu::CompareFunction::LessEqual,
        };
        let raw = self.checked(desc.label, || {
            self.device
                .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some(desc.label),
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: &module,
                        entry_point: Some(desc.vertex),
                        compilation_options: Default::default(),
                        buffers: &[],
                    },
                    primitive: wgpu::PrimitiveState {
                        topology: match desc.topology {
                            Topology::Triangles => wgpu::PrimitiveTopology::TriangleList,
                            Topology::Lines => wgpu::PrimitiveTopology::LineList,
                        },
                        front_face: wgpu::FrontFace::Ccw,
                        cull_mode: desc.cull_back.then_some(wgpu::Face::Back),
                        ..Default::default()
                    },
                    depth_stencil: desc.depth.map(|d| wgpu::DepthStencilState {
                        format: DEPTH,
                        depth_write_enabled: Some(d.write),
                        depth_compare: Some(compare(d.compare)),
                        stencil: Default::default(),
                        bias: Default::default(),
                    }),
                    multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
                    fragment: desc.fragment.map(|f| wgpu::FragmentState {
                        module: &module,
                        entry_point: Some(f),
                        compilation_options: Default::default(),
                        targets: if desc.color.is_some() { &targets } else { &[] },
                    }),
                    multiview_mask: None,
                    cache: None,
                })
        })?;
        Ok(self.add_pipeline(Kind::Render(raw), desc.shader, group, desc.label))
    }

    fn create_compute(&mut self, desc: &ComputeDesc) -> Result<PipelineId, Error> {
        let module = self.shader_module(desc.shader);
        let (layout, group) = self.layout_for(desc.shader, &[desc.entry], desc.label);
        let raw = self.checked(desc.label, || {
            self.device
                .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some(desc.label),
                    layout: Some(&layout),
                    module: &module,
                    entry_point: Some(desc.entry),
                    compilation_options: Default::default(),
                    cache: None,
                })
        })?;
        Ok(self.add_pipeline(Kind::Compute(raw), desc.shader, group, desc.label))
    }

    fn destroy_pipeline_raw(&mut self, pipeline: PipelineId) {
        if self.pipelines.remove(pipeline.0).is_some() {
            self.groups.retain(|k, _| k.0 != pipeline.0);
        }
    }

    fn prepare_uploads(&mut self) {
        self.ensure_slot_ready();
    }

    fn begin_frame(&mut self) -> Option<FrameInfo> {
        self.ensure_slot_ready();
        if !self.frames[self.slot].waited {
            return None;
        }
        // The slot's last frame has read its immediates by now.
        if let Some(immediates) = &mut self.immediates {
            immediates.pending.clear();
        }
        if self.dirty_surface {
            self.configure();
        }
        if self.dirty_surface {
            return None;
        }
        let texture = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => t,
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => {
                self.dirty_surface = true;
                t
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.dirty_surface = true;
                return None;
            }
            _ => return None,
        };
        self.current = Some(texture);
        Some(FrameInfo { width: self.config.width, height: self.config.height, slot: self.slot })
    }

    fn end_frame(&mut self, list: &CommandList) -> bool {
        let Some(surface) = self.current.take() else { return false };
        self.frame_no += 1;
        let slot = self.slot;
        for b in self.buffers.items.iter_mut().flatten() {
            if let Some(m) = b.mirror.as_mut().filter(|m| m.dirty) {
                self.queue.write_buffer(&b.raw, 0, &m.bytes);
                m.dirty = false;
            }
        }
        let surface_view = surface
            .texture
            .create_view(&wgpu::TextureViewDescriptor { format: Some(self.view_format), ..Default::default() });
        let mut enc = self.device.create_command_encoder(&Default::default());
        let first_query = slot as u32 * MAX_MARKS;
        // Uploads went ahead of the encoder: they take no time here.
        let mut marks = 0;
        // Once, where the textures went: a browser's GPU binds few at once. And as more go
        // without a place later on, each kind with its count, now and then.
        if let Some(layers) = &mut self.layers {
            if self.frame_no == 3 {
                for (k, class) in layers
                    .classes
                    .iter()
                    .enumerate()
                    .filter_map(|(k, c)| c.as_ref().map(|c| (k, c)))
                {
                    log::info!(
                        "texture class {k}: {}x{} mips {} {:?} capacity {} taken {}{}",
                        class.width,
                        class.height,
                        class.mips,
                        class.format,
                        class.capacity,
                        class.next,
                        if class.target { " (drawn into)" } else { "" }
                    );
                }
            }
            if layers.misses != layers.reported && (self.frame_no == 3 || self.frame_no % 240 == 0) {
                layers.reported = layers.misses;
                let kinds: Vec<String> = layers
                    .missed
                    .iter()
                    .map(|(k, n)| format!("{n} of {k}"))
                    .collect();
                log::warn!("textures without a place: {}{}", layers.misses, kinds.join("; "));
            }
        }
        if let Some(t) = &self.timer {
            enc.write_timestamp(&t.queries, first_query);
            enc.write_timestamp(&t.queries, first_query + 1);
            marks = 2;
        }
        let mut bound = Bound::default();
        let mut pass = Pass::None;
        let mut samples = 1;
        let mut read_back: Vec<u32> = Vec::new();
        let mut compacted: Vec<u64> = Vec::new();
        for (i, cmd) in list.cmds.iter().enumerate() {
            match *cmd {
                Cmd::BeginPass { color, depth, resolve } => {
                    // The encoder is free again once the pass before is gone.
                    drop(std::mem::replace(&mut pass, Pass::None));
                    compacted = self.compact_draws(&mut enc, &list.cmds[i..]);
                    compacted.reverse();
                    let mut size = (self.config.width, self.config.height);
                    let mut without = u32::MAX;
                    samples = 1;
                    let color = color.map(|(target, clear)| {
                        let view = match target {
                            Target::Surface => surface_view.clone(),
                            Target::Texture(t) => {
                                let t = self.textures.get(t.0);
                                size = (t.desc.width, t.desc.height);
                                samples = t.desc.samples;
                                without = self.without(t.index);
                                t.view.clone()
                            }
                        };
                        let load = match clear {
                            Some(c) => wgpu::LoadOp::Clear(wgpu::Color { r: c[0] as f64, g: c[1] as f64, b: c[2] as f64, a: c[3] as f64 }),
                            None => wgpu::LoadOp::Load,
                        };
                        (view, load)
                    });
                    let depth = depth.map(|(t, clear)| {
                        let t = self.textures.get(t.0);
                        size = (t.desc.width, t.desc.height);
                        samples = t.desc.samples;
                        (t.view.clone(), clear.map_or(wgpu::LoadOp::Load, wgpu::LoadOp::Clear))
                    });
                    let resolve_view = resolve.map(|target| match target {
                        Target::Surface => surface_view.clone(),
                        Target::Texture(id) => {
                            let tex = self.textures.get(id.0);
                            without = self.without(tex.index);
                            tex.view.clone()
                        }
                    });
                    let store = if resolve.is_some() { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store };
                    let colors = [color
                        .as_ref()
                        .map(|(view, load)| wgpu::RenderPassColorAttachment {
                            view,
                            depth_slice: None,
                            resolve_target: resolve_view.as_ref(),
                            ops: wgpu::Operations { load: *load, store },
                        })];
                    let p = enc
                        .begin_render_pass(&wgpu::RenderPassDescriptor {
                            label: None,
                            color_attachments: if color.is_some() { &colors } else { &[] },
                            depth_stencil_attachment: depth
                                .as_ref()
                                .map(|(view, load)| wgpu::RenderPassDepthStencilAttachment {
                                    view,
                                    depth_ops: Some(wgpu::Operations { load: *load, store: wgpu::StoreOp::Store }),
                                    stencil_ops: None,
                                }),
                            timestamp_writes: None,
                            occlusion_query_set: None,
                            multiview_mask: None,
                        })
                        .forget_lifetime();
                    pass = Pass::Render { pass: p, without, size };
                    bound.stale = [true; 4];
                }
                Cmd::EndPass => {
                    pass = Pass::None;
                    samples = 1;
                }
                Cmd::SetPipeline(p) => {
                    let pipeline = self
                        .pipeline_for_pass(p, samples)
                        .expect("create multisampled pipeline");
                    bound.pipeline = Some(pipeline.0);
                    bound.stale = [true, true, true, bound.stale[3]];
                }
                Cmd::BindBuffer { binding, buffer, offset, size } => {
                    // Kept by binding: each pipeline takes those it reads when it draws.
                    bound.buffers.insert(binding, (buffer.0, offset, size));
                    bound.stale[1] = true;
                }
                Cmd::PushConstants { start, len } => {
                    bound.immediates = Some((start, len));
                    bound.stale[2] = true;
                }
                Cmd::IndexBuffer(b) => {
                    bound.index = Some(b.0);
                    bound.stale[3] = true;
                }
                Cmd::Scissor { x, y, w, h } => {
                    if let Pass::Render { pass, size, .. } = &mut pass {
                        // wgpu refuses a scissor past the target, which Vulkan clips.
                        let (x, y) = ((x.max(0) as u32).min(size.0), (y.max(0) as u32).min(size.1));
                        pass.set_scissor_rect(x, y, w.min(size.0 - x), h.min(size.1 - y));
                    }
                }
                Cmd::Draw { .. }
                | Cmd::DrawIndirect { .. }
                | Cmd::DrawIndexedIndirect { .. }
                | Cmd::DrawIndexedIndirectCount { .. }
                | Cmd::DrawIndirectCount { .. } => {
                    let Pass::Render { pass, without, .. } = &mut pass else { continue };
                    let Some(p) = bound.pipeline else { continue };
                    let Kind::Render(raw) = &self.pipelines.get(p).kind else { continue };
                    let (raw, fresh) = (raw.clone(), bound.stale[0]);
                    let Some((group, immediates)) = self.prepare(&mut bound, list, &mut read_back) else { continue };
                    if fresh {
                        pass.set_pipeline(&raw);
                        let table = self.texture_group(*without);
                        if self.immediates.is_some() {
                            // With software immediates the table's binding has one offset, of none yet.
                            pass.set_bind_group(0, &table, &[0]);
                        } else {
                            pass.set_bind_group(0, &table, &[]);
                        }
                    }
                    if let Some(g) = group {
                        pass.set_bind_group(1, &g, &[]);
                    }
                    if let Some(d) = immediates {
                        match self.push_immediates(d) {
                            Some(at) => pass.set_bind_group(0, &self.texture_group(*without), &[at]),
                            None => pass.set_immediates(0, d),
                        }
                    }
                    if bound.stale[3]
                        && let Some(b) = bound.index
                    {
                        pass.set_index_buffer(self.buffers.get(b).raw.slice(..), wgpu::IndexFormat::Uint32);
                        bound.stale[3] = false;
                    }
                    let raw = |b: BufferId| &self.buffers.get(b.0).raw;
                    match *cmd {
                        Cmd::Draw { vertices, instances, first_vertex, first_instance } => {
                            pass.draw(first_vertex..first_vertex + vertices, first_instance..first_instance + instances)
                        }
                        Cmd::DrawIndirect { buffer, offset, count } => pass.multi_draw_indirect(raw(buffer), offset, count),
                        Cmd::DrawIndexedIndirect { buffer, offset, count } => pass.multi_draw_indexed_indirect(raw(buffer), offset, count),
                        Cmd::DrawIndexedIndirectCount { buffer, offset, count_buffer, count_offset, max } => match compacted.pop() {
                            Some(at) => pass.multi_draw_indexed_indirect(&self.internal.scratch.as_ref().unwrap().0, at, max),
                            None => pass.multi_draw_indexed_indirect_count(raw(buffer), offset, raw(count_buffer), count_offset, max),
                        },
                        Cmd::DrawIndirectCount { buffer, offset, count_buffer, count_offset, max } => match compacted.pop() {
                            Some(at) => pass.multi_draw_indirect(&self.internal.scratch.as_ref().unwrap().0, at, max),
                            None => pass.multi_draw_indirect_count(raw(buffer), offset, raw(count_buffer), count_offset, max),
                        },
                        _ => unreachable!(),
                    }
                }
                Cmd::Dispatch { x, y, z } => {
                    if matches!(pass, Pass::None) {
                        pass = Pass::Compute(
                            enc.begin_compute_pass(&Default::default())
                                .forget_lifetime(),
                        );
                        bound.stale = [true, true, true, bound.stale[3]];
                    }
                    let Pass::Compute(cp) = &mut pass else { continue };
                    let Some(p) = bound.pipeline else { continue };
                    let Kind::Compute(raw) = &self.pipelines.get(p).kind else { continue };
                    let (raw, fresh) = (raw.clone(), bound.stale[0]);
                    let Some((group, immediates)) = self.prepare(&mut bound, list, &mut read_back) else { continue };
                    if fresh {
                        cp.set_pipeline(&raw);
                        let table = self.texture_group(u32::MAX);
                        if self.immediates.is_some() {
                            cp.set_bind_group(0, &table, &[0]);
                        } else {
                            cp.set_bind_group(0, &table, &[]);
                        }
                    }
                    if let Some(g) = group {
                        cp.set_bind_group(1, &g, &[]);
                    }
                    if let Some(d) = immediates {
                        match self.push_immediates(d) {
                            Some(at) => cp.set_bind_group(0, &self.texture_group(u32::MAX), &[at]),
                            None => cp.set_immediates(0, d),
                        }
                    }
                    cp.dispatch_workgroups(x, y, z);
                }
                // wgpu orders what reads after what writes by itself.
                Cmd::Barrier => {}
                Cmd::CopyDepthToBuffer { depth, buffer, offset } => {
                    pass = Pass::None;
                    self.written(buffer.0, &mut read_back);
                    let t = self.textures.get(depth.0);
                    let pipeline = if t.desc.samples > 1 {
                        self.internal.depth_msaa.get_or_insert_with(|| {
                            internal_pipeline(&self.device, "MSAA depth copy", &multisample_depth_source(0))
                                .expect("create MSAA depth copy")
                        })
                    } else {
                        &self.internal.depth
                    };
                    let layout = pipeline.get_bind_group_layout(0);
                    let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: None,
                        layout: &layout,
                        entries: &[
                            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&t.view) },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                                    buffer: &self.buffers.get(buffer.0).raw,
                                    offset,
                                    size: std::num::NonZeroU64::new(u64::from(t.desc.width) * u64::from(t.desc.height) * 4),
                                }),
                            },
                        ],
                    });
                    let mut cp = enc.begin_compute_pass(&Default::default());
                    cp.set_pipeline(pipeline);
                    cp.set_bind_group(0, &group, &[]);
                    cp.dispatch_workgroups(t.desc.width.div_ceil(8), t.desc.height.div_ceil(8), 1);
                }
                Cmd::Mark => {
                    if let Some(t) = &self.timer
                        && marks < MAX_MARKS - 1
                    {
                        match &mut pass {
                            Pass::None => enc.write_timestamp(&t.queries, first_query + marks),
                            Pass::Render { pass, .. } => pass.write_timestamp(&t.queries, first_query + marks),
                            Pass::Compute(cp) => cp.write_timestamp(&t.queries, first_query + marks),
                        }
                        marks += 1;
                    }
                }
            }
        }
        drop(pass);

        for &id in &read_back {
            let device = &self.device;
            let Buffer { raw, mirror: Some(m) } = self.buffers.get_mut(id) else { continue };
            // Still mapped from a copy not read yet.
            if m.pending[slot] {
                continue;
            }
            let s = m.staging[slot].get_or_insert_with(|| {
                device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("readback"),
                    size: raw.size(),
                    usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                })
            });
            enc.copy_buffer_to_buffer(raw, 0, s, 0, raw.size());
        }
        if std::mem::take(&mut self.capture_requested) && self.config.usage.contains(wgpu::TextureUsages::COPY_SRC) {
            let (w, h) = (self.config.width, self.config.height);
            let row = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
            let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("capture"),
                size: (row * h) as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            enc.copy_texture_to_buffer(
                surface.texture.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &buf,
                    layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None },
                },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            self.capture = Some((buf, w, h, row));
        }
        if let Some(t) = &self.timer {
            enc.write_timestamp(&t.queries, first_query + marks);
            marks += 1;
            let at = slot as u64 * wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT;
            enc.resolve_query_set(&t.queries, first_query..first_query + marks, &t.resolve, at);
            enc.copy_buffer_to_buffer(&t.resolve, at, &t.read[slot], 0, marks as u64 * 8);
        }
        // A single WebGPU upload for every draw and compute dispatch in this frame.
        if let Some(i) = &self.immediates
            && !i.pending.is_empty()
        {
            self.queue
                .write_buffer(&i.raw, IMMEDIATE_REGION * slot as u64, &i.pending);
        }
        let submission = self.queue.submit([enc.finish()]);
        let mapped = |b: &wgpu::Buffer| {
            let done = Arc::new(AtomicBool::new(false));
            let flag = done.clone();
            b.slice(..).map_async(wgpu::MapMode::Read, move |result| {
                if let Err(e) = result {
                    log::error!("GPU readback failed: {e}");
                }
                // A failed mapping also finished. Don't stall every subsequent frame.
                flag.store(true, Ordering::Release);
            });
            done
        };
        let mut maps = Vec::new();
        for id in read_back {
            if let Buffer { mirror: Some(m), .. } = self.buffers.get(id)
                && let Some(s) = &m.staging[slot]
                && !m.pending[slot]
            {
                maps.push((id, mapped(s)));
            }
        }
        let times = self.timer.as_ref().map(|t| mapped(&t.read[slot]));
        let frame = &mut self.frames[slot];
        frame.submission = Some(submission);
        frame.waited = false;
        // Copies still waiting from before stay on the list: they are read when they are done.
        frame.maps.extend(maps);
        frame.marks = marks;
        frame.times = times;
        self.queue.present(surface);
        if self.frame_no.is_multiple_of(KEEP_GROUPS) {
            let now = self.frame_no;
            self.groups.retain(|_, g| g.1 + KEEP_GROUPS > now);
        }
        self.slot = (slot + 1) % FRAMES;
        true
    }

    fn request_capture(&mut self) {
        self.capture_requested = true;
    }

    fn take_capture(&mut self) -> Option<Capture> {
        let (buf, width, height, row) = self.capture.take()?;
        buf.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        let data = buf.slice(..).get_mapped_range().ok()?;
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height as usize {
            rgba.extend_from_slice(&data[y * row as usize..][..width as usize * 4]);
        }
        if matches!(self.config.format, wgpu::TextureFormat::Bgra8UnormSrgb | wgpu::TextureFormat::Bgra8Unorm) {
            for px in rgba.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        Some(Capture { width, height, rgba })
    }

    fn gpu_times(&self) -> &[f32] {
        &self.gpu_times
    }

    fn wait_idle(&mut self) {
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
    }
}

impl WgpuBackend {
    /// What of the current pipeline's buffers and immediates the pass lacks: its group 1 and the
    /// bytes to set. `None` when a buffer it needs isn't bound, and the draw can't go.
    fn prepare<'l>(
        &mut self,
        bound: &mut Bound,
        list: &'l CommandList,
        read_back: &mut Vec<u32>,
    ) -> Option<(Option<wgpu::BindGroup>, Option<&'l [u8]>)> {
        let p = bound.pipeline?;
        if bound.stale[1] {
            for i in 0..self.pipelines.get(p).buffers.len() {
                let pl = self.pipelines.get(p);
                let (binding, writes) = (pl.buffers[i], pl.writes.contains(&pl.buffers[i]));
                if let Some(&(b, ..)) = bound.buffers.get(&binding)
                    && (writes || self.buffers.get(b).mirror.as_ref().is_some_and(|m| !m.host))
                {
                    self.written(b, read_back);
                }
            }
        }
        let group =
            if bound.stale[1] && self.pipelines.get(p).group.is_some() { Some(self.buffer_group(p, &bound.buffers)?) } else { None };
        let size = self.pipelines.get(p).immediates;
        let immediates = bound
            .immediates
            .filter(|_| bound.stale[2] && size > 0)
            .map(|(start, len)| &list.data[start as usize..(start + (len.min(size) & !3)) as usize]);
        bound.stale[..3].fill(false);
        Some((group, immediates))
    }

    /// Notes that this frame may write `buffer`: if the CPU sees it, it is copied back.
    fn written(&self, buffer: u32, read_back: &mut Vec<u32>) {
        if self.buffers.get(buffer).mirror.is_some() && !read_back.contains(&buffer) {
            read_back.push(buffer);
        }
    }
}
