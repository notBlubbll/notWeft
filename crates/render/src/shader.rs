use naga::valid::{Capabilities, ValidationFlags, Validator};

/// Parsed and validated WGSL. Backends translate it to their own format.
#[derive(Clone)]
pub struct Shader(std::sync::Arc<ShaderData>);

pub struct ShaderData {
    pub module: naga::Module,
    pub info: naga::valid::ModuleInfo,
    /// Content hash of the source (a key for caching compiled modules).
    pub hash: u64,
    pub push_constant_size: u32,
    /// Group 1 bindings: (binding, kind).
    pub buffers: Vec<(u32, BufferKind)>,
}

impl std::ops::Deref for Shader {
    type Target = ShaderData;

    fn deref(&self) -> &ShaderData {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BufferKind {
    Uniform,
    StorageRead,
    StorageWrite,
}

#[derive(Debug)]
pub struct ShaderError(pub String);

impl std::fmt::Display for ShaderError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Shader {
    /// `name` only shows up in error messages.
    pub fn from_wgsl(name: &str, source: &str) -> Result<Shader, ShaderError> {
        let (source, accessors) = if crate::texture_layers() {
            let (source, used) = layered(source, name)?;
            (source, accessors(used))
        } else {
            (source.to_string(), String::new())
        };
        // Where the GPU has no immediates of its own, they are a storage buffer (see
        // `set_software_immediates`): one per shader, at one binding.
        let source = if crate::software_immediates() {
            source.replace("var<immediate>", &format!("@group(0) @binding({}) var<storage, read>", crate::IMMEDIATE_BINDING))
        } else {
            source
        };
        let prelude = crate::prelude();
        let full = format!("{prelude}\n{source}\n{accessors}");
        let prelude_lines = prelude.lines().count() + 1;
        let module = naga::front::wgsl::parse_str(&full).map_err(|e| {
            let msg = e.emit_to_string(&full);
            ShaderError(format!("{name}: {} (line numbers include {prelude_lines} prelude lines)", msg))
        })?;
        let info = Validator::new(ValidationFlags::all(), Capabilities::all())
            .validate(&module)
            .map_err(|e| ShaderError(format!("{name}: {}", e.emit_to_string(&full))))?;

        let mut push_constant_size = 0;
        let mut buffers = Vec::new();
        for (h, var) in module.global_variables.iter() {
            match var.space {
                naga::AddressSpace::Immediate => {
                    push_constant_size = module.types[var.ty].inner.size(module.to_ctx());
                }
                naga::AddressSpace::Uniform | naga::AddressSpace::Storage { .. } => {
                    let Some(b) = &var.binding else { continue };
                    if b.group != 1 {
                        continue;
                    }
                    let written = written_by_shader(&module, &info, h);
                    let kind = match var.space {
                        naga::AddressSpace::Uniform => BufferKind::Uniform,
                        // Declared read-write, and written: a binding a shader only reads is
                        // read-only, which lets another of the same buffer be written (WebGPU
                        // writes a buffer through one binding of a pass at most).
                        naga::AddressSpace::Storage { access } if access.contains(naga::StorageAccess::STORE) && written => {
                            BufferKind::StorageWrite
                        }
                        _ => BufferKind::StorageRead,
                    };
                    buffers.push((b.binding, kind));
                }
                _ => {}
            }
        }
        buffers.sort_by_key(|b| b.0);

        Ok(Shader(std::sync::Arc::new(ShaderData { module, info, hash: weft_noise::fnv(full.as_bytes()), push_constant_size, buffers })))
    }
}

/// Whether an entry point of `module` writes the storage buffer `h` (naga's analysis of the
/// shader). Every storage buffer counts as written off wasm: the desktop backends were tried
/// with that, and a buffer two of a pipeline's writable bindings share is only a browser's
/// WebGPU's problem.
fn written_by_shader(module: &naga::Module, info: &naga::valid::ModuleInfo, h: naga::Handle<naga::GlobalVariable>) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (module, info, h);
        true
    }
    #[cfg(target_arch = "wasm32")]
    {
        (0..module.entry_points.len()).any(|i| info.get_entry_point(i).global_uses[h.index()].contains(naga::valid::GlobalUse::WRITE))
    }
}

/// The ways a shader samples a texture of the table. With layers, `textureSample` takes the
/// finest level: its own would come from derivatives, which a shader may ask for inside a branch.
const SAMPLING: [&str; 3] = ["textureSampleLevel", "textureSampleGrad", "textureSample"];

/// With textures as layers of array textures ([`crate::texture_layers`]), a shader's sampling of
/// them goes through functions of its own: `textureSampleLevel(textures[i], s, uv, l)` becomes
/// `wtbl_textureSampleLevel(i, s, uv, l)`. The source rewritten, and which of the forms it uses.
fn layered(source: &str, name: &str) -> Result<(String, [bool; 3]), ShaderError> {
    const TABLE: &[u8] = b"textures[";
    let text = source.as_bytes();
    let ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let space = |c: u8| matches!(c, b' ' | b'\t' | b'\n' | b'\r');
    let mut out = Vec::with_capacity(text.len() + 4096);
    let mut used = [false; 3];
    let mut i = 0;
    while i < text.len() {
        if text[i..].starts_with(TABLE) && (i == 0 || !ident(text[i - 1])) {
            // The index, to the bracket that closes it (the one opened is counted).
            let mut depth = 1usize;
            let mut end = i + TABLE.len();
            while end < text.len() {
                match text[end] {
                    b'[' => depth += 1,
                    b']' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                end += 1;
            }
            if end == text.len() {
                return Err(ShaderError(format!("{name}: textures[ is not closed")));
            }
            let index = &source[i + TABLE.len()..end];
            // The function it is handed to, through the call's opening bracket.
            let mut call = i;
            while call > 0 && space(text[call - 1]) {
                call -= 1;
            }
            if call == 0 || text[call - 1] != b'(' {
                return Err(ShaderError(format!("{name}: textures[{index}] is not given to a function, which layered textures need")));
            }
            let mut tail = call - 1;
            while tail > 0 && space(text[tail - 1]) {
                tail -= 1;
            }
            let mut head = tail;
            while head > 0 && ident(text[head - 1]) {
                head -= 1;
            }
            let builtin = &source[head..tail];
            let Some(form) = SAMPLING.iter().position(|&b| b == builtin) else {
                return Err(ShaderError(format!("{name}: textures[{index}] is given to {builtin}, which layered textures don't know")));
            };
            used[form] = true;
            // Out goes the function it was written as, from its name to the index's bracket.
            let builtin_len = i - head;
            out.truncate(out.len() - builtin_len);
            out.extend_from_slice(format!("wtbl_{builtin}({index}").as_bytes());
            i = end + 1;
            continue;
        }
        out.push(text[i]);
        i += 1;
    }
    // Cuts fall between ASCII characters only, so the bytes are still text.
    let source = String::from_utf8(out).map_err(|e| ShaderError(format!("{name}: {e}")))?;
    Ok((source, used))
}

/// The functions that find a texture's layer and sample it, for the forms a shader uses. Class
/// 0 is the blank, which every texture without a place is: nothing else samples it. An entry
/// says where a texture is (`x`: class and layer) and how big it is (`y`: width and height): a
/// layer may be larger, as textures of near one size share a class, so coordinates, and their
/// derivatives, are scaled to the texture's own size.
fn accessors(used: [bool; 3]) -> String {
    let mut s = String::new();
    for (form, args, extra) in [(0, "level: f32", ", level"), (1, "ddx: vec2<f32>, ddy: vec2<f32>", ", ddx * own, ddy * own")] {
        if !used[form] {
            continue;
        }
        let builtin = SAMPLING[form];
        s.push_str(&format!(
            "fn wtbl_{builtin}(i: u32, s: sampler, coords: vec2<f32>, {args}) -> vec4<f32> {{\n\
             \x20   let at = vec2<i32>(i32(i & 255u), i32(i >> 8u));\n\
             \x20   let e = textureLoad(wtbl_entry, at, 0).r;\n\
             \x20   let size = textureLoad(wtbl_extent, at, 0).r;\n\
             \x20   switch (e >> 16) {{\n"
        ));
        for k in 1..crate::LAYER_CLASSES {
            s.push_str(&format!(
                "        case {k}u: {{\n\
                 \x20           let own = vec2<f32>(f32(size & 0xffffu), f32(size >> 16u)) / vec2<f32>(textureDimensions(wtbl_{k}));\n\
                 \x20           return {builtin}(wtbl_{k}, s, coords * own, e & 0xffffu{extra});\n\
                 \x20       }}\n"
            ));
        }
        s.push_str("        default: { return vec4<f32>(0.0); }\n    }\n}\n");
    }
    if used[2] {
        // No derivatives: the shader may sample inside a branch on what it draws, and a
        // browser's WebGPU rejects derivatives there (a desktop GPU takes them).
        s.push_str(
            "fn wtbl_textureSample(i: u32, s: sampler, coords: vec2<f32>) -> vec4<f32> {\n\
             \x20   return wtbl_textureSampleLevel(i, s, coords, 0.0);\n\
             }\n",
        );
    }
    s
}

#[cfg(test)]
mod tests {
    /// The layers flag is global: one test at a time.
    static FLAG: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// With textures as layers of array textures, a shader's sampling of them goes through the
    /// accessors, validates, and needs no binding array.
    #[test]
    fn layered_sampling_validates() {
        let _lock = FLAG.lock().unwrap();
        crate::set_texture_layers(true);
        let src = r#"
@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0, 0.0, 0.0, 1.0); }
@fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let a = textureSampleLevel(textures[3u], linear_clamp, p.xy, 0.0);
    let b = textureSampleGrad(textures[select(7u, 2u, p.x == p.y)], nearest_clamp, p.xy, vec2<f32>(0.0), vec2<f32>(0.0));
    let c = textureSample(textures[1u], linear_mipped, p.xy);
    return vec4<f32>(a.xy + b.xy + c.xy, 0.0, 1.0);
}
"#;
        let shader = super::Shader::from_wgsl("layered", src);
        crate::set_texture_layers(false);
        let shader = shader.expect("a shader sampling textures validates with layers");
        let module = &shader.module;
        let names: Vec<String> = module
            .functions
            .iter()
            .map(|(_, f)| f.name.clone().unwrap_or_default())
            .collect();
        assert!(names.iter().any(|n| n == "wtbl_textureSampleLevel"), "the accessors are there: {names:?}");
        assert!(names.iter().any(|n| n == "wtbl_textureSample"), "textureSample is there too: {names:?}");
        assert!(
            !module
                .types
                .iter()
                .any(|(_, t)| matches!(t.inner, naga::TypeInner::BindingArray { .. })),
            "no binding array with layers"
        );
    }

    /// A texture handed to a function the layers don't know is an error naming the shader.
    #[test]
    fn layered_unknown_function() {
        let _lock = FLAG.lock().unwrap();
        crate::set_texture_layers(true);
        let shader = super::Shader::from_wgsl(
            "odd",
            "@compute @workgroup_size(1) fn main() { let d = textureLoad(textures[0u], vec2<i32>(0), 0); }",
        );
        crate::set_texture_layers(false);
        let err = shader
            .err()
            .expect("textureLoad isn't one of the layered forms");
        assert!(err.0.contains("given to textureLoad"), "{}", err.0);
    }

    /// With software immediates, a shader's immediates are a storage buffer at the one binding,
    /// and nothing is asked of the GPU.
    #[test]
    fn software_immediates_bind() {
        let _lock = FLAG.lock().unwrap();
        crate::set_software_immediates(true);
        let shader = super::Shader::from_wgsl(
            "immediates",
            "struct Args { x: u32, @align(8) y: f32 }\nvar<immediate> a: Args;\n@compute @workgroup_size(1) fn main() { let v = a.y; }",
        );
        crate::set_software_immediates(false);
        let shader = shader.expect("a shader with immediates validates");
        assert_eq!(shader.push_constant_size, 0, "the GPU's immediates aren't used");
        let bound = shader.module.global_variables.iter().any(|(_, v)| {
            matches!(v.space, naga::AddressSpace::Storage { .. })
                && v.binding
                    .as_ref()
                    .is_some_and(|b| b.group == 0 && b.binding == crate::IMMEDIATE_BINDING)
        });
        assert!(bound, "the immediates are bound in group 0");
    }
}
