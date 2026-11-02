//! What a `Shader` (code naga has checked) is checked against, which
//! `Spirv::new_unchecked` leaves to the caller: its module, its workgroup
//! size, its specialization constants, its resources and its interface.
//! Mistakes fail the same way on the simulation and on Vulkan, before
//! anything reaches the driver.
#![cfg(all(feature = "ash", feature = "naga"))]

use seam_ash::*;
use seam_core::prelude::*;

fn gpu() -> Option<Ash> {
    match Ash::with(&AshOptions {
        validation: true,
        ..AshOptions::default()
    }) {
        Ok(gpu) => Some(gpu),
        Err(e) => {
            eprintln!("skipping the Vulkan half: no device with validation ({e})");
            None
        }
    }
}

fn clean(gpu: &Ash) {
    let messages = gpu.validation_messages();
    assert!(
        messages.is_empty(),
        "validation reported:\n{}",
        messages.join("\n\n")
    );
}

fn wgsl(src: &str) -> Shader {
    Shader::from_wgsl(src).expect("the WGSL compiles and validates")
}

/// WGSL as naga's SPIR-V words, for the unchecked path.
fn raw(src: &str) -> Vec<u32> {
    let module = naga::front::wgsl::parse_str(src).expect("the WGSL parses");
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    )
    .validate(&module)
    .expect("the WGSL validates");
    naga::back::spv::write_vec(&module, &info, &naga::back::spv::Options::default(), None)
        .expect("SPIR-V")
}

/// Why making `op` fails, as [`GpuError::Invalid`].
fn refused<G>(gpu: &mut G, op: CreateProgram<'_>) -> String
where
    G: for<'a> Provide<CreateProgram<'a>>,
{
    match gpu.acquire(op, |_, _| Ok::<_, GpuError>(())) {
        Err(GpuError::Invalid(why)) => why,
        other => panic!("program `{}` not refused: {other:?}", op.label),
    }
}

#[test]
fn a_module_of_a_header_and_an_entry_point_is_refused() {
    // A header and an `OpEntryPoint GLCompute %1 "main"`, %1 defined
    // nowhere: seam's cheap checks pass it, a driver may do anything.
    let words = [
        0x0723_0203,
        0x0001_0000,
        0,
        10,
        0,
        (5 << 16) | 15,
        5,
        1,
        u32::from_le_bytes(*b"main"),
        0,
    ];
    let err = Shader::from_spirv(&words).unwrap_err();
    assert!(
        err.to_string().contains("naga reads no entry point"),
        "{err}"
    );
    // SAFETY: made on `SimGpu` alone, which runs no code: no driver sees it.
    #[allow(unsafe_code)]
    let unchecked = unsafe { Spirv::new_unchecked(&words) };
    let program = CreateProgram::compute("bare", unchecked, "main", &[]);
    SimGpu::new()
        .acquire(program, |_, _| Ok::<_, GpuError>(()))
        .expect("the cheap checks pass it: only naga refuses it");
    // naga's own output reads back, and is checked like WGSL.
    let shader = Shader::from_spirv(&raw("@compute @workgroup_size(8) fn main() {}")).unwrap();
    let program = CreateProgram::compute("back", shader.spirv(), "main", &[]);
    SimGpu::new()
        .acquire(program, |_, _| Ok::<_, GpuError>(()))
        .unwrap();
}

/// Why programs whose workgroups are too large for `gpu` are refused:
/// checked and unchecked, literal and set by a constant.
fn large_workgroups<G>(gpu: &mut G) -> Vec<String>
where
    G: for<'a> Provide<CreateProgram<'a>> + Inspect<DeviceInfo>,
{
    let l = gpu.inspect(DeviceInfo).limits;
    let [x, y, _] = l.workgroup_size;
    let wide = format!("@compute @workgroup_size({}) fn main() {{}}", x + 1);
    // Within each axis, past the invocations.
    let (sx, sy) = (x.min(l.workgroup_invocations), y);
    assert!(u64::from(sx) * u64::from(sy) > u64::from(l.workgroup_invocations));
    let many = format!("@compute @workgroup_size({sx}, {sy}) fn main() {{}}");
    let set = "@id(3) override n: u32 = 8u; @compute @workgroup_size(n) fn main() {}";
    let mut errors = Vec::new();
    for src in [&wide, &many] {
        let shader = wgsl(src);
        errors.push(refused(
            gpu,
            CreateProgram::compute("big", shader.spirv(), "main", &[]),
        ));
        let words = raw(src);
        // SAFETY: refused by seam's checks, which read the literal size:
        // no driver sees it.
        #[allow(unsafe_code)]
        let unchecked = unsafe { Spirv::new_unchecked(&words) };
        errors.push(refused(
            gpu,
            CreateProgram::compute("big", unchecked, "main", &[]),
        ));
    }
    let shader = wgsl(set);
    let too_many = [Constant::u32(3, x + 1)];
    let op = CreateProgram::compute("big", shader.spirv(), "main", &[]).constants(&too_many);
    errors.push(refused(gpu, op));
    // And within them, it is made.
    let fine = [Constant::u32(3, 4)];
    let op = CreateProgram::compute("fine", shader.spirv(), "main", &[]).constants(&fine);
    gpu.acquire(op, |_, _| Ok::<_, GpuError>(())).unwrap();
    errors
}

#[test]
fn workgroups_past_the_limits_are_refused() {
    let sim = large_workgroups(&mut SimGpu::new());
    assert_eq!(sim.len(), 5, "{sim:#?}");
    assert!(
        sim[0].contains("a workgroup of [129, 1, 1] is outside"),
        "{sim:#?}"
    );
    assert_eq!(sim[0], sim[1], "checked and unchecked alike");
    assert!(
        sim[2].contains("a workgroup of [128, 128, 1] is 16384 invocations"),
        "{sim:#?}"
    );
    assert_eq!(sim[2], sim[3]);
    assert!(sim[4].contains("[129, 1, 1]"), "{sim:#?}");
    let Some(mut gpu) = gpu() else { return };
    let real = large_workgroups(&mut gpu);
    assert_eq!(real.len(), 5, "{real:#?}");
    assert!(
        real.iter().all(|why| why.contains("a workgroup of")),
        "{real:#?}"
    );
    clean(&gpu);
}

/// `words` with a `width`-bit unsigned integer specialization constant of
/// ID 9 added, its type reused where the module has it.
fn with_spec_constant(mut words: Vec<u32>, width: u32) -> Vec<u32> {
    let insts = |words: &[u32]| {
        let mut at = 5;
        let mut out = Vec::new();
        while at < words.len() {
            out.push(at);
            at += (words[at] >> 16) as usize;
        }
        out
    };
    let op = |words: &[u32], at: usize| words[at] & 0xffff;
    let all = insts(&words);
    let types = *all
        .iter()
        .find(|&&at| (19..=39).contains(&op(&words, at)))
        .expect("a type");
    let decorations = all
        .iter()
        .copied()
        .find(|&at| op(&words, at) == 71)
        .unwrap_or(types);
    let existing = all
        .iter()
        .find(|&&at| op(&words, at) == 21 && words[at + 2..at + 4] == [width, 0])
        .map(|&at| words[at + 1]);
    let c = words[3];
    words[3] += 1;
    let mut added = Vec::new();
    let t = existing.unwrap_or_else(|| {
        let t = words[3];
        words[3] += 1;
        added.extend([(4 << 16) | 21, t, width, 0]);
        t
    });
    let literal: &[u32] = if width == 64 { &[5, 0] } else { &[5] };
    added.push(((3 + literal.len() as u32) << 16) | 50);
    added.extend([t, c]);
    added.extend(literal);
    // The constant (and its type) after the module's types, so that what
    // it names comes first; its decoration with the decorations.
    let end_of_types = all
        .iter()
        .copied()
        .find(|&at| at > types && op(&words, at) == 54)
        .expect("a function");
    words.splice(end_of_types..end_of_types, added);
    words.splice(decorations..decorations, [(4 << 16) | 71, c, 1, 9]);
    words
}

/// Why programs setting specialization constants of the wrong type are
/// refused.
fn bad_constants<G>(gpu: &mut G) -> Vec<String>
where
    G: for<'a> Provide<CreateProgram<'a>>,
{
    let nothing = raw("@compute @workgroup_size(1) fn main() {}");
    let (wide, narrow) = (
        with_spec_constant(nothing.clone(), 64),
        with_spec_constant(nothing, 32),
    );
    let nine = [Constant::u32(9, 2)];
    let mut errors = Vec::new();
    // SAFETY: refused by seam's checks (a 64-bit constant set with 32
    // bits): no driver sees it.
    #[allow(unsafe_code)]
    let unchecked = unsafe { Spirv::new_unchecked(&wide) };
    let op = CreateProgram::compute("wide", unchecked, "main", &[]).constants(&nine);
    errors.push(refused(gpu, op));
    // SAFETY: naga's SPIR-V, with a 32-bit integer specialization constant
    // declared and used nowhere: still valid, and specialized as it says.
    #[allow(unsafe_code)]
    let unchecked = unsafe { Spirv::new_unchecked(&narrow) };
    let op = CreateProgram::compute("narrow", unchecked, "main", &[]).constants(&nine);
    gpu.acquire(op, |_, _| Ok::<_, GpuError>(())).unwrap();

    let flag = wgsl(
        "@id(1) override flag: bool = false;
         @group(0) @binding(0) var<storage, read_write> out: array<u32>;
         @compute @workgroup_size(1) fn main() { if flag { out[0] = 1u; } }",
    );
    let storage = [BindingKind::StorageBuffer];
    for c in [Constant::u32(1, 2), Constant::f32(1, 1.5)] {
        let set = [c];
        let op = CreateProgram::compute("flag", flag.spirv(), "main", &storage).constants(&set);
        errors.push(refused(gpu, op));
    }
    let set = [Constant::bool(1, true)];
    let op = CreateProgram::compute("flag", flag.spirv(), "main", &storage).constants(&set);
    gpu.acquire(op, |_, _| Ok::<_, GpuError>(())).unwrap();
    errors
}

#[test]
fn specialization_constants_of_other_widths_are_refused() {
    let sim = bad_constants(&mut SimGpu::new());
    let want = [
        "specialization constant 9 is a 64-bit integer in the shader",
        "constant 1 is a bool, set to 2",
        "constant 1 is a bool, set to 1069547520",
    ];
    assert_eq!(sim.len(), want.len(), "{sim:#?}");
    for (got, want) in sim.iter().zip(want) {
        assert!(got.contains(want), "{got:?} does not say {want:?}");
    }
    let Some(mut gpu) = gpu() else { return };
    assert_eq!(bad_constants(&mut gpu), sim);
    clean(&gpu);
}

/// A compute shader reading a 32-byte storage block at binding 0.
const BLOCK: &str = "
@group(0) @binding(0) var<storage, read_write> data: array<u32, 8>;
@compute @workgroup_size(8)
fn main(@builtin(local_invocation_index) i: u32) { data[i] = data[i] * 2u; }";

const TEXTURE: &str = "
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> out: vec4<f32>;
@compute @workgroup_size(1)
fn main() { out = textureLoad(tex, vec2<i32>(0, 0), 0); }";

const UINT_TEXTURE: &str = "
@group(0) @binding(0) var tex: texture_2d<u32>;
@group(0) @binding(1) var<storage, read_write> out: vec4<u32>;
@compute @workgroup_size(1)
fn main() { out = textureLoad(tex, vec2<i32>(0, 0), 0); }";

/// Why programs whose resources do not match, or draws whose stages do
/// not, are refused; and dispatches binding what the shader does not
/// read. Returns those errors and the doubled block.
fn mismatches<G>(gpu: &mut G) -> (Vec<String>, Vec<u32>)
where
    G: Provide<CreateBuffer>
        + Provide<CreateImage>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<Upload<'a>>
        + for<'a> Perform<UploadImage<'a>>
        + for<'a> Perform<Dispatch<'a>>
        + for<'a> Perform<Download<'a>>,
{
    let mut errors = Vec::new();
    let block = wgsl(BLOCK);
    let uniform = [BindingKind::UniformBuffer];
    errors.push(refused(
        gpu,
        CreateProgram::compute("kind", block.spirv(), "main", &uniform),
    ));
    errors.push(refused(
        gpu,
        CreateProgram::compute("none", block.spirv(), "main", &[]),
    ));
    let push = wgsl(
        "struct P { a: vec4<u32> }
         var<immediate> p: P;
         @group(0) @binding(0) var<storage, read_write> out: vec4<u32>;
         @compute @workgroup_size(1) fn main() { out = p.a; }",
    );
    let storage = [BindingKind::StorageBuffer];
    let op = CreateProgram::compute("push", push.spirv(), "main", &storage).push_constants(8);
    errors.push(refused(gpu, op));

    // Draws: what the stages read and write, against the pipeline.
    let writes = wgsl(
        "@group(0) @binding(0) var<storage, read_write> out: array<u32>;
         @vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0, 0.0, 0.0, 1.0); }
         @fragment fn fs() -> @location(0) vec4<f32> { out[0] = 1u; return vec4<f32>(1.0); }",
    );
    let io = wgsl(
        "struct V { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> }
         @vertex fn vs(@location(0) at: vec2<f32>) -> V { return V(vec4<f32>(at, 0.0, 1.0), at); }
         @vertex fn bare() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0, 0.0, 0.0, 1.0); }
         @vertex fn ints(@location(0) at: vec2<u32>) -> V { return V(vec4<f32>(0.0, 0.0, 0.0, 1.0), vec2<f32>(at)); }
         @fragment fn fs(@location(0) uv: vec2<f32>) -> @location(0) vec4<f32> { return vec4<f32>(uv, 0.0, 1.0); }
         @fragment fn two() -> @location(1) vec4<f32> { return vec4<f32>(1.0); }",
    );
    let format = Format::Rgba8Unorm;
    let attrs = [VertexAttr::new(0, 0, AttrFormat::F32x2)];
    let draws = [
        (
            DrawPipeline::new(writes.spirv(), "vs", writes.spirv(), "fs", format),
            &storage[..],
        ),
        // No attribute for location 0.
        (
            DrawPipeline::new(io.spirv(), "vs", io.spirv(), "fs", format),
            &[],
        ),
        // An attribute of floats, read as integers.
        (
            DrawPipeline::new(io.spirv(), "ints", io.spirv(), "fs", format).vertices(8, &attrs),
            &[],
        ),
        // The fragment stage reads what the vertex stage does not write.
        (
            DrawPipeline::new(io.spirv(), "bare", io.spirv(), "fs", format),
            &[],
        ),
        // A target the program does not have.
        (
            DrawPipeline::new(io.spirv(), "bare", io.spirv(), "two", format),
            &[],
        ),
    ];
    for (pipeline, bindings) in draws {
        errors.push(refused(
            gpu,
            CreateProgram::draw("draw", ProgramKind::Draw(pipeline), bindings),
        ));
    }
    let fine = DrawPipeline::new(io.spirv(), "vs", io.spirv(), "fs", format).vertices(8, &attrs);
    gpu.acquire(
        CreateProgram::draw("fine", ProgramKind::Draw(fine), &[]),
        |_, _| Ok::<_, GpuError>(()),
    )
    .unwrap();

    // What is bound, each time it runs.
    let program = CreateProgram::compute("block", block.spirv(), "main", &storage);
    let doubled = gpu
        .acquire(program, |gpu, p| {
            gpu.acquire(CreateBuffer::new(16, BufferUsage::STORAGE), |gpu, small| {
                let err = gpu.perform(Dispatch::new(*p, &[Bind::Storage(*small)], [1, 1, 1]));
                errors.push(err.unwrap_err().to_string());
                Ok::<_, GpuError>(())
            })?;
            gpu.acquire(CreateBuffer::new(32, BufferUsage::STORAGE), |gpu, buf| {
                gpu.perform(Upload::new(*buf, &u32_bytes(&[1, 2, 3, 4, 5, 6, 7, 8])))?;
                gpu.perform(Dispatch::new(*p, &[Bind::Storage(*buf)], [1, 1, 1]))?;
                let mut out = vec![0; 32];
                gpu.perform(Download::new(*buf, &mut out))?;
                Ok::<_, GpuError>(bytes_u32(&out))
            })
        })
        .unwrap();
    let kinds = [BindingKind::Texture, BindingKind::StorageBuffer];
    let images = [
        (
            TEXTURE,
            CreateImage::cube(1, 1, format, ImageUsage::SAMPLED),
        ),
        (
            TEXTURE,
            CreateImage::new(1, 1, format, ImageUsage::SAMPLED).layers(2),
        ),
        (
            TEXTURE,
            CreateImage::volume(1, 1, 2, format, ImageUsage::SAMPLED),
        ),
        (
            UINT_TEXTURE,
            CreateImage::new(1, 1, format, ImageUsage::SAMPLED),
        ),
    ];
    for (src, image) in images {
        let shader = wgsl(src);
        let program = CreateProgram::compute("texture", shader.spirv(), "main", &kinds);
        let err = gpu
            .acquire(program, |gpu, p| {
                gpu.acquire(image, |gpu, img| {
                    gpu.acquire(CreateBuffer::new(16, BufferUsage::STORAGE), |gpu, out| {
                        let binds = [Bind::Texture(*img), Bind::Storage(*out)];
                        gpu.perform(Dispatch::new(*p, &binds, [1, 1, 1]))
                    })
                })
            })
            .unwrap_err();
        errors.push(err.to_string());
    }
    (errors, doubled)
}

#[test]
fn resources_and_stages_that_do_not_match_are_refused() {
    let mut sim = SimGpu::new();
    sim.emulate("block", |run| {
        let doubled: Vec<u32> = bytes_u32(run.buffer(0)).iter().map(|n| n * 2).collect();
        run.buffer(0).copy_from_slice(&u32_bytes(&doubled));
    });
    let (errors, doubled) = mismatches(&mut sim);
    let want = [
        "binding 0 is a UniformBuffer in the program, and the shader reads it (`data`) as a StorageBuffer",
        "the shader reads `data` at set 0, binding 0, which the program does not declare",
        "the shader's push constants are 16 bytes, the program takes 8",
        "the Fragment stage writes storage buffer `out`",
        "the vertex shader reads location 0, which no vertex attribute gives",
        "the vertex shader reads location 0 as Vector",
        "the fragment shader reads location 0, which the vertex shader does not write",
        "the fragment shader writes location 1, which is not one of the program's targets",
        "the shader reads 32 bytes of binding 0, a buffer of 16",
        "reads binding 0 as a D2 image of Float, and it is a Cube image",
        "reads binding 0 as a D2 image of Float, and it is a D2 image of 2 layers",
        "reads binding 0 as a D2 image of Float, and it is a D3 image",
        "reads binding 0 as a D2 image of Uint, and it is a D2 image of 1 layers, 1 samples, Rgba8Unorm",
    ];
    assert_eq!(errors.len(), want.len(), "{errors:#?}");
    for (got, want) in errors.iter().zip(want) {
        assert!(got.contains(want), "{got:?} does not say {want:?}");
    }
    assert_eq!(doubled, [2, 4, 6, 8, 10, 12, 14, 16]);
    let Some(mut gpu) = gpu() else { return };
    assert_eq!(mismatches(&mut gpu), (errors, doubled));
    clean(&gpu);
}
