//! Specialization constants, arrays of bindings, indirect dispatches and
//! draws, and what a device reports of itself: on Vulkan under the
//! validation layer and in the simulation, with mistakes failing the same
//! way on both.
#![cfg(feature = "ash")]

use seam_ash::*;
use seam_core::prelude::*;

fn gpu() -> Option<Ash> {
    match Ash::with(&AshOptions {
        validation: true,
        ..AshOptions::default()
    }) {
        Ok(gpu) => Some(gpu),
        Err(e) => {
            eprintln!("skipping: no Vulkan device with validation here ({e})");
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

/// WGSL, compiled and checked by naga: the safe way.
fn wgsl(src: &str) -> Shader {
    Shader::from_wgsl(src).expect("the WGSL compiles and validates")
}

/// WGSL as naga's SPIR-V words, for `Spirv::new_unchecked`: for what the
/// checked path refuses (binding arrays), and to edit (`specialize`).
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

/// `spirv` with its 32-bit constant `value` made specialization constant
/// `id` (naga writes WGSL's `override`s as plain constants).
fn specialize(mut spirv: Vec<u32>, value: u32, id: u32) -> Vec<u32> {
    const CONSTANT: u32 = 43;
    const SPEC_CONSTANT: u32 = 50;
    const DECORATE: u32 = 71;
    const SPEC_ID: u32 = 1;
    let (mut at, mut result, mut types) = (5, None, None);
    while at < spirv.len() {
        let (len, op) = ((spirv[at] >> 16) as usize, spirv[at] & 0xffff);
        if types.is_none() && (19..=39).contains(&op) {
            types = Some(at);
        }
        if op == CONSTANT && len == 4 && spirv[at + 3] == value {
            spirv[at] = (4 << 16) | SPEC_CONSTANT;
            result = Some(spirv[at + 2]);
        }
        at += len;
    }
    let (Some(result), Some(types)) = (result, types) else {
        panic!("no constant {value}")
    };
    spirv.splice(types..types, [(4 << 16) | DECORATE, result, SPEC_ID, id]);
    spirv
}

fn numbers<G>(
    gpu: &mut G,
    program: Program,
    input: &[u32],
    groups: Option<[u32; 3]>,
) -> Result<Vec<u32>, GpuError>
where
    G: Provide<CreateBuffer>
        + for<'a> Perform<Upload<'a>>
        + for<'a> Perform<Dispatch<'a>>
        + for<'a> Perform<DispatchIndirect<'a>>
        + for<'a> Perform<Download<'a>>,
{
    let bytes = u32_bytes(input);
    gpu.acquire(
        CreateBuffer::new(bytes.len() as u64, BufferUsage::STORAGE),
        |gpu, buf| {
            gpu.perform(Upload::new(*buf, &bytes))?;
            let binds = [Bind::Storage(*buf)];
            match groups {
                Some(groups) => gpu.perform(Dispatch::new(program, &binds, groups))?,
                None => gpu.acquire(CreateBuffer::new(20, BufferUsage::INDIRECT), |gpu, ind| {
                    gpu.perform(Upload::new(
                        *ind,
                        &u32_bytes(&[9, 9, input.len() as u32, 1, 1]),
                    ))?;
                    // SAFETY: the counts at byte 8 are those just uploaded:
                    // [n, 1, 1], with n the 4 numbers, well within any limit.
                    #[allow(unsafe_code)]
                    let dispatch = unsafe { DispatchIndirect::new(program, &binds, *ind, 8) };
                    gpu.perform(dispatch)
                })?,
            }
            let mut out = vec![0; bytes.len()];
            gpu.perform(Download::new(*buf, &mut out))?;
            Ok(bytes_u32(&out))
        },
    )
}

const SCALE: &str = "
@group(0) @binding(0) var<storage, read_write> data: array<u32>;
@compute @workgroup_size(1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    data[id.x] = data[id.x] * 777777u;
}";

fn scaled<G>(
    gpu: &mut G,
    spirv: Spirv<'_>,
    by: Option<u32>,
    indirect: bool,
) -> Result<Vec<u32>, GpuError>
where
    G: Provide<CreateBuffer>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<Upload<'a>>
        + for<'a> Perform<Dispatch<'a>>
        + for<'a> Perform<DispatchIndirect<'a>>
        + for<'a> Perform<Download<'a>>,
{
    let constants = by.map(|by| [Constant::u32(7, by)]);
    let program = CreateProgram::compute("scale", spirv, "main", &[BindingKind::StorageBuffer])
        .constants(constants.as_ref().map_or(&[], |c| c));
    gpu.acquire(program, |gpu, p| {
        numbers(gpu, *p, &[1, 2, 3, 4], (!indirect).then_some([4, 1, 1]))
    })
}

fn scaling_sim() -> SimGpu {
    let mut sim = SimGpu::new();
    sim.emulate("scale", |run| {
        let by = run.constant(7).unwrap_or(777777);
        let [n, ..] = run.groups();
        let doubled: Vec<u32> = bytes_u32(run.buffer(0))
            .iter()
            .take(n as usize)
            .map(|v| v * by)
            .collect();
        run.buffer(0)[..doubled.len() * 4].copy_from_slice(&u32_bytes(&doubled));
    });
    sim
}

#[test]
fn constants_specialize_every_stage() {
    let words = specialize(raw(SCALE), 777777, 7);
    // SAFETY: naga's SPIR-V of SCALE, with one 32-bit constant made a
    // 32-bit specialization constant: still valid. It declares storage
    // buffer 0, as the program does, and writes `data[id.x]` for the 4
    // invocations of 4 groups of 1 over a buffer of 4 numbers.
    #[allow(unsafe_code)]
    let spirv = unsafe { Spirv::new_unchecked(&words) };
    let mut sim = scaling_sim();
    assert_eq!(
        scaled(&mut sim, spirv, Some(3), false).unwrap(),
        [3, 6, 9, 12]
    );
    assert_eq!(
        scaled(&mut sim, spirv, None, false).unwrap(),
        [777777, 2 * 777777, 3 * 777777, 4 * 777777]
    );
    let Some(mut gpu) = gpu() else { return };
    assert_eq!(
        scaled(&mut gpu, spirv, Some(3), false).unwrap(),
        [3, 6, 9, 12]
    );
    assert_eq!(
        scaled(&mut gpu, spirv, None, false).unwrap(),
        [777777, 2 * 777777, 3 * 777777, 4 * 777777]
    );
    clean(&gpu);
}

#[test]
fn dispatches_take_their_counts_from_a_buffer() {
    let words = specialize(raw(SCALE), 777777, 7);
    // SAFETY: naga's SPIR-V of SCALE, with one 32-bit constant made a
    // 32-bit specialization constant: still valid. It declares storage
    // buffer 0, as the program does, and writes `data[id.x]` for the 4
    // invocations of 4 groups of 1 over a buffer of 4 numbers.
    #[allow(unsafe_code)]
    let spirv = unsafe { Spirv::new_unchecked(&words) };
    assert_eq!(
        scaled(&mut scaling_sim(), spirv, Some(5), true).unwrap(),
        [5, 10, 15, 20]
    );
    let Some(mut gpu) = gpu() else { return };
    assert_eq!(
        scaled(&mut gpu, spirv, Some(5), true).unwrap(),
        [5, 10, 15, 20]
    );
    clean(&gpu);
}

/// SCALE with its factor a WGSL `override`, for the checked path: naga
/// sets it from the program's constants.
const SCALE_BY: &str = "
@id(7) override by: u32 = 777777u;
@group(0) @binding(0) var<storage, read_write> data: array<u32>;
@compute @workgroup_size(1)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    data[id.x] = data[id.x] * by;
}";

#[test]
fn checked_shaders_take_constants_too() {
    let shader = wgsl(SCALE_BY);
    let mut sim = scaling_sim();
    assert_eq!(
        scaled(&mut sim, shader.spirv(), Some(3), false).unwrap(),
        [3, 6, 9, 12]
    );
    assert_eq!(
        scaled(&mut sim, shader.spirv(), None, true).unwrap(),
        [777777, 2 * 777777, 3 * 777777, 4 * 777777]
    );
    let Some(mut gpu) = gpu() else { return };
    assert_eq!(
        scaled(&mut gpu, shader.spirv(), Some(3), false).unwrap(),
        [3, 6, 9, 12]
    );
    assert_eq!(
        scaled(&mut gpu, shader.spirv(), None, true).unwrap(),
        [777777, 2 * 777777, 3 * 777777, 4 * 777777]
    );
    clean(&gpu);
}
const TEXTURES: &str = "
enable wgpu_binding_array;
@group(0) @binding(0) var ts: binding_array<texture_2d<f32>, 3>;
@group(0) @binding(1) var<storage, read_write> out: array<vec4<f32>>;
@compute @workgroup_size(1)
fn main() {
    out[0] = textureLoad(ts[0], vec2<u32>(0u, 0u), 0);
    out[1] = textureLoad(ts[1], vec2<u32>(0u, 0u), 0);
    out[2] = textureLoad(ts[2], vec2<u32>(0u, 0u), 0);
}";

fn arrays<G>(gpu: &mut G, spirv: Spirv<'_>) -> Result<Vec<f32>, GpuError>
where
    G: Provide<CreateImage>
        + Provide<CreateBuffer>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<UploadImage<'a>>
        + for<'a> Perform<Dispatch<'a>>
        + for<'a> Perform<Download<'a>>,
{
    let kinds = [BindingKind::Texture, BindingKind::StorageBuffer];
    let program = CreateProgram::compute("textures", spirv, "main", &kinds).counts(&[3, 1]);
    let tex = CreateImage::new(1, 1, Format::Rgba8Unorm, ImageUsage::SAMPLED);
    gpu.acquire(program, |gpu, p| {
        gpu.acquire(CreateBuffer::new(48, BufferUsage::STORAGE), |gpu, out| {
            gpu.acquire(tex, |gpu, a| {
                gpu.acquire(tex, |gpu, b| {
                    gpu.acquire(tex, |gpu, c| {
                        let (a, b, c) = (*a, *b, *c);
                        for (img, px) in [
                            (a, [255, 0, 0, 255]),
                            (b, [0, 255, 0, 255]),
                            (c, [0, 0, 255, 51]),
                        ] {
                            gpu.perform(UploadImage::new(img, &px))?;
                        }
                        let binds = [
                            Bind::Texture(a),
                            Bind::Texture(b),
                            Bind::Texture(c),
                            Bind::Storage(*out),
                        ];
                        gpu.perform(Dispatch::new(*p, &binds, [1, 1, 1]))?;
                        let mut back = vec![0; 48];
                        gpu.perform(Download::new(*out, &mut back))?;
                        Ok(bytes_f32(&back))
                    })
                })
            })
        })
    })
}

#[test]
fn a_binding_holds_an_array() {
    let words = raw(TEXTURES);
    // SAFETY: naga validated TEXTURES, with all its capabilities: binding
    // arrays, which the checked path refuses (indexing one by a variable
    // needs a feature `Ash` does not enable). It indexes the array by
    // constants only, which every device does; it declares a 3-texture
    // array at binding 0 and a storage buffer at 1, as the program does,
    // and writes 48 bytes of the 48-byte buffer bound there.
    #[allow(unsafe_code)]
    let spirv = unsafe { Spirv::new_unchecked(&words) };
    let mut sim = SimGpu::new();
    sim.emulate("textures", |run| {
        // Every element is a binding of its own, in order.
        let out: Vec<f32> = (0..3).flat_map(|i| run.texel(i, 0, 0)).collect();
        run.buffer(3).copy_from_slice(&f32_bytes(&out));
    });
    let want = [1.0, 0.0, 0.0, 1.0, 0.0, 1.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.2];
    assert_eq!(arrays(&mut sim, spirv).unwrap(), want);
    let Some(mut gpu) = gpu() else { return };
    let real = arrays(&mut gpu, spirv).unwrap();
    assert!(
        real.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3),
        "{real:?}"
    );
    clean(&gpu);
}

/// A green triangle covering the target.
const FILL: &str = "
@vertex fn vs(@builtin(vertex_index) i: u32, @builtin(instance_index) n: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(0.0, 1.0, 0.0, 1.0); }
";

fn indirect_draws<G>(gpu: &mut G, spirv: Spirv<'_>) -> Result<[Vec<u8>; 2], GpuError>
where
    G: Provide<CreateImage>
        + Provide<CreateBuffer>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<Upload<'a>>
        + for<'a> Perform<Draw<'a>>
        + for<'a> Perform<DownloadImage<'a>>,
{
    let pipeline = DrawPipeline::new(spirv, "vs", spirv, "fs", Format::Rgba8Unorm);
    let program = CreateProgram::draw("fill", ProgramKind::Draw(pipeline), &[]);
    let target = CreateImage::new(4, 4, Format::Rgba8Unorm, ImageUsage::TARGET);
    // Two commands: nothing (no instances), then the triangle. Then the
    // same, indexed.
    let plain = u32_bytes(&[3, 0, 0, 0, 3, 1, 0, 0]);
    let indexed = u32_bytes(&[3, 0, 0, 0, 0, 3, 1, 0, 0, 0]);
    gpu.acquire(program, |gpu, p| {
        gpu.acquire(CreateBuffer::new(40, BufferUsage::INDIRECT), |gpu, ind| {
            gpu.acquire(CreateBuffer::new(6, BufferUsage::INDEX), |gpu, idx| {
                gpu.perform(Upload::new(*idx, &[0, 0, 1, 0, 2, 0]))?;
                let mut out = [vec![0; 64], vec![0; 64]];
                for (i, (cmds, index)) in
                    [(&plain, false), (&indexed, true)].into_iter().enumerate()
                {
                    gpu.acquire(target, |gpu, t| {
                        gpu.perform(Upload::new(*ind, cmds))?;
                        let mut d = Draw::new(*p, *t, 0).clear([0.0; 4]);
                        if index {
                            d = d.indexed(*idx, IndexFormat::U16);
                        }
                        gpu.perform(d.indirect_many(*ind, 0, 2, 0))?;
                        gpu.perform(DownloadImage::new(*t, &mut out[i]))
                    })?;
                }
                Ok(out)
            })
        })
    })
}

#[test]
fn draws_take_their_counts_from_a_buffer() {
    let shader = wgsl(FILL);
    let spirv = shader.spirv();
    let mut sim = SimGpu::new();
    sim.emulate("fill", |run| {
        let (vertices, instances) = run.counts();
        if vertices == 3 && instances == 1 {
            let (pixels, _, _) = run.target();
            for px in pixels.chunks_mut(4) {
                px.copy_from_slice(&[0, 255, 0, 255]);
            }
        }
    });
    let green: Vec<u8> = [0, 255, 0, 255].repeat(16);
    let want = [green.clone(), green];
    assert_eq!(indirect_draws(&mut sim, spirv).unwrap(), want);
    let draws = sim
        .log()
        .iter()
        .filter(|r| matches!(r, Recorded::Draw { .. }))
        .count();
    assert_eq!(draws, 4, "each command is a draw");
    let Some(mut gpu) = gpu() else { return };
    if !gpu
        .inspect(DeviceInfo)
        .features
        .contains(GpuFeatures::MULTI_DRAW_INDIRECT)
    {
        eprintln!("skipping: one indirect draw at a time here");
        return;
    }
    assert_eq!(indirect_draws(&mut gpu, spirv).unwrap(), want);
    clean(&gpu);
}

#[test]
fn devices_report_their_limits() {
    let sim = SimGpu::new().inspect(DeviceInfo);
    assert_eq!(sim.limits, Limits::MINIMUM);
    assert_eq!(sim.features, GpuFeatures::ALL);
    let Some(gpu) = gpu() else { return };
    let info = gpu.inspect(DeviceInfo);
    let (l, min) = (info.limits, Limits::MINIMUM);
    assert!(
        l.workgroup_invocations >= min.workgroup_invocations,
        "{l:?}"
    );
    assert!(l.push_constants >= min.push_constants, "{l:?}");
    assert!(
        l.image_2d >= min.image_2d && l.layers >= min.layers,
        "{l:?}"
    );
    assert!(
        l.subgroup_size >= 1 && l.subgroup_ops.contains(SubgroupOps::BASIC),
        "{l:?}"
    );
    assert!(l.samples >= 4, "{l:?}");
}

fn mistakes<G>(gpu: &mut G, compute: Spirv<'_>, draw: Spirv<'_>) -> Vec<String>
where
    G: Provide<CreateImage>
        + Provide<CreateBuffer>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<Upload<'a>>
        + for<'a> Perform<Dispatch<'a>>
        + for<'a> Perform<DispatchIndirect<'a>>
        + for<'a> Perform<Draw<'a>>,
{
    let mut errors = Vec::new();
    let storage = [BindingKind::StorageBuffer];
    let base = CreateProgram::compute("scale", compute, "main", &storage);
    let twice = [Constant::u32(1, 2), Constant::f32(1, 2.0)];
    for bad in [
        base.counts(&[1, 1]),
        base.counts(&[0]),
        base.constants(&twice),
    ] {
        errors.push(
            gpu.acquire(bad, |_, _| Ok::<_, GpuError>(()))
                .unwrap_err()
                .to_string(),
        );
    }
    let pipeline = DrawPipeline::new(draw, "vs", draw, "fs", Format::Rgba8Unorm);
    let drawing = CreateProgram::draw("fill", ProgramKind::Draw(pipeline), &[]);
    let found: Result<Vec<String>, GpuError> = gpu.acquire(base.counts(&[2]), |gpu, p| {
        gpu.acquire(drawing, |gpu, d| {
            gpu.acquire(CreateBuffer::new(32, BufferUsage::STORAGE), |gpu, plain| {
                gpu.acquire(CreateBuffer::new(32, BufferUsage::INDIRECT), |gpu, ind| {
                    gpu.acquire(
                        CreateImage::new(4, 4, Format::Rgba8Unorm, ImageUsage::TARGET),
                        |gpu, t| {
                            let (p, d, plain, ind, t) = (*p, *d, *plain, *ind, *t);
                            let two = [Bind::Storage(plain), Bind::Storage(plain)];
                            let mixed = [Bind::Storage(plain), Bind::Uniform(plain)];
                            // SAFETY: each is refused before anything runs (counts
                            // in a buffer not made for them, at a misaligned or
                            // out-of-range offset, for a draw program): no GPU
                            // reads these counts.
                            #[allow(unsafe_code)]
                            let indirect = unsafe {
                                [
                                    DispatchIndirect::new(p, &two, plain, 0),
                                    DispatchIndirect::new(p, &two, ind, 2),
                                    DispatchIndirect::new(p, &two, ind, 24),
                                    DispatchIndirect::new(d, &[], ind, 0),
                                ]
                            };
                            let results = [
                                gpu.perform(Dispatch::new(p, &two[..1], [1, 1, 1])),
                                gpu.perform(Dispatch::new(p, &mixed, [1, 1, 1])),
                                gpu.perform(indirect[0]),
                                gpu.perform(indirect[1]),
                                gpu.perform(indirect[2]),
                                gpu.perform(indirect[3]),
                                gpu.perform(Draw::new(d, t, 0).indirect(plain, 0)),
                                gpu.perform(Draw::new(d, t, 0).indirect_many(ind, 0, 2, 8)),
                                gpu.perform(Draw::new(d, t, 0).indirect_many(ind, 0, 2, 18)),
                                gpu.perform(Draw::new(d, t, 0).indirect_many(ind, 8, 2, 16)),
                            ];
                            Ok(results
                                .into_iter()
                                .map(|r| r.unwrap_err().to_string())
                                .collect::<Vec<_>>())
                        },
                    )
                })
            })
        })
    });
    errors.extend(found.unwrap());
    errors
}

#[test]
fn mistakes_fail_the_same_way_on_both() {
    let (compute, draw) = (wgsl(SCALE), wgsl(FILL));
    let sim = mistakes(&mut SimGpu::new(), compute.spirv(), draw.spirv());
    assert_eq!(sim.len(), 13, "{sim:#?}");
    assert!(sim[4].contains("binding 0[1]"), "{sim:#?}");
    let Some(mut gpu) = gpu() else { return };
    assert_eq!(mistakes(&mut gpu, compute.spirv(), draw.spirv()), sim);
    clean(&gpu);
}

/// A draw, between two timestamps, counting its samples.
fn measured<G>(gpu: &mut G, spirv: Spirv<'_>) -> Result<([u64; 2], u64), GpuError>
where
    G: Provide<CreateImage>
        + Provide<CreateQueries>
        + for<'a> Provide<CreateProgram<'a>>
        + Perform<WriteTimestamp>
        + for<'a> Perform<ReadQueries<'a>>
        + for<'a> Perform<Draw<'a>>,
{
    let pipeline = DrawPipeline::new(spirv, "vs", spirv, "fs", Format::Rgba8Unorm);
    let program = CreateProgram::draw("fill", ProgramKind::Draw(pipeline), &[]);
    let target = CreateImage::new(4, 4, Format::Rgba8Unorm, ImageUsage::TARGET);
    gpu.acquire(program, |gpu, p| {
        gpu.acquire(target, |gpu, t| {
            gpu.acquire(CreateQueries::new(QueryKind::Timestamp, 2), |gpu, times| {
                gpu.acquire(
                    CreateQueries::new(QueryKind::Occlusion, 1),
                    |gpu, samples| {
                        let (times, samples) = (*times, *samples);
                        gpu.perform(WriteTimestamp {
                            queries: times,
                            index: 0,
                        })?;
                        gpu.perform(Draw::new(*p, *t, 3).occlusion(samples, 0))?;
                        gpu.perform(WriteTimestamp {
                            queries: times,
                            index: 1,
                        })?;
                        let (mut at, mut passed) = ([0; 2], [0]);
                        gpu.perform(ReadQueries::new(times, &mut at))?;
                        gpu.perform(ReadQueries::new(samples, &mut passed))?;
                        Ok((at, passed[0]))
                    },
                )
            })
        })
    })
}

#[test]
fn queries_time_work_and_count_samples() {
    let shader = wgsl(FILL);
    let spirv = shader.spirv();
    let mut sim = SimGpu::new();
    sim.emulate("fill", |run| run.pass_samples(16));
    let ([start, end], passed) = measured(&mut sim, spirv).unwrap();
    assert!(start < end, "{start} {end}");
    assert_eq!(passed, 16);
    let Some(mut gpu) = gpu() else { return };
    let features = gpu.inspect(DeviceInfo).features;
    if !features.contains(GpuFeatures::TIMESTAMPS) {
        eprintln!("skipping: no timestamps here");
        return;
    }
    let ([start, end], passed) = measured(&mut gpu, spirv).unwrap();
    assert!(start <= end, "{start} {end}");
    if features.contains(GpuFeatures::PRECISE_OCCLUSION) {
        assert_eq!(passed, 16);
    } else {
        assert!(passed > 0);
    }
    clean(&gpu);
}

fn tripled<G>(gpu: &mut G, spirv: Spirv<'_>) -> Result<Vec<u32>, GpuError>
where
    G: Provide<CreateBuffer>
        + for<'a> Provide<CreateProgram<'a>>
        + Perform<BufferAddress>
        + for<'a> Perform<Upload<'a>>
        + for<'a> Perform<Dispatch<'a>>
        + for<'a> Perform<Download<'a>>,
{
    let program = CreateProgram::compute("triple", spirv, "main", &[]).push_constants(16);
    gpu.acquire(program, |gpu, p| {
        gpu.acquire(CreateBuffer::new(16, BufferUsage::ADDRESS), |gpu, buf| {
            gpu.perform(Upload::new(*buf, &u32_bytes(&[1, 2, 3, 4])))?;
            let address = gpu.perform(BufferAddress(*buf))?;
            let mut push = address.to_le_bytes().to_vec();
            push.extend(u32_bytes(&[4, 0]));
            gpu.perform(Dispatch::new(*p, &[], [4, 1, 1]).push(&push))?;
            let mut out = vec![0; 16];
            gpu.perform(Download::new(*buf, &mut out))?;
            Ok(bytes_u32(&out))
        })
    })
}

#[test]
fn shaders_reach_buffers_through_their_addresses() {
    let words = bytes_u32(include_bytes!("shaders/address.spv"));
    // SAFETY: glslang's output for shaders/address.comp (its first lines
    // say how it is built); naga does not read physical pointers. It declares only a
    // 16-byte push constant block, as the program takes, and reads and
    // writes the `count` numbers at the address it is given: here the 4
    // of a 16-byte buffer made with BufferUsage::ADDRESS, on a device with
    // GpuFeatures::ADDRESSES (checked before it runs on one).
    #[allow(unsafe_code)]
    let spirv = unsafe { Spirv::new_unchecked(&words) };
    let mut sim = SimGpu::new();
    sim.emulate("triple", |run| {
        let push = run.push();
        let address = u64::from_le_bytes(push[..8].try_into().unwrap());
        let count = u32::from_le_bytes(push[8..12].try_into().unwrap()) as usize;
        let memory = run.memory(address);
        let tripled: Vec<u32> = bytes_u32(&memory[..count * 4])
            .iter()
            .map(|n| n * 3)
            .collect();
        memory[..count * 4].copy_from_slice(&u32_bytes(&tripled));
    });
    assert_eq!(tripled(&mut sim, spirv).unwrap(), [3, 6, 9, 12]);
    let Some(mut gpu) = gpu() else { return };
    if !gpu
        .inspect(DeviceInfo)
        .features
        .contains(GpuFeatures::ADDRESSES)
    {
        eprintln!("skipping: no buffer addresses here");
        return;
    }
    assert_eq!(tripled(&mut gpu, spirv).unwrap(), [3, 6, 9, 12]);
    clean(&gpu);
}

fn query_mistakes<G>(gpu: &mut G) -> Vec<String>
where
    G: Provide<CreateBuffer>
        + Provide<CreateQueries>
        + Perform<WriteTimestamp>
        + Perform<BufferAddress>
        + for<'a> Perform<ReadQueries<'a>>,
{
    let mut errors = vec![
        gpu.acquire(CreateQueries::new(QueryKind::Occlusion, 0), |_, _| {
            Ok::<_, GpuError>(())
        })
        .unwrap_err()
        .to_string(),
    ];
    let found: Result<Vec<String>, GpuError> =
        gpu.acquire(CreateQueries::new(QueryKind::Occlusion, 2), |gpu, occ| {
            gpu.acquire(CreateBuffer::new(4, BufferUsage::STORAGE), |gpu, buf| {
                let (occ, buf) = (*occ, *buf);
                let results = [
                    gpu.perform(WriteTimestamp {
                        queries: occ,
                        index: 0,
                    }),
                    gpu.perform(ReadQueries::new(occ, &mut [0; 1])),
                    gpu.perform(ReadQueries::new(occ, &mut [0; 3])),
                    gpu.perform(BufferAddress(buf)).map(|_| ()),
                ];
                Ok(results
                    .into_iter()
                    .map(|r| r.unwrap_err().to_string())
                    .collect())
            })
        });
    errors.extend(found.unwrap());
    errors
}

#[test]
fn query_mistakes_fail_the_same_way_on_both() {
    let sim = query_mistakes(&mut SimGpu::new());
    assert_eq!(sim.len(), 5, "{sim:#?}");
    let Some(mut gpu) = gpu() else { return };
    assert_eq!(query_mistakes(&mut gpu), sim);
    clean(&gpu);
}

/// A texture sampled with a sampler, and an integer texture only loaded.
const SAMPLES: &str = "
@group(0) @binding(0) var tex: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;
@group(0) @binding(2) var ints: texture_2d<u32>;
@group(0) @binding(3) var<storage, read_write> out: array<vec4<f32>>;
@compute @workgroup_size(1)
fn main() {
    out[0] = textureSampleLevel(tex, smp, vec2<f32>(0.5), 0.0)
        + vec4<f32>(textureLoad(ints, vec2<i32>(0), 0));
}";

/// Runs SAMPLES (or `spirv`) with `tex` of `format`, sampled by `filter`:
/// what each of a few dispatches gave.
fn sampling<G>(
    gpu: &mut G,
    spirv: Spirv<'_>,
    format: Format,
    filter: Filter,
) -> Result<(), GpuError>
where
    G: Provide<CreateImage>
        + Provide<CreateBuffer>
        + Provide<CreateSampler>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<Dispatch<'a>>
        + Perform<Finish>,
{
    let kinds = [
        BindingKind::Texture,
        BindingKind::Sampler,
        BindingKind::Texture,
        BindingKind::StorageBuffer,
    ];
    let program = CreateProgram::compute("samples", spirv, "main", &kinds);
    gpu.acquire(program, |gpu, p| {
        let tex = CreateImage::new(4, 4, format, ImageUsage::SAMPLED);
        gpu.acquire(tex, |gpu, tex| {
            let ints = CreateImage::new(4, 4, Format::R32Uint, ImageUsage::SAMPLED);
            gpu.acquire(ints, |gpu, ints| {
                gpu.acquire(CreateSampler::new(filter), |gpu, smp| {
                    gpu.acquire(CreateBuffer::new(16, BufferUsage::STORAGE), |gpu, out| {
                        let binds = [
                            Bind::Texture(*tex),
                            Bind::Sampler(*smp),
                            Bind::Texture(*ints),
                            Bind::Storage(*out),
                        ];
                        gpu.perform(Dispatch::new(*p, &binds, [1, 1, 1]))?;
                        gpu.perform(Finish)
                    })
                })
            })
        })
    })
}

/// A program declaring a combined image sampler and using nothing: an
/// image of `format` bound to it with a sampler filtering by `filter`.
fn combined<G>(
    gpu: &mut G,
    spirv: Spirv<'_>,
    format: Format,
    filter: Filter,
) -> Result<(), GpuError>
where
    G: Provide<CreateImage>
        + Provide<CreateSampler>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<Dispatch<'a>>
        + Perform<Finish>,
{
    let kinds = [BindingKind::SampledImage];
    let program = CreateProgram::compute("nothing", spirv, "main", &kinds);
    gpu.acquire(program, |gpu, p| {
        let img = CreateImage::new(4, 4, format, ImageUsage::SAMPLED);
        gpu.acquire(img, |gpu, img| {
            gpu.acquire(CreateSampler::new(filter), |gpu, smp| {
                gpu.perform(Dispatch::new(*p, &[Bind::Sampled(*img, *smp)], [1, 1, 1]))?;
                gpu.perform(Finish)
            })
        })
    })
}

const NOTHING: &str = "@compute @workgroup_size(1) fn main() {}";

fn refuses_filtering(r: Result<(), GpuError>) {
    match r {
        Err(GpuError::Invalid(why)) if why.contains("does not filter linearly") => {}
        other => panic!("not refused for its filter: {other:?}"),
    }
}

#[test]
fn linear_samplers_read_only_formats_that_filter() {
    let shader = wgsl(SAMPLES);
    let words = raw(SAMPLES);
    // SAFETY: naga validated SAMPLES; its resources are the program's, of
    // their kinds, and the 16-byte buffer is the block it writes.
    #[allow(unsafe_code)]
    let unchecked = unsafe { Spirv::new_unchecked(&words) };
    let nothing = raw(NOTHING);
    // SAFETY: naga validated NOTHING, which reads no resources.
    #[allow(unsafe_code)]
    let nothing = unsafe { Spirv::new_unchecked(&nothing) };
    let check = |gpu: &mut dyn FnMut(Spirv<'_>, Format, Filter) -> Result<(), GpuError>,
                 sim: bool| {
        // naga says which texture is sampled: the integer one is only
        // loaded, so it may be bound beside a linear sampler.
        gpu(shader.spirv(), Format::Rgba8Unorm, Filter::Linear).unwrap();
        gpu(shader.spirv(), Format::R32Float, Filter::Nearest).unwrap();
        // 32-bit floats are not filtered by every device: the simulation
        // refuses them, as the least device does.
        let r32 = gpu(shader.spirv(), Format::R32Float, Filter::Linear);
        if sim || r32.is_err() {
            refuses_filtering(r32);
        }
        // Unchecked code does not say: any texture may be sampled by any
        // sampler, and integers filter nowhere.
        refuses_filtering(gpu(unchecked, Format::Rgba8Unorm, Filter::Linear));
        gpu(unchecked, Format::Rgba8Unorm, Filter::Nearest).unwrap();
    };
    let mut sim = SimGpu::new();
    check(&mut |s, f, l| sampling(&mut sim, s, f, l), true);
    refuses_filtering(combined(&mut sim, nothing, Format::R32Uint, Filter::Linear));
    combined(&mut sim, nothing, Format::R32Uint, Filter::Nearest).unwrap();
    combined(&mut sim, nothing, Format::Rgba8Unorm, Filter::Linear).unwrap();
    let Some(mut gpu) = gpu() else { return };
    check(&mut |s, f, l| sampling(&mut gpu, s, f, l), false);
    refuses_filtering(combined(&mut gpu, nothing, Format::R32Uint, Filter::Linear));
    combined(&mut gpu, nothing, Format::R32Uint, Filter::Nearest).unwrap();
    combined(&mut gpu, nothing, Format::Rgba8Unorm, Filter::Linear).unwrap();
    clean(&gpu);
}

/// Binds a `size`-byte buffer as a uniform (or storage) buffer.
fn bind_buffer<G>(gpu: &mut G, spirv: Spirv<'_>, uniform: bool, size: u64) -> Result<(), GpuError>
where
    G: Provide<CreateBuffer> + for<'a> Provide<CreateProgram<'a>> + for<'a> Perform<Dispatch<'a>>,
{
    let (kind, usage) = if uniform {
        (BindingKind::UniformBuffer, BufferUsage::UNIFORM)
    } else {
        (BindingKind::StorageBuffer, BufferUsage::STORAGE)
    };
    let kinds = [kind];
    let program = CreateProgram::compute("nothing", spirv, "main", &kinds);
    gpu.acquire(program, |gpu, p| {
        gpu.acquire(CreateBuffer::new(size, usage), |gpu, b| {
            let bind = if uniform {
                Bind::Uniform(*b)
            } else {
                Bind::Storage(*b)
            };
            gpu.perform(Dispatch::new(*p, &[bind], [1, 1, 1]))
        })
    })
}

fn refuses_range(r: Result<(), GpuError>) {
    match r {
        Err(GpuError::Invalid(why)) if why.contains("_buffer_range") => {}
        other => panic!("not refused for its size: {other:?}"),
    }
}

#[test]
fn bound_buffers_are_within_the_device_ranges() {
    let nothing = raw(NOTHING);
    // SAFETY: naga validated NOTHING, which reads no resources.
    #[allow(unsafe_code)]
    let nothing = unsafe { Spirv::new_unchecked(&nothing) };
    let mut sim = SimGpu::new();
    let min = Limits::MINIMUM;
    bind_buffer(&mut sim, nothing, true, u64::from(min.uniform_buffer_range)).unwrap();
    refuses_range(bind_buffer(
        &mut sim,
        nothing,
        true,
        u64::from(min.uniform_buffer_range) + 4,
    ));
    bind_buffer(&mut sim, nothing, false, 1 << 20).unwrap();
    refuses_range(bind_buffer(
        &mut sim,
        nothing,
        false,
        u64::from(min.storage_buffer_range) + 4,
    ));
    let Some(mut gpu) = gpu() else { return };
    let l = gpu.inspect(DeviceInfo).limits;
    assert!(l.uniform_buffer_range >= min.uniform_buffer_range, "{l:?}");
    assert!(l.storage_buffer_range >= min.storage_buffer_range, "{l:?}");
    bind_buffer(&mut gpu, nothing, true, u64::from(min.uniform_buffer_range)).unwrap();
    // Only where a buffer past the range is small enough to make here.
    if l.uniform_buffer_range <= 1 << 28 {
        refuses_range(bind_buffer(
            &mut gpu,
            nothing,
            true,
            u64::from(l.uniform_buffer_range) + 4,
        ));
    }
    if l.storage_buffer_range <= 1 << 28 {
        refuses_range(bind_buffer(
            &mut gpu,
            nothing,
            false,
            u64::from(l.storage_buffer_range) + 4,
        ));
    }
    clean(&gpu);
}

/// Makes a program of `kinds`, `counts` elements each.
fn declare<G>(
    gpu: &mut G,
    spirv: Spirv<'_>,
    kinds: &[BindingKind],
    counts: &[u32],
) -> Result<(), GpuError>
where
    G: for<'a> Provide<CreateProgram<'a>>,
{
    let program = CreateProgram::compute("bindings", spirv, "main", kinds).counts(counts);
    gpu.acquire(program, |_, _| Ok(()))
}

fn refuses_count(r: Result<(), GpuError>, what: &str) {
    match r {
        Err(GpuError::Invalid(why)) if why.contains(what) => {}
        other => panic!("not refused for its {what}: {other:?}"),
    }
}

#[test]
fn programs_bind_no_more_than_a_stage_sees() {
    let nothing = raw(NOTHING);
    // SAFETY: naga validated NOTHING, which reads no resources: the
    // program's bindings are declared, never read.
    #[allow(unsafe_code)]
    let nothing = unsafe { Spirv::new_unchecked(&nothing) };
    use BindingKind as K;
    let mut sim = SimGpu::new();
    let stage = Limits::MINIMUM.stage_descriptors;
    declare(
        &mut sim,
        nothing,
        &[K::StorageBuffer],
        &[stage.storage_buffers],
    )
    .unwrap();
    refuses_count(
        declare(
            &mut sim,
            nothing,
            &[K::StorageBuffer],
            &[stage.storage_buffers + 1],
        ),
        "stage_descriptors.storage_buffers",
    );
    // A combined image sampler is a sampler and a sampled image.
    refuses_count(
        declare(&mut sim, nothing, &[K::SampledImage, K::Sampler], &[9, 8]),
        "stage_descriptors.samplers",
    );
    refuses_count(
        declare(&mut sim, nothing, &[K::SampledImage, K::Texture], &[9, 8]),
        "stage_descriptors.sampled_images",
    );
    declare(&mut sim, nothing, &[K::SampledImage, K::Texture], &[8, 8]).unwrap();
    refuses_count(
        declare(
            &mut sim,
            nothing,
            &[K::UniformBuffer, K::UniformBuffer],
            &[6, 7],
        ),
        "stage_descriptors.uniform_buffers",
    );
    refuses_count(
        declare(&mut sim, nothing, &[K::StorageImage], &[5]),
        "stage_descriptors.storage_images",
    );
    let Some(mut gpu) = gpu() else { return };
    let l = gpu.inspect(DeviceInfo).limits;
    assert!(
        l.stage_descriptors.storage_buffers >= stage.storage_buffers,
        "{l:?}"
    );
    assert!(
        l.set_descriptors.samplers >= Limits::MINIMUM.set_descriptors.samplers,
        "{l:?}"
    );
    declare(
        &mut gpu,
        nothing,
        &[K::StorageBuffer],
        &[stage.storage_buffers],
    )
    .unwrap();
    let most = l
        .stage_descriptors
        .storage_buffers
        .min(l.set_descriptors.storage_buffers);
    if most < u32::MAX {
        let r = declare(&mut gpu, nothing, &[K::StorageBuffer], &[most + 1]);
        refuses_count(r, "storage buffers");
    }
    clean(&gpu);
}

/// A point at each vertex's position.
const POINTS: &str = "
@vertex fn vs(@location(0) p: vec2<f32>) -> @builtin(position) vec4<f32> {
    return vec4<f32>(p, 0.0, 1.0);
}
@fragment fn fs() -> @location(0) vec4<f32> { return vec4<f32>(1.0); }
";

/// Draws by indices 0, 1 and 1000 from three vertices, then binds a
/// vertex and an index buffer at their ends: what the two of those gave.
fn past_the_vertices<G>(gpu: &mut G, spirv: Spirv<'_>) -> Result<Vec<String>, GpuError>
where
    G: Provide<CreateImage>
        + Provide<CreateBuffer>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<Upload<'a>>
        + for<'a> Perform<Draw<'a>>
        + Perform<Finish>,
{
    let attrs = [VertexAttr::new(0, 0, AttrFormat::F32x2)];
    let pipeline = DrawPipeline::new(spirv, "vs", spirv, "fs", Format::Rgba8Unorm)
        .vertex_buffer(0, VertexLayout::new(8, &attrs));
    let program = CreateProgram::draw("points", ProgramKind::Draw(pipeline), &[]);
    let target = CreateImage::new(4, 4, Format::Rgba8Unorm, ImageUsage::TARGET);
    gpu.acquire(program, |gpu, p| {
        gpu.acquire(target, |gpu, t| {
            gpu.acquire(CreateBuffer::new(24, BufferUsage::VERTEX), |gpu, v| {
                gpu.acquire(CreateBuffer::new(8, BufferUsage::INDEX), |gpu, i| {
                    gpu.perform(Upload::new(*v, &f32_bytes(&[0.5; 6])))?;
                    gpu.perform(Upload::new(*i, &u32_bytes(&[0, 1])))?;
                    let indices: Vec<u8> = [0u16, 1, 1000, 0]
                        .iter()
                        .flat_map(|i| i.to_le_bytes())
                        .collect();
                    gpu.perform(Upload::new(*i, &indices))?;
                    let draw = Draw::new(*p, *t, 3)
                        .clear([0.0; 4])
                        .vertices(*v)
                        .indexed(*i, IndexFormat::U16);
                    gpu.perform(draw)?;
                    gpu.perform(Finish)?;
                    let at_end = gpu.perform(draw.vertex_buffer(0, *v, 24));
                    let mut index_at_end = draw;
                    index_at_end.index = Some(IndexBuffer {
                        buffer: *i,
                        offset: 8,
                        format: IndexFormat::U16,
                    });
                    let index_at_end = gpu.perform(index_at_end);
                    Ok([at_end, index_at_end]
                        .into_iter()
                        .map(|r| r.unwrap_err().to_string())
                        .collect())
                })
            })
        })
    })
}

#[test]
fn vertices_past_their_buffers_are_defined() {
    let shader = wgsl(POINTS);
    let mut sim = SimGpu::new();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = std::sync::Arc::clone(&seen);
    sim.emulate("points", move |run| {
        for i in run.indices().unwrap() {
            kept.lock().unwrap().push(run.vertex(0, i).unwrap());
        }
    });
    let errors = past_the_vertices(&mut sim, shader.spirv()).unwrap();
    assert_eq!(errors.len(), 2);
    for e in &errors {
        assert!(e.contains("bind it within"), "{e}");
    }
    let half = f32_bytes(&[0.5, 0.5]);
    // Vertex 1000 is past the buffer: zeros, as robust access may give.
    assert_eq!(*seen.lock().unwrap(), [half.clone(), half, vec![0; 8]]);
    let Some(mut gpu) = gpu() else { return };
    // With robustBufferAccess on, index 1000 is defined; the validation
    // layer agrees.
    assert_eq!(past_the_vertices(&mut gpu, shader.spirv()).unwrap(), errors);
    clean(&gpu);
}

/// An indirect draw of one instance from instance 2: what the device
/// made of it.
fn from_instance_two<G>(gpu: &mut G, spirv: Spirv<'_>) -> Result<(), GpuError>
where
    G: Provide<CreateImage>
        + Provide<CreateBuffer>
        + for<'a> Provide<CreateProgram<'a>>
        + for<'a> Perform<Upload<'a>>
        + for<'a> Perform<Draw<'a>>
        + Perform<Finish>,
{
    let pipeline = DrawPipeline::new(spirv, "vs", spirv, "fs", Format::Rgba8Unorm);
    let program = CreateProgram::draw("fill", ProgramKind::Draw(pipeline), &[]);
    let target = CreateImage::new(4, 4, Format::Rgba8Unorm, ImageUsage::TARGET);
    gpu.acquire(program, |gpu, p| {
        gpu.acquire(target, |gpu, t| {
            gpu.acquire(CreateBuffer::new(16, BufferUsage::INDIRECT), |gpu, ind| {
                gpu.perform(Upload::new(*ind, &u32_bytes(&[3, 1, 0, 2])))?;
                gpu.perform(Draw::new(*p, *t, 0).indirect(*ind, 0))?;
                gpu.perform(Finish)
            })
        })
    })
}

#[test]
fn indirect_draws_start_at_their_first_instance() {
    let shader = wgsl(FILL);
    let mut sim = SimGpu::new();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let kept = std::sync::Arc::clone(&seen);
    sim.emulate("fill", move |run| kept.lock().unwrap().push(run.firsts()));
    // The simulation has the feature: it gives the command's first
    // instance as it is.
    from_instance_two(&mut sim, shader.spirv()).unwrap();
    assert_eq!(*seen.lock().unwrap(), [(0, 2)]);
    let Some(mut gpu) = gpu() else { return };
    let has = gpu
        .inspect(DeviceInfo)
        .features
        .contains(GpuFeatures::DRAW_INDIRECT_FIRST_INSTANCE);
    match from_instance_two(&mut gpu, shader.spirv()) {
        Ok(()) => assert!(has, "drew indirectly without drawIndirectFirstInstance"),
        Err(GpuError::Unsupported(why)) if !has => {
            assert!(why.contains("drawIndirectFirstInstance"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    clean(&gpu);
}
