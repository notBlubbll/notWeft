pub mod app;
pub mod assets;
pub mod audio;
pub mod gpu_layout;
pub mod kv;

pub mod bench;
pub mod block_model;
pub mod blocks;
pub mod client;
pub mod clipboard;
pub mod commands;
pub mod components;
pub mod conditions;
pub mod config;
pub mod content;
mod controller;
mod controller_screen;
pub mod dedicated;
pub mod diag;
pub mod editor;
pub mod entries;
pub mod features;
pub mod files;
pub mod game_screens;
mod generation;
pub mod hitbox;
pub mod host;
pub mod hud;
pub mod hud_editor;
pub mod input;
pub mod log;
pub mod loot;
pub mod mod_index;
pub mod model;
pub mod modloader;
pub mod mods_screen;
pub mod net;
pub mod packs;
pub mod paths;
pub mod physics;
pub mod post;
pub mod refs;
pub mod registry;
pub mod saves;
pub mod screens;
pub mod server;
pub mod settings;
pub mod shaders;
pub mod shape;
mod sign_text;
pub mod stack;
pub mod steps;
pub mod tag_bits;
pub mod template;
pub mod touch;
pub mod ui;
mod weather;
pub mod wire;
pub mod world;

pub use app::api::{exit_code, set_launch_options};
#[cfg(target_os = "android")]
pub use app::run_android;
pub use app::{BackendFactory, Options, Renderers, run};
#[cfg(target_os = "android")]
pub use winit::platform::android::activity::AndroidApp;

/// Background workers (generation, meshing, region ticks) leave two cores to the render and
/// server threads: a full pool starved the render thread during loading and frames missed vsync.
/// `weft export-models <dir>`: every entity kind whose model is made in code, any mod's, as a
/// `.geo.json` in `<dir>/<mod>/<name>.geo.json`, to go on with in Blockbench. How many.
pub fn export_models(opts: &Options, out: &std::path::Path) -> Result<usize, String> {
    let off = modloader::off_file(&opts.run_dir, false);
    let _mods = modloader::load(&opts.mod_dirs, &opts.cache_dir, &off, &opts.mods_off, &app::engine_assets(opts.dev), false)?;
    let mut n = 0;
    for k in content::content()
        .game
        .entities
        .iter()
        .filter(|k| !k.parts.is_empty())
    {
        let (ns, path) = k.name.split_once(':').unwrap_or(("core", &k.name));
        let file = out.join(ns).join(format!("{path}.geo.json"));
        std::fs::create_dir_all(file.parent().unwrap_or(out)).map_err(|e| e.to_string())?;
        std::fs::write(&file, model::save_geo(&k.name, &k.parts, k.texture_size)).map_err(|e| format!("{}: {e}", file.display()))?;
        n += 1;
    }
    Ok(n)
}

/// Sleeps for `duration`: `std::thread::sleep` panics on wasm32-unknown-unknown, so a browser
/// waits on `web_time::Instant` instead.
pub(crate) fn sleep(duration: std::time::Duration) {
    #[cfg(not(target_arch = "wasm32"))]
    std::thread::sleep(duration);
    #[cfg(target_arch = "wasm32")]
    {
        let start = web_time::Instant::now();
        while start.elapsed() < duration {
            std::hint::spin_loop();
        }
    }
}

/// This process's id, for names that must not clash between runs. A plain wasm build has none.
pub(crate) fn pid() -> u32 {
    #[cfg(not(target_arch = "wasm32"))]
    return std::process::id();
    #[cfg(target_arch = "wasm32")]
    0
}

/// Waits up to `timeout` for a message from `receiver`: crossbeam's own `recv_timeout` reads the
/// standard library's clock, which a plain wasm build doesn't have.
pub(crate) fn recv_timeout<T>(
    receiver: &crossbeam_channel::Receiver<T>,
    timeout: std::time::Duration,
) -> Result<T, crossbeam_channel::RecvTimeoutError> {
    #[cfg(not(target_arch = "wasm32"))]
    return receiver.recv_timeout(timeout);
    #[cfg(target_arch = "wasm32")]
    {
        let _ = timeout;
        // Nothing else runs while this waits, so no message can arrive in the meantime: one is
        // there, or it never comes.
        match receiver.try_recv() {
            Ok(msg) => Ok(msg),
            Err(crossbeam_channel::TryRecvError::Disconnected) => Err(crossbeam_channel::RecvTimeoutError::Disconnected),
            Err(crossbeam_channel::TryRecvError::Empty) => Err(crossbeam_channel::RecvTimeoutError::Timeout),
        }
    }
}

pub fn init_workers() {
    // The frame's own parallel work (culling, taking terrain) runs here and the main thread
    // waits for it: above the bulk pools, which keep every core busy while loading.
    #[cfg(not(target_arch = "wasm32"))]
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(workers())
        .start_handler(|_| set_priority(PRIORITY_ABOVE_NORMAL))
        .build_global();
    // A plain wasm build can't start threads, so this one is the pool's worker (see `Workers`).
    #[cfg(target_arch = "wasm32")]
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(1)
        .use_current_thread()
        .build_global();
    set_priority(PRIORITY_ABOVE_NORMAL);
}

/// A pool of work.
#[cfg(not(target_arch = "wasm32"))]
pub type Workers = rayon::ThreadPool;

/// A pool of work on a plain wasm build, which can't start threads: rayon's global pool, whose
/// one worker `init_workers` made this thread, seen through what the engine's pools need.
#[cfg(target_arch = "wasm32")]
pub struct Workers;

#[cfg(target_arch = "wasm32")]
impl Workers {
    /// Runs `op` here: this thread is the pool's one worker, so the work `op` starts is done as
    /// `op` goes.
    pub fn install<OP, R>(&self, op: OP) -> R
    where
        OP: FnOnce() -> R + Send,
        R: Send,
    {
        op()
    }

    /// Runs `op` here, now: put off until the pool was next used, a job could wait for good
    /// (a world to open waited for its files to be read).
    pub fn spawn<OP>(&self, op: OP)
    where
        OP: FnOnce() + Send + 'static,
    {
        op()
    }

    /// This thread.
    pub fn current_num_threads(&self) -> usize {
        1
    }
}

/// Cached worker count, since asking the system may take too much time on a hot path
fn workers() -> usize {
    static WORKERS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *WORKERS.get_or_init(|| {
        std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .saturating_sub(2)
            .max(1)
    })
}

/// The pool for bulk work queued by the thousand (generating and saving cubes). Work that
/// something waits for (region ticks, path searches, meshing) runs on the global pool: queued
/// behind a full generation backlog there, a tick or a frame waited for all of it.
pub fn background() -> &'static Workers {
    static POOL: Pool = Pool::new();
    pool(&POOL, "background", workers(), true)
}

/// Meshing: queued by the thousand while loading, so apart from the global pool, where the
/// frame's culling waited behind it.
pub fn meshing() -> &'static Workers {
    static POOL: Pool = Pool::new();
    pool(&POOL, "mesh", workers(), true)
}

/// Meshing of what the player is looking at changing (around them, edits): a few threads of
/// normal priority, not behind the loading queue.
pub fn meshing_urgent() -> &'static Workers {
    static POOL: Pool = Pool::new();
    pool(&POOL, "mesh urgent", 4, false)
}

pub type Pool = std::sync::OnceLock<Workers>;

/// A pool of its own, made on first use; `low` puts it below normal priority with the bulk work.
/// On a plain wasm build there is the one pool (see `Workers`).
pub fn pool(cell: &'static Pool, name: &'static str, threads: usize, low: bool) -> &'static Workers {
    cell.get_or_init(|| {
        #[cfg(not(target_arch = "wasm32"))]
        {
            let b = rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .thread_name(move |i| format!("{name} {i}"));
            if low { b.start_handler(|_| lower_priority()) } else { b }
                .build()
                .expect(name)
        }
        #[cfg(target_arch = "wasm32")]
        {
            let _ = (name, threads, low);
            Workers
        }
    })
}

/// Bulk work runs below normal priority: with every core busy loading, the frame and the
/// server still get theirs when they need them.
pub fn lower_priority() {
    set_priority(PRIORITY_BELOW_NORMAL);
}

const PRIORITY_BELOW_NORMAL: i32 = -1;
const PRIORITY_ABOVE_NORMAL: i32 = 1;

/// The calling thread's scheduling priority (Windows values; Linux maps them onto nice;
/// elsewhere nothing).
fn set_priority(_priority: i32) {
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn GetCurrentThread() -> isize;
            fn SetThreadPriority(thread: isize, priority: i32) -> i32;
        }
        unsafe {
            SetThreadPriority(GetCurrentThread(), _priority);
        }
    }
    // Windows: +1 above normal, -1 below. Linux nice: lower is higher, so they flip. Raising
    // the priority needs a privilege and quietly does nothing without it.
    #[cfg(target_os = "linux")]
    {
        let nice = -_priority.clamp(-1, 1);
        let tid = unsafe { libc::syscall(libc::SYS_gettid) } as libc::id_t;
        unsafe {
            libc::setpriority(libc::PRIO_PROCESS, tid, nice);
        }
    }
}
